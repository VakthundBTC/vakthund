//! One connection to a peer (`docs/modules/net/README.md`, "Connection flow", "Pings",
//! "Requests", "Stopping"). The task reports what happens as [`Report`]s and never changes peer
//! state itself.

use std::net::{Ipv4Addr, SocketAddr};
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bitcoin::encoding::{Decode, Decoder, decode_from_slice, encode_to_vec};
use bitcoin_p2p_messages::address::Address;
use bitcoin_p2p_messages::message::{CommandString, InventoryPayload, Ping, Pong};
use bitcoin_p2p_messages::message_blockdata::Inventory;
use bitcoin_p2p_messages::message_network::{UserAgent, VersionMessage};
use bitcoin_p2p_messages::{Magic, ProtocolVersion, ServiceFlags};
use interfaces::net::{Command, NetError, PeerFeatures, PeerId};
use interfaces::queue::{MessageQueue, QueueError, RoutedMessage};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;
use tokio::time::{self, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::error::Error;
use crate::frame::{read_frame, write_frame};
use crate::ping::PingManager;
use crate::requests::{
    BlockResponse, HeadersResponse, NotFoundResponse, RegisteredRequests, Request,
};

/// For the TCP connection and the features exchange together.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// For writing a single P2P frame; bounds stalls when a peer stops reading.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// 70016, the version Bitcoin Core sends.
pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::WTXID_RELAY_VERSION;
const USER_AGENT: &str = concat!("/vakthund:", env!("CARGO_PKG_VERSION"), "/");
/// How often the waiting requests are checked against their deadlines.
const TIMEOUT_CHECK: Duration = Duration::from_secs(1);

type Frame = (CommandString, Vec<u8>);

#[derive(Debug)]
pub struct Report {
    pub peer: PeerId,
    pub event: Event,
}

#[derive(Debug)]
pub enum Event {
    /// The connection flow has started again after the delay; the first attempt is not reported.
    Reconnecting,
    /// The features exchange is complete.
    Connected(PeerFeatures),
    /// The connection has ended; the task reconnects after the delay.
    Disconnected(
        #[expect(dead_code, reason = "for logging, which the node does not have yet")] Error,
    ),
    /// The task has ended on the block-sync queue's error: a node failure.
    Queue(QueueError),
}

pub struct ConnectionHandle {
    outgoing: mpsc::UnboundedSender<Request>,
    token: CancellationToken,
}

impl ConnectionHandle {
    /// The request is written after the features exchange.
    pub fn request(&self, request: Request) -> Result<(), NetError> {
        self.outgoing
            .send(request)
            .map_err(|_| NetError::Disconnected)
    }

    /// Ends the connection and the reconnects without a `Disconnected` event; does not wait for
    /// the task to end.
    pub fn stop(self) {
        self.token.cancel();
    }
}

/// The task ends gracefully when `token` is cancelled and is aborted immediately when `aborted`
/// is cancelled; `tracker` lets [`interfaces::net::Net::stop`] wait for it.
#[expect(
    clippy::too_many_arguments,
    reason = "the connection's whole configuration"
)]
pub fn spawn<Q: MessageQueue + 'static>(
    peer: PeerId,
    address: SocketAddr,
    magic: Magic,
    reconnect_delay: Duration,
    request_timeout: Duration,
    queue: Arc<Q>,
    reports: mpsc::UnboundedSender<Report>,
    token: CancellationToken,
    aborted: CancellationToken,
    tracker: &TaskTracker,
) -> ConnectionHandle {
    let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel();
    let connection = Connection {
        peer,
        magic,
        request_timeout,
        queue,
        reports,
        token: token.clone(),
    };
    tracker.spawn(aborted.run_until_cancelled_owned(async move {
        loop {
            let error = match connection.run(address, &mut outgoing_rx).await {
                Ok(()) => return,
                Err(Error::Queue(error)) => {
                    connection.report(Event::Queue(error));
                    return;
                }
                Err(error) => error,
            };
            connection.report(Event::Disconnected(error));
            let delay = time::sleep(reconnect_delay);
            if connection.token.run_until_cancelled(delay).await.is_none() {
                return;
            }
            // Requests for the connection that ended are not sent on the next one: dropping them
            // tells their callers.
            while outgoing_rx.try_recv().is_ok() {}
            connection.report(Event::Reconnecting);
        }
    }));
    ConnectionHandle { outgoing, token }
}

struct Connection<Q> {
    peer: PeerId,
    magic: Magic,
    request_timeout: Duration,
    queue: Arc<Q>,
    reports: mpsc::UnboundedSender<Report>,
    token: CancellationToken,
}

impl<Q: MessageQueue> Connection<Q> {
    /// `Ok` only when the token is cancelled.
    async fn run(
        &self,
        address: SocketAddr,
        outgoing: &mut mpsc::UnboundedReceiver<Request>,
    ) -> Result<(), Error> {
        let connecting = async {
            let mut stream = TcpStream::connect(address).await?;
            let features = self.handshake(&mut stream, address).await?;
            Ok::<_, Error>((stream, features))
        };
        let connecting = time::timeout(CONNECT_TIMEOUT, connecting);
        let Some(connected) = self.token.run_until_cancelled(connecting).await else {
            return Ok(());
        };
        let (stream, features) = connected.map_err(|_| Error::ConnectTimeout)??;
        self.report(Event::Connected(features));

        let (reader, mut writer) = stream.into_split();
        self.write(&mut writer, Command::SendHeaders, &[]).await?;

        // One read lives across the loop iterations: a read cut short by `select!` would lose
        // its bytes.
        let mut reading = pin!(next_frame(reader, self.magic));
        let mut pings = PingManager::new();
        // Dropped when the connection ends, which tells the callers of the requests still waiting.
        let mut registered = RegisteredRequests::default();
        let mut timeout_checks = time::interval(TIMEOUT_CHECK);
        timeout_checks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                (reader, frame) = &mut reading => {
                    reading.set(next_frame(reader, self.magic));
                    let (command, payload) = frame?;
                    self.handle_command(&mut writer, &mut pings, &mut registered, command, payload)
                        .await?;
                }
                Some(request) = outgoing.recv() => {
                    self.write(&mut writer, request.command(), &request.payload()).await?;
                    registered.register(request, Instant::now() + self.request_timeout);
                }
                _ = timeout_checks.tick() => registered.expire(Instant::now()),
                ping = pings.next_ping() => {
                    self.write(&mut writer, Command::Ping, &encode_to_vec(&ping?)).await?;
                }
                () = self.token.cancelled() => {
                    // The connection is ending either way: a failed close changes nothing.
                    let _ = writer.shutdown().await;
                    return Ok(());
                }
            }
        }
    }

    /// Sends our `version`, answers the peer's `version` with `verack`, and waits for the peer's
    /// `version` and `verack`. Other messages are dropped until then.
    async fn handshake(
        &self,
        stream: &mut TcpStream,
        address: SocketAddr,
    ) -> Result<PeerFeatures, Error> {
        let version = encode_to_vec(&our_version(address)?);
        self.write(stream, Command::Version, &version).await?;
        let mut features = None;
        let mut verack = false;
        loop {
            let (command, payload) = read_frame(stream, self.magic).await?;
            match Command::try_from(command.as_ref()) {
                Ok(Command::Version) => {
                    let version: VersionMessage = decode(Command::Version, &payload)?;
                    features = Some(PeerFeatures {
                        services: version.services,
                        version: version.version.into(),
                        user_agent: version.user_agent.into(),
                    });
                    self.write(stream, Command::Verack, &[]).await?;
                }
                Ok(Command::Verack) => verack = true,
                _ => {}
            }
            if verack && let Some(features) = features.take() {
                return Ok(features);
            }
        }
    }

    /// `docs/modules/net/README.md`, "Routing table".
    async fn handle_command(
        &self,
        writer: &mut OwnedWriteHalf,
        pings: &mut PingManager,
        registered: &mut RegisteredRequests,
        command_string: CommandString,
        payload: Vec<u8>,
    ) -> Result<(), Error> {
        let Ok(command) = Command::try_from(command_string.as_ref()) else {
            return Ok(());
        };
        // Exhaustive, so a new command must be given an owner.
        match command {
            Command::Ping => {
                let ping: Ping = decode(Command::Ping, &payload)?;
                let pong = encode_to_vec(&Pong::from_ping(&ping));
                self.write(writer, Command::Pong, &pong).await?;
            }
            Command::Pong => {
                let pong: Pong = decode(Command::Pong, &payload)?;
                pings.pong_received(&pong);
            }
            // `version` and `verack` after the features exchange; `sendheaders` from the peer is
            // not acted on, the node does not announce blocks.
            Command::Version | Command::Verack | Command::SendHeaders => {}
            Command::Headers => {
                // A `headers` that answers no request is an announcement.
                let response = HeadersResponse::decode(&payload)?;
                if registered.headers.offer_response(response).is_some() {
                    self.announce(command, payload)?;
                }
            }
            Command::Inv => {
                // A peer can keep announcing by hash even after `sendheaders`.
                let mut inventory: InventoryPayload = decode(command, &payload)?;
                let original_len = inventory.0.len();
                inventory
                    .0
                    .retain(|item| matches!(item, Inventory::Block(_)));
                if inventory.0.is_empty() {
                    return Ok(());
                }
                let payload = if inventory.0.len() == original_len {
                    payload
                } else {
                    encode_to_vec(&inventory)
                };
                self.announce(command, payload)?;
            }
            // A `block` or `notfound` that answers no request is dropped.
            Command::Block => {
                let _ = registered
                    .blocks
                    .offer_response(BlockResponse::decode(&payload)?);
            }
            Command::NotFound => {
                let _ = registered
                    .blocks
                    .offer_response(NotFoundResponse::decode(&payload)?);
            }
            // Not answered in v0.1.
            Command::GetHeaders | Command::GetData => {}
        }
        Ok(())
    }

    fn announce(&self, command: Command, payload: Vec<u8>) -> Result<(), QueueError> {
        self.queue.push(RoutedMessage {
            peer: self.peer,
            command,
            payload,
        })
    }

    async fn write<W: AsyncWrite + Unpin>(
        &self,
        writer: &mut W,
        command: Command,
        payload: &[u8],
    ) -> Result<(), Error> {
        let command = CommandString::try_from(command.name())?;
        time::timeout(
            WRITE_TIMEOUT,
            write_frame(writer, self.magic, command, payload),
        )
        .await
        .map_err(|_| Error::WriteTimeout)?
    }

    fn report(&self, event: Event) {
        // The receiver is gone only when net is shutting down.
        let report = Report {
            peer: self.peer,
            event,
        };
        let _ = self.reports.send(report);
    }
}

/// Reads the next frame and gives the reader back for the read after it.
async fn next_frame(
    mut reader: OwnedReadHalf,
    magic: Magic,
) -> (OwnedReadHalf, Result<Frame, Error>) {
    let frame = read_frame(&mut reader, magic).await;
    (reader, frame)
}

/// No services, `relay = false`, `start_height = 0`: `net` does not call `chain`.
fn our_version(receiver: SocketAddr) -> Result<VersionMessage, Error> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since_epoch| i64::try_from(since_epoch.as_secs()).ok())
        .ok_or(Error::Clock)?;
    let unspecified = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
    Ok(VersionMessage::new(
        PROTOCOL_VERSION,
        ServiceFlags::NONE,
        now,
        Address::new(&receiver, ServiceFlags::NONE),
        Address::new(&unspecified, ServiceFlags::NONE),
        rand::random(),
        UserAgent::from_nonstandard(&USER_AGENT),
        0,
    ))
}

pub fn decode<T>(command: Command, payload: &[u8]) -> Result<T, Error>
where
    T: Decode,
    <T::Decoder as Decoder>::Error: std::fmt::Debug,
{
    decode_from_slice(payload).map_err(|error| Error::Payload {
        command,
        reason: format!("{error:?}"),
    })
}
