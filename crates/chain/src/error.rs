use bitcoin::Network;
use store::StoreError;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network {0} is not supported")]
    UnsupportedNetwork(Network),
    #[error("store: {0}")]
    Store(#[from] StoreError),
}
