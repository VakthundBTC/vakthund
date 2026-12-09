//! `chain` (`docs/modules/chain/README.md`).

mod config;
mod consensus;
mod error;
mod handle;
mod handlers;
mod index;
mod requests;
mod state;
mod tables;
mod workers;

use std::path::Path;
use std::sync::Arc;

use bitcoin::Network;
use tokio::sync::mpsc;

pub use config::ChainConfig;
pub use error::Error;
pub use handle::ChainHandle;
pub use workers::Workers;

use crate::state::State;

/// Opens the `chain` store under `<dir>/chain/`. Calls on the handle are answered while
/// [`Workers::run`] runs.
pub fn open(
    config: &ChainConfig,
    network: Network,
    dir: &Path,
) -> Result<(ChainHandle, Workers), Error> {
    let state = Arc::new(State::open(config, network, dir)?);
    let (ordinary_sender, ordinary) = mpsc::unbounded_channel();
    let (critical_sender, critical) = mpsc::unbounded_channel();
    let handle = ChainHandle {
        ordinary: ordinary_sender,
        critical: critical_sender,
    };
    let workers = Workers {
        state,
        ordinary,
        critical,
    };
    Ok((handle, workers))
}
