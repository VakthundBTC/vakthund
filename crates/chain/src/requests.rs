//! A request per call, for the queue of its pool (`docs/modules/chain/README.md`, "Execution").

use bitcoin::block::Header;
use bitcoin::pow::Work;
use bitcoin::{Block, BlockHash, BlockHeight, OutPoint};
use interfaces::chain::{ChainError, Coin, HeaderEntry, Tip, ValidatedHeaders};
use tokio::sync::oneshot;

pub type Reply<T> = oneshot::Sender<Result<T, ChainError>>;

/// A call's input `C` and the reply for its answer `T`.
pub struct Request<C, T> {
    pub call: C,
    pub reply: Reply<T>,
}

pub enum OrdinaryRequest {
    StoreHeaders(Request<StoreHeadersRequest, ValidatedHeaders>),
    Header(Request<HeaderRequest, Option<HeaderEntry>>),
    HeaderAt(Request<HeaderAtRequest, Option<HeaderEntry>>),
    StoreBlock(Request<StoreBlockRequest, ()>),
    Block(Request<BlockRequest, Option<Block>>),
    Tip(Request<TipRequest, Tip>),
    Coin(Request<CoinRequest, Option<Coin>>),
    Stop,
}

pub enum CriticalRequest {
    ConnectBlock(Request<ConnectBlockRequest, Tip>),
    DisconnectTip(Request<DisconnectTipRequest, Tip>),
    Stop,
}

pub struct StoreHeadersRequest {
    pub headers: Vec<Header>,
    pub min_chain_work: Option<Work>,
}

pub struct HeaderRequest {
    pub hash: BlockHash,
}

pub struct HeaderAtRequest {
    pub height: BlockHeight,
}

pub struct StoreBlockRequest {
    pub block: Block,
}

pub struct BlockRequest {
    pub hash: BlockHash,
}

pub struct TipRequest;

pub struct CoinRequest {
    pub outpoint: OutPoint,
}

pub struct ConnectBlockRequest {
    pub hash: BlockHash,
}

pub struct DisconnectTipRequest;
