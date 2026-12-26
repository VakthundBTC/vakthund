//! Interface of `chain` (`docs/modules/chain/README.md`). `connect_block` and `disconnect_tip` must
//! not overlap: the caller awaits one to its end before it starts another. Other calls may run
//! concurrently.

use std::fmt;
use std::future::Future;

use bitcoin::block::Header;
use bitcoin::pow::Work;
use bitcoin::{Block, BlockHash, BlockHeight, OutPoint, TxOut};

/// Bitcoin Core's reject reason of the failed check, e.g. `high-hash`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RejectReason(pub String);

impl fmt::Display for RejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderEntry {
    pub header: Header,
    pub height: BlockHeight,
    pub chain_work: Work,
    pub has_block: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tip {
    pub hash: BlockHash,
    pub height: BlockHeight,
    pub chain_work: Work,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coin {
    pub output: TxOut,
    /// Height of the block that created the output.
    pub height: BlockHeight,
    pub is_coinbase: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidatedHeaders {
    pub first_height: BlockHeight,
    pub last_height: BlockHeight,
    pub last_chain_work: Work,
}

/// A node failure: the caller must stop the node.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChainFailure {
    /// The store engine failed, or the stored data is inconsistent.
    #[error("storage failure: {0}")]
    Storage(String),
    /// The system clock cannot give the current time.
    #[error("clock failure: {0}")]
    Clock(String),
    /// `bitcoinkernel` failed unexpectedly during script verification.
    #[error("kernel failure: {0}")]
    Kernel(String),
    /// `chain` can no longer answer: a handler panicked.
    #[error("chain stopped")]
    Stopped,
}

/// Every variant except `Fatal` is a rejection that writes nothing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChainError {
    #[error("header is not stored")]
    UnknownHeader,
    #[error("first header's parent is not stored")]
    NotConnected,
    /// `index` is the position of the invalid header in the input.
    #[error("header {index} is invalid: {reason}")]
    InvalidHeader { index: usize, reason: RejectReason },
    #[error("block is not stored")]
    NoBlock,
    #[error("block's parent is not the tip block")]
    NotSequential,
    /// The block failed the checks in `store_block`.
    #[error("block is invalid: {reason}")]
    InvalidBlock { reason: RejectReason },
    #[error("block is invalid by consensus: {reason}")]
    Consensus { reason: RejectReason },
    #[error("genesis block cannot be disconnected")]
    TipIsGenesis,
    #[error("not enough work: {0}")]
    NotEnoughWork(Work),
    #[error(transparent)]
    Fatal(#[from] ChainFailure),
}

impl ChainError {
    pub fn invalid_header(index: usize, reason: impl Into<String>) -> Self {
        Self::InvalidHeader {
            index,
            reason: RejectReason(reason.into()),
        }
    }

    pub fn invalid_block(reason: impl Into<String>) -> Self {
        Self::InvalidBlock {
            reason: RejectReason(reason.into()),
        }
    }

    pub fn consensus(reason: impl Into<String>) -> Self {
        Self::Consensus {
            reason: RejectReason(reason.into()),
        }
    }

    pub fn storage(reason: impl Into<String>) -> Self {
        Self::Fatal(ChainFailure::Storage(reason.into()))
    }
}

/// Every call can also return `Fatal`.
pub trait Chain: Send + Sync {
    /// Headers in chain order, each extending the previous. Rejects if the last header's chain
    /// work is not greater than `min_chain_work`.
    ///
    /// Errors: `NotConnected`, `InvalidHeader`, `NotEnoughWork`.
    fn store_headers(
        &self,
        headers: Vec<Header>,
        min_chain_work: Option<Work>,
    ) -> impl Future<Output = Result<ValidatedHeaders, ChainError>> + Send;

    fn header(
        &self,
        hash: BlockHash,
    ) -> impl Future<Output = Result<Option<HeaderEntry>, ChainError>> + Send;

    /// The header at this height on the active chain.
    fn header_at(
        &self,
        height: BlockHeight,
    ) -> impl Future<Output = Result<Option<HeaderEntry>, ChainError>> + Send;

    /// Runs the block structure, Merkle root and witness commitment checks. Storing an already
    /// stored block succeeds.
    ///
    /// Errors: `UnknownHeader`, `InvalidBlock`.
    fn store_block(&self, block: Block) -> impl Future<Output = Result<(), ChainError>> + Send;

    /// Runs the checks with context and moves the tip to the block. Returns the new tip.
    ///
    /// Errors: `UnknownHeader`, `NoBlock`, `NotSequential`, `Consensus`.
    fn connect_block(
        &self,
        hash: BlockHash,
    ) -> impl Future<Output = Result<Tip, ChainError>> + Send;

    fn block(
        &self,
        hash: BlockHash,
    ) -> impl Future<Output = Result<Option<Block>, ChainError>> + Send;

    fn tip(&self) -> impl Future<Output = Result<Tip, ChainError>> + Send;

    /// Reverts the tip block and moves the tip to its parent. Returns the new tip.
    ///
    /// Errors: `TipIsGenesis`.
    fn disconnect_tip(&self) -> impl Future<Output = Result<Tip, ChainError>> + Send;

    fn coin(
        &self,
        outpoint: OutPoint,
    ) -> impl Future<Output = Result<Option<Coin>, ChainError>> + Send;
}
