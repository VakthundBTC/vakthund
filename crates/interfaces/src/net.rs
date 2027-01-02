//! Interface of `net` (`docs/modules/net/README.md`).

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;

use bitcoin::block::Header;
use bitcoin::{Block, BlockHash};
use bitcoin_p2p_messages::ServiceFlags;

/// Commands recognized by `net` (`docs/modules/net/README.md`, "Routing table").
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumString, strum::IntoStaticStr,
)]
#[strum(serialize_all = "lowercase")]
pub enum Command {
    Version,
    Verack,
    SendHeaders,
    Ping,
    Pong,
    Headers,
    Block,
    Inv,
    NotFound,
    GetHeaders,
    GetData,
}

impl Command {
    pub fn name(self) -> &'static str {
        self.into()
    }
}

/// Derived by `net` from the peer's address, so it stays the same across restarts. Shown as 16
/// hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PeerId(pub u64);

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({self})")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid peer id: expected 16 hex digits")]
pub struct ParsePeerIdError;

impl FromStr for PeerId {
    type Err = ParsePeerIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() != 16 || !s.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ParsePeerIdError);
        }
        u64::from_str_radix(s, 16)
            .map(Self)
            .map_err(|_| ParsePeerIdError)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PeerState {
    Known,
    Connecting,
    Connected,
}

/// Taken from the peer's `version` message during the features exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerFeatures {
    pub services: ServiceFlags,
    pub version: u32,
    pub user_agent: String,
}

/// A `peer-list` row (address, `keep_connected`, features) with the peer's in-memory fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub id: PeerId,
    pub address: SocketAddr,
    /// Set by `connect`, cleared by `disconnect`: whether the peer is connected at start-up.
    pub keep_connected: bool,
    /// `None` until the first features exchange with the peer.
    pub features: Option<PeerFeatures>,
    pub state: PeerState,
}

impl Peer {
    pub fn has_features(&self, features: ServiceFlags) -> bool {
        let Some(peer_features) = self.features.as_ref() else {
            return false;
        };
        peer_features.services.has(features)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetError {
    /// A request got no answer (`docs/modules/net/README.md`, "Requests"); not a node failure:
    /// the caller may try again or give up on the peer.
    #[error("no answer within the request timeout")]
    Timeout,
    #[error("the connection ended while the request waited")]
    Disconnected,
    #[error("peer {0} is not connected")]
    NotConnected(PeerId),
    #[error("unknown peer {0}")]
    UnknownPeer(PeerId),
    #[error("peer {0} is connecting or connected")]
    StillConnected(PeerId),
    #[error("{address} gets the same peer id as {existing}")]
    IdCollision {
        address: SocketAddr,
        existing: SocketAddr,
    },
    /// The store engine failed; the message is the engine's error.
    #[error("storage failure: {0}")]
    Storage(String),
}

/// For each hash asked for, in order: the block, or `None` when the peer answered `notfound`.
pub type Blocks = Vec<(BlockHash, Option<Block>)>;

/// Every call that takes a peer id, except `get_peer`, fails for an unknown one.
pub trait Net: Send + Sync {
    fn get_peers(
        &self,
        state: Option<PeerState>,
        required_features: Option<ServiceFlags>,
    ) -> impl Future<Output = Result<Vec<Peer>, NetError>> + Send;

    fn get_peer(&self, id: PeerId) -> impl Future<Output = Result<Option<Peer>, NetError>> + Send;

    /// Stores the peer in `peer-list` as `Known`; does not connect. A known address returns its
    /// peer.
    fn add_peer(
        &self,
        address: SocketAddr,
    ) -> impl Future<Output = Result<PeerId, NetError>> + Send;

    /// Removes the peer from `peer-list`. Fails for a peer that is not `Known` or that `net` is
    /// waiting to reconnect to: disconnect first.
    fn remove_peer(&self, id: PeerId) -> impl Future<Output = Result<(), NetError>> + Send;

    /// Starts the connection flow if the peer is `Known` and `net` is not waiting to reconnect to
    /// it; does nothing otherwise.
    fn connect(&self, id: PeerId) -> impl Future<Output = Result<(), NetError>> + Send;

    /// Stops the connection and the reconnects; the peer becomes `Known` and stays in `peer-list`.
    fn disconnect(&self, id: PeerId) -> impl Future<Output = Result<(), NetError>> + Send;

    /// Sends `getheaders` and returns the headers of the peer's answer, possibly none.
    fn get_headers(
        &self,
        id: PeerId,
        locator: Vec<BlockHash>,
        stop: BlockHash,
    ) -> impl Future<Output = Result<Vec<Header>, NetError>> + Send;

    /// Sends `getdata` (`MSG_WITNESS_BLOCK`) for the hashes and returns the peer's answer to each.
    fn get_blocks(
        &self,
        id: PeerId,
        hashes: Vec<BlockHash>,
    ) -> impl Future<Output = Result<Blocks, NetError>> + Send;

    /// Closes every connection and waits for them, for a bounded time; `keep_connected` is kept.
    fn stop(&self) -> impl Future<Output = Result<(), NetError>> + Send;
}

impl<N: Net> Net for Arc<N> {
    fn get_peers(
        &self,
        state: Option<PeerState>,
        required_features: Option<ServiceFlags>,
    ) -> impl Future<Output = Result<Vec<Peer>, NetError>> + Send {
        (**self).get_peers(state, required_features)
    }

    fn get_peer(&self, id: PeerId) -> impl Future<Output = Result<Option<Peer>, NetError>> + Send {
        (**self).get_peer(id)
    }

    fn add_peer(
        &self,
        address: SocketAddr,
    ) -> impl Future<Output = Result<PeerId, NetError>> + Send {
        (**self).add_peer(address)
    }

    fn remove_peer(&self, id: PeerId) -> impl Future<Output = Result<(), NetError>> + Send {
        (**self).remove_peer(id)
    }

    fn connect(&self, id: PeerId) -> impl Future<Output = Result<(), NetError>> + Send {
        (**self).connect(id)
    }

    fn disconnect(&self, id: PeerId) -> impl Future<Output = Result<(), NetError>> + Send {
        (**self).disconnect(id)
    }

    fn get_headers(
        &self,
        id: PeerId,
        locator: Vec<BlockHash>,
        stop: BlockHash,
    ) -> impl Future<Output = Result<Vec<Header>, NetError>> + Send {
        (**self).get_headers(id, locator, stop)
    }

    fn get_blocks(
        &self,
        id: PeerId,
        hashes: Vec<BlockHash>,
    ) -> impl Future<Output = Result<Blocks, NetError>> + Send {
        (**self).get_blocks(id, hashes)
    }

    fn stop(&self) -> impl Future<Output = Result<(), NetError>> + Send {
        (**self).stop()
    }
}
