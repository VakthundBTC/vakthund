//! `block-sync` (`docs/modules/block-sync/README.md`).

mod block_sync;
mod config;
mod context;
mod error;
mod handle;
mod machine;
mod queue;

pub use block_sync::BlockSync;
pub use config::BlockSyncConfig;
pub use error::Error;
pub use handle::BlockSyncHandle;
pub use queue::{QueueReceiver, QueueSender, queue};

/// Headers in one `headers` message.
pub(crate) const MAX_HEADERS: usize = 2000;

/// As Core's `GetLocator`: the tip, the 10 heights before it, then steps that double, ending
/// with genesis. For 1000: 1000, 999, ..., 990, 988, 984, 976, 960, 928, 864, 736, 480, 0.
pub(crate) fn locator_heights(tip: u32) -> Vec<u32> {
    let mut heights = Vec::new();
    let mut height = tip;
    let mut step = 1u32;
    loop {
        heights.push(height);
        if height == 0 {
            return heights;
        }
        if heights.len() > 10 {
            step = step.saturating_mul(2);
        }
        height = height.saturating_sub(step);
    }
}
