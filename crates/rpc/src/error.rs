//! Server lifecycle errors and JSON-RPC 2.0 call errors.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;

use interfaces::chain::ChainError;
use interfaces::net::NetError;
use jsonrpsee::types::ErrorObjectOwned;
use jsonrpsee::types::error::{INTERNAL_ERROR_CODE, INVALID_PARAMS_CODE};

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

/// The error of a call.
#[derive(Debug, thiserror::Error)]
pub enum RpcError {
    #[error("{0}")]
    InvalidParams(String),
    #[error(transparent)]
    Chain(#[from] ChainError),
    #[error(transparent)]
    Net(#[from] NetError),
}

impl RpcError {
    /// `docs/modules/rpc/README.md`, "Errors".
    fn code(&self) -> i32 {
        match self {
            Self::InvalidParams(_) => INVALID_PARAMS_CODE,
            Self::Net(NetError::UnknownPeer(_)) => -1,
            Self::Net(NetError::StillConnected(_)) => -2,
            Self::Net(NetError::IdCollision { .. }) => -3,
            Self::Chain(_) | Self::Net(_) => INTERNAL_ERROR_CODE,
        }
    }
}

impl From<RpcError> for ErrorObjectOwned {
    fn from(error: RpcError) -> Self {
        Self::owned(error.code(), error.to_string(), None::<()>)
    }
}
