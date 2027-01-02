//! The `block-sync` interface for other modules (`docs/modules/block-sync/README.md`).

use interfaces::block_sync::{BlockSync, SyncStatus};
use tokio::sync::watch;

/// Reads the status that the running [`crate::BlockSync`] loop publishes, without waiting for it.
#[derive(Clone)]
pub struct BlockSyncHandle {
    pub(crate) status: watch::Receiver<Option<SyncStatus>>,
}

impl BlockSync for BlockSyncHandle {
    fn status(&self) -> Option<SyncStatus> {
        *self.status.borrow()
    }
}
