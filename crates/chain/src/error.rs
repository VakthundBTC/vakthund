use bitcoin::Network;
use store::StoreError;
use tokio::task::JoinError;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network {0} is not supported")]
    UnsupportedNetwork(Network),
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("handler failed: {0}")]
    Handler(#[from] JoinError),
}
