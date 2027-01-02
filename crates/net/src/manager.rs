//! The owner of the peers (`docs/modules/net/README.md`, "Peers", "Stopping"): it starts and stops
//! the connections, applies their reports, and is the only writer of `peer-list`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bitcoin::block::Header;
use bitcoin::{BlockHash, Network};
use bitcoin_p2p_messages::{Magic, ServiceFlags};
use interfaces::net::{Blocks, Net, NetError, Peer, PeerId, PeerState};
use interfaces::queue::MessageQueue;
use store::{Store, StoreError, Table};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::time;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::config::NetConfig;
use crate::connection::{self, ConnectionHandle, Event, Report};
use crate::error::Error;
use crate::peer_list::{PeerList, PeerRecord, peer_id};
use crate::requests::{BlocksRequest, HeadersRequest, Request};

/// How long [`NetManager::run`] waits for the connections to close when it ends.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub struct NetManager<Q> {
    magic: Magic,
    reconnect_delay: Duration,
    request_timeout: Duration,
    queue: Arc<Q>,
    store: Store,
    peers: Mutex<PeerRegistry>,
    reports_tx: mpsc::UnboundedSender<Report>,
    /// Taken by [`NetManager::run`] for as long as it runs.
    reports: Mutex<mpsc::UnboundedReceiver<Report>>,
    /// Cancelled when [`NetManager::run`] ends. Every connection's token is its child.
    stopped: CancellationToken,
    /// Cancelled after [`STOP_TIMEOUT`] to drop connection tasks stuck in writes.
    aborted: CancellationToken,
    tracker: TaskTracker,
}

struct PeerRegistry {
    entries: BTreeMap<PeerId, PeerEntry>,
}

struct PeerEntry {
    address: SocketAddr,
    /// As stored in `peer-list`.
    record: PeerRecord,
    state: PeerState,
    /// Kept while the task waits to reconnect, so the peer is `Known` with a connection.
    connection: Option<ConnectionHandle>,
}

impl PeerRegistry {
    /// Whether the address is known. Its id taken by another address is an error.
    fn contains(&self, address: SocketAddr) -> Result<bool, NetError> {
        match self.entries.get(&peer_id(&address)) {
            None => Ok(false),
            Some(entry) if entry.address == address => Ok(true),
            Some(entry) => Err(NetError::IdCollision {
                address,
                existing: entry.address,
            }),
        }
    }

    /// For an address that is not known yet.
    fn insert(&mut self, address: SocketAddr, record: PeerRecord) -> PeerId {
        let id = peer_id(&address);
        let entry = PeerEntry {
            address,
            record,
            state: PeerState::Known,
            connection: None,
        };
        self.entries.insert(id, entry);
        id
    }

    fn get_mut(&mut self, id: PeerId) -> Result<&mut PeerEntry, NetError> {
        self.entries.get_mut(&id).ok_or(NetError::UnknownPeer(id))
    }
}

impl<Q: MessageQueue + 'static> NetManager<Q> {
    /// Opens `peer-list` under `<dir>/net/` and adds the configured peers to it. Nothing connects
    /// until [`NetManager::run`].
    pub fn open(
        config: &NetConfig,
        network: Network,
        dir: &Path,
        queue: Arc<Q>,
    ) -> Result<Self, Error> {
        let magic = Magic::try_from(network)?;
        let path = dir.join("net").join("peer-list");
        let store = Store::open(&path, &[PeerList::SPEC], None)?;
        if config.clear_peer_list {
            for (address, _) in store.load_all::<PeerList>()? {
                store.delete::<PeerList>(&address)?;
            }
        }
        let mut peers = PeerRegistry {
            entries: BTreeMap::new(),
        };
        for (address, record) in store.load_all::<PeerList>()? {
            if !peers.contains(address)? {
                peers.insert(address, record);
            }
        }
        // For a configured peer already in `peer-list`, its stored `keep_connected` wins.
        for address in &config.peers {
            if !peers.contains(*address)? {
                let record = PeerRecord {
                    keep_connected: true,
                    features: None,
                };
                store.put::<PeerList>(address, &record)?;
                peers.insert(*address, record);
            }
        }
        let (reports_tx, reports) = mpsc::unbounded_channel();
        Ok(Self {
            magic,
            reconnect_delay: Duration::from_secs(config.reconnect_delay_secs),
            request_timeout: Duration::from_secs(config.request_timeout_secs),
            queue,
            store,
            peers: Mutex::new(peers),
            reports_tx,
            reports: Mutex::new(reports),
            stopped: CancellationToken::new(),
            aborted: CancellationToken::new(),
            tracker: TaskTracker::new(),
        })
    }

    /// Runs until `stop` is cancelled or a node failure occurs, and closes every connection before
    /// it returns (`docs/modules/net/README.md`, "Stopping").
    pub async fn run(self: Arc<Self>, stop: CancellationToken) -> Result<(), Error> {
        let result = self.serve(&stop).await;
        self.close_connections().await;
        result
    }

    /// Connects to every peer with `keep_connected` and no connection yet, then applies the
    /// connections' reports.
    async fn serve(&self, stop: &CancellationToken) -> Result<(), Error> {
        let mut reports = self.reports.lock().await;
        {
            let mut peers = self.peers.lock().await;
            let ids: Vec<PeerId> = peers
                .entries
                .iter()
                .filter(|(_, entry)| entry.record.keep_connected && entry.connection.is_none())
                .map(|(id, _)| *id)
                .collect();
            for id in ids {
                self.start(&mut peers, id)?;
            }
        }
        loop {
            tokio::select! {
                report = reports.recv() => {
                    // The manager holds a sender, so the channel never closes.
                    self.apply(report.ok_or(Error::Closed)?).await?;
                }
                () = stop.cancelled() => return Ok(()),
            }
        }
    }

    /// Waits at most `STOP_TIMEOUT` for connections to close cleanly, then aborts any connection
    /// still blocked in a write so its channels drop.
    async fn close_connections(&self) {
        self.stopped.cancel();
        self.tracker.close();
        if time::timeout(STOP_TIMEOUT, self.tracker.wait())
            .await
            .is_err()
        {
            self.aborted.cancel();
            self.tracker.wait().await;
        }
    }

    async fn apply(&self, report: Report) -> Result<(), Error> {
        let Report { peer: id, event } = report;
        if let Event::Queue(error) = event {
            return Err(error.into());
        }
        let mut peers = self.peers.lock().await;
        // Reports of a stopped connection task may still be in the channel; they are dropped while
        // the peer has no connection. If `connect` starts a new task before they are applied, they
        // count as the new task's. Accepted: only the operator disconnects, so it takes a
        // `disconnect` and a `connect` within moments of each other.
        let Some(entry) = peers.entries.get_mut(&id) else {
            return Ok(());
        };
        if entry.connection.is_none() {
            return Ok(());
        }
        match event {
            Event::Reconnecting => entry.state = PeerState::Connecting,
            Event::Connected(features) => {
                let record = PeerRecord {
                    features: Some(features),
                    ..entry.record.clone()
                };
                self.store.put::<PeerList>(&entry.address, &record)?;
                entry.record = record;
                entry.state = PeerState::Connected;
            }
            Event::Disconnected(_) => entry.state = PeerState::Known,
            Event::Queue(_) => unreachable!("handled before locking peers"),
        }
        Ok(())
    }

    /// Written to `peer-list` first, so memory never holds a choice that is not stored.
    fn keep_connected(&self, entry: &mut PeerEntry, keep_connected: bool) -> Result<(), NetError> {
        if entry.record.keep_connected == keep_connected {
            return Ok(());
        }
        let record = PeerRecord {
            keep_connected,
            ..entry.record.clone()
        };
        self.store
            .put::<PeerList>(&entry.address, &record)
            .map_err(storage)?;
        entry.record = record;
        Ok(())
    }

    /// Gives the request to the peer's connection. The lock is released before the caller waits
    /// for the answer.
    async fn request(&self, id: PeerId, request: Request) -> Result<(), NetError> {
        let mut peers = self.peers.lock().await;
        let entry = peers.get_mut(id)?;
        match (&entry.state, &entry.connection) {
            (PeerState::Connected, Some(connection)) => connection.request(request),
            _ => Err(NetError::NotConnected(id)),
        }
    }

    fn start(&self, peers: &mut PeerRegistry, id: PeerId) -> Result<(), NetError> {
        let entry = peers.get_mut(id)?;
        let handle = connection::spawn(
            id,
            entry.address,
            self.magic,
            self.reconnect_delay,
            self.request_timeout,
            Arc::clone(&self.queue),
            self.reports_tx.clone(),
            self.stopped.child_token(),
            self.aborted.clone(),
            &self.tracker,
        );
        entry.connection = Some(handle);
        entry.state = PeerState::Connecting;
        Ok(())
    }
}

impl<Q: MessageQueue + 'static> Net for NetManager<Q> {
    async fn get_peers(
        &self,
        state: Option<PeerState>,
        required_features: Option<ServiceFlags>,
    ) -> Result<Vec<Peer>, NetError> {
        let peers = self.peers.lock().await;

        let mut peers: Vec<Peer> = peers
            .entries
            .iter()
            .filter(|(_, entry)| state.is_none_or(|state| entry.state == state))
            .map(|(id, entry)| peer(*id, entry))
            .collect();

        if let Some(required_features) = required_features {
            peers.retain(|peer| peer.has_features(required_features));
        }

        Ok(peers)
    }

    async fn get_peer(&self, id: PeerId) -> Result<Option<Peer>, NetError> {
        let peers = self.peers.lock().await;
        Ok(peers.entries.get(&id).map(|entry| peer(id, entry)))
    }

    async fn add_peer(&self, address: SocketAddr) -> Result<PeerId, NetError> {
        let mut peers = self.peers.lock().await;
        if peers.contains(address)? {
            return Ok(peer_id(&address));
        }
        let record = PeerRecord {
            keep_connected: false,
            features: None,
        };
        self.store
            .put::<PeerList>(&address, &record)
            .map_err(storage)?;
        Ok(peers.insert(address, record))
    }

    async fn remove_peer(&self, id: PeerId) -> Result<(), NetError> {
        let mut peers = self.peers.lock().await;
        let entry = peers.get_mut(id)?;
        // Also a peer waiting to reconnect: removing the entry would lose its task's handle.
        if entry.connection.is_some() {
            return Err(NetError::StillConnected(id));
        }
        self.store
            .delete::<PeerList>(&entry.address)
            .map_err(storage)?;
        peers.entries.remove(&id);
        Ok(())
    }

    async fn connect(&self, id: PeerId) -> Result<(), NetError> {
        let mut peers = self.peers.lock().await;
        let entry = peers.get_mut(id)?;
        self.keep_connected(entry, true)?;
        // A peer with a connection is connecting, connected, or waiting to reconnect.
        if entry.connection.is_none() {
            self.start(&mut peers, id)?;
        }
        Ok(())
    }

    async fn disconnect(&self, id: PeerId) -> Result<(), NetError> {
        let mut peers = self.peers.lock().await;
        let entry = peers.get_mut(id)?;
        self.keep_connected(entry, false)?;
        if let Some(connection) = entry.connection.take() {
            connection.stop();
        }
        entry.state = PeerState::Known;
        Ok(())
    }

    async fn get_headers(
        &self,
        id: PeerId,
        locator: Vec<BlockHash>,
        stop: BlockHash,
    ) -> Result<Vec<Header>, NetError> {
        let (reply, answer) = oneshot::channel();
        let request = HeadersRequest::new(locator, stop, reply);
        self.request(id, Request::Headers(request)).await?;
        // A dropped sender: the connection ended before the answer.
        answer.await.unwrap_or(Err(NetError::Disconnected))
    }

    async fn get_blocks(&self, id: PeerId, hashes: Vec<BlockHash>) -> Result<Blocks, NetError> {
        // Nothing would answer it.
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        let (reply, answer) = oneshot::channel();
        self.request(id, Request::Blocks(BlocksRequest::new(hashes, reply)))
            .await?;
        answer.await.unwrap_or(Err(NetError::Disconnected))
    }
}

/// As `chain`: the message is the store engine's error.
fn storage(error: StoreError) -> NetError {
    NetError::Storage(error.to_string())
}

fn peer(id: PeerId, entry: &PeerEntry) -> Peer {
    Peer {
        id,
        address: entry.address,
        keep_connected: entry.record.keep_connected,
        features: entry.record.features.clone(),
        state: entry.state,
    }
}
