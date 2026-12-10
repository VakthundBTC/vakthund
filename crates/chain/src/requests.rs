//! A request per call, for the queue of its pool (`docs/modules/chain/README.md`, "Execution").

use bitcoin::block::Header;
use bitcoin::{Block, BlockHash, BlockHeight, OutPoint};
use interfaces::chain::{ChainError, Coin, HeaderEntry, Tip, ValidatedHeaders};
use tokio::sync::oneshot;

pub type Reply<T> = oneshot::Sender<Result<T, ChainError>>;

pub enum OrdinaryRequest {
    ValidateHeaders {
        headers: Vec<Header>,
        reply: Reply<ValidatedHeaders>,
    },
    StoreHeaders {
        headers: Vec<Header>,
        reply: Reply<()>,
    },
    Header {
        hash: BlockHash,
        reply: Reply<Option<HeaderEntry>>,
    },
    HeaderAt {
        height: BlockHeight,
        reply: Reply<Option<HeaderEntry>>,
    },
    StoreBlock {
        block: Block,
        reply: Reply<()>,
    },
    Block {
        hash: BlockHash,
        reply: Reply<Option<Block>>,
    },
    Tip {
        reply: Reply<Tip>,
    },
    Coin {
        outpoint: OutPoint,
        reply: Reply<Option<Coin>>,
    },
}

pub enum CriticalRequest {
    ConnectBlock { hash: BlockHash, reply: Reply<Tip> },
    DisconnectTip { reply: Reply<Tip> },
}
