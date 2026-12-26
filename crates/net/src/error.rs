use bitcoin_p2p_messages::message::CommandStringError;

use bitcoin_p2p_messages::{Magic, UnknownNetworkError};
use interfaces::net::NetError;
use interfaces::queue::QueueError;
use store::StoreError;

use crate::connection::{CONNECT_TIMEOUT, WRITE_TIMEOUT};
use crate::ping::PONG_TIMEOUT;
use crate::routing::Command;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Network(#[from] UnknownNetworkError),
    #[error("connection failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid message header: {0}")]
    Header(String),
    #[error("wrong network magic: {0:?}")]
    Magic(Magic),
    #[error("payload of {0} bytes exceeds the limit")]
    TooLong(usize),
    #[error("checksum does not match the payload")]
    Checksum,
    #[error("undecodable {} payload: {reason}", .command.name())]
    Payload { command: Command, reason: String },
    #[error("connection flow did not complete in {:?}", CONNECT_TIMEOUT)]
    ConnectTimeout,
    #[error("write did not complete in {:?}", WRITE_TIMEOUT)]
    WriteTimeout,
    #[error("no pong for {:?}", PONG_TIMEOUT)]
    PongTimeout,
    /// A node failure: the node must stop.
    #[error("block-sync queue: {0}")]
    Queue(#[from] QueueError),
    #[error(transparent)]
    Command(#[from] CommandStringError),
    #[error("the system clock is before 1970 or too far in the future")]
    Clock,
    #[error("the connection has ended")]
    Closed,
    /// The peers' state, while `net` opens or runs.
    #[error(transparent)]
    Peers(#[from] NetError),
    /// A node failure: the node must stop.
    #[error("storage failure: {0}")]
    Storage(#[from] StoreError),
}
