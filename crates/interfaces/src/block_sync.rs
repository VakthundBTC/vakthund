//! Interface of `block-sync` (`docs/modules/block-sync/README.md`).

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
    /// The latest mode and state, or `None` until `block-sync` has started. Never waits.
    fn status(&self) -> Option<SyncStatus>;
}
