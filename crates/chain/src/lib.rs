//! `chain` (`docs/modules/chain/README.md`).

mod config;
mod consensus;
mod error;
mod handle;
mod handlers;
mod index;
mod state;
mod tables;

use std::path::Path;
use std::sync::Arc;

use bitcoin::Network;

pub use config::ChainConfig;
pub use error::Error;
pub use handle::ChainHandle;

use crate::state::State;

/// Opens the `chain` store under `<dir>/chain/`.
pub fn open(config: &ChainConfig, network: Network, dir: &Path) -> Result<ChainHandle, Error> {
    let state = Arc::new(State::open(config, network, dir)?);
    Ok(ChainHandle { state })
}
