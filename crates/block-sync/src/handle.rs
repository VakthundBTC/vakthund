//! Handle for querying and stopping `block-sync` (`docs/architecture/overview.md`, "Lifecycle").

use interfaces::block_sync::{BlockSync, SyncStatus};
use tokio::sync::{mpsc, oneshot};

pub(crate) enum Command {
    Status(oneshot::Sender<SyncStatus>),
    Stop,
}

/// Sends commands to the running [`crate::BlockSync`] loop.
#[derive(Clone)]
pub struct BlockSyncHandle {
    pub(crate) commands: mpsc::UnboundedSender<Command>,
}

impl BlockSync for BlockSyncHandle {
    async fn status(&self) -> Option<SyncStatus> {
        let (reply, answer) = oneshot::channel();
        self.commands.send(Command::Status(reply)).ok()?;
        answer.await.ok()
    }

    async fn stop(&self) {
        if self.commands.send(Command::Stop).is_ok() {
            // Waits until `BlockSync::run` returns and drops the receiver (and the machine).
            self.commands.closed().await;
        }
    }
}
