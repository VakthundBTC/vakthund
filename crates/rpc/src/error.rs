//! Server lifecycle errors and JSON-RPC 2.0 call errors.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;

use interfaces::chain::ChainError;
use interfaces::net::NetError;
use jsonrpsee::types::ErrorObjectOwned;

/// Standard JSON-RPC 2.0 error codes.
pub const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL_ERROR: i32 = -32603;

/// Domain-level application error codes.
pub const PEER_NOT_FOUND: i32 = -1;
pub const PEER_STILL_CONNECTED: i32 = -2;
pub const PEER_ID_COLLISION: i32 = -3;

/// Fatal server errors (bind or serve failure).
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot bind rpc listener on {address}: {source}")]
    Bind {
        address: SocketAddr,
        source: io::Error,
    },
    #[error("cannot bind unix rpc socket at {}: {source}", path.display())]
    BindUnix { path: PathBuf, source: io::Error },
    #[error("unix rpc socket already in use: {}", .0.display())]
    SocketInUse(PathBuf),
    #[error("rpc server failed: {0}")]
    Serve(io::Error),
}

/// Error returned inside a JSON-RPC 2.0 error response.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("rpc error {code}: {message}")]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

impl RpcError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(INTERNAL_ERROR, message)
    }
}

impl From<RpcError> for ErrorObjectOwned {
    fn from(error: RpcError) -> Self {
        Self::owned(error.code, error.message, None::<()>)
    }
}

impl From<ChainError> for RpcError {
    fn from(error: ChainError) -> Self {
        Self::internal(error.to_string())
    }
}

impl From<NetError> for RpcError {
    fn from(error: NetError) -> Self {
        match error {
            NetError::UnknownPeer(_) => Self::new(PEER_NOT_FOUND, error.to_string()),
            NetError::StillConnected(_) => Self::new(PEER_STILL_CONNECTED, error.to_string()),
            NetError::IdCollision { .. } => Self::new(PEER_ID_COLLISION, error.to_string()),
            NetError::Timeout
            | NetError::Disconnected
            | NetError::NotConnected(_)
            | NetError::Storage(_) => Self::internal(error.to_string()),
        }
    }
}
