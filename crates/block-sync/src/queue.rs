//! The queue of header announcements (`docs/modules/block-sync/state-machines.md`, "Queue").

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use interfaces::queue::{MessageQueue, QueueError, RoutedMessage};
use tokio::sync::mpsc;

/// Of payloads.
const QUEUE_SIZE: usize = 256 * 1024 * 1024;

/// The push side, given to `net`, and the receiving end, given to [`crate::BlockSync`].
pub fn queue() -> (QueueSender, QueueReceiver) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let size = Arc::new(AtomicUsize::new(0));
    (
        QueueSender {
            sender,
            size: Arc::clone(&size),
        },
        QueueReceiver { receiver, size },
    )
}

pub struct QueueSender {
    sender: mpsc::UnboundedSender<RoutedMessage>,
    /// Bytes of the payloads in the queue.
    size: Arc<AtomicUsize>,
}

impl MessageQueue for QueueSender {
    fn push(&self, message: RoutedMessage) -> Result<(), QueueError> {
        let length = message.payload.len();
        self.size
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |size| {
                size.checked_add(length).filter(|&size| size <= QUEUE_SIZE)
            })
            .map_err(|_| QueueError::Full)?;
        // Fails only when block-sync has ended: nobody would read the message.
        let _ = self.sender.send(message);
        Ok(())
    }
}

pub struct QueueReceiver {
    receiver: mpsc::UnboundedReceiver<RoutedMessage>,
    size: Arc<AtomicUsize>,
}

impl QueueReceiver {
    /// Waits for the next announcement; `None` once `net` has dropped the push side.
    pub async fn recv(&mut self) -> Option<RoutedMessage> {
        let message = self.receiver.recv().await?;
        self.size.fetch_sub(message.payload.len(), Ordering::SeqCst);
        Some(message)
    }
}
