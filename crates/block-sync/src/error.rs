use interfaces::chain::ChainError;

/// Every error is a node failure.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An action emitted an event that its state has no transition for.
    #[error("{machine} machine: no transition from {state} on {event}")]
    Transition {
        machine: &'static str,
        state: String,
        event: String,
    },
    /// An action found the data its state holds missing.
    #[error("{machine} machine: {data} missing")]
    MissingData {
        machine: &'static str,
        data: &'static str,
    },
    /// `net` has dropped the push side of the queue.
    #[error("the announcement queue is closed")]
    QueueClosed,
    #[error("chain: {0}")]
    Chain(#[from] ChainError),
}
