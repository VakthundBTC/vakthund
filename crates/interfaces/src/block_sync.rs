//! Interface of `block-sync` (`docs/modules/block-sync/README.md`).

use std::future::Future;

/// High-level synchronization mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    Ibd,
    Standard,
    Reorg,
}

/// Snapshot of `block-sync`'s current mode and state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncStatus {
    pub mode: SyncMode,
    pub state: &'static str,
}

pub trait BlockSync: Send + Sync {
    /// Current mode and state, or `None` once `block-sync` has stopped.
    fn status(&self) -> impl Future<Output = Option<SyncStatus>> + Send;

    /// Stops `block-sync` and waits until its loop exits. Idempotent.
    fn stop(&self) -> impl Future<Output = ()> + Send;
}
