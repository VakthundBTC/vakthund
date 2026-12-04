//! `block-sync` (`docs/modules/block-sync/README.md`).

mod active_chain;
mod block_sync;
mod config;
mod error;
mod ibd;
mod machine;
mod queue;
mod reorg;
mod requests;
mod standard;

pub use block_sync::BlockSync;
pub use config::BlockSyncConfig;
pub use error::Error;
pub use queue::{QueueReceiver, QueueSender, queue};
