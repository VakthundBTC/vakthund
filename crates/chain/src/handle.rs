use bitcoin::block::Header;
use bitcoin::{Block, BlockHash, BlockHeight, OutPoint};
use interfaces::chain::{Chain, ChainError, Coin, HeaderEntry, Tip, ValidatedHeaders};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::requests::{CriticalRequest, OrdinaryRequest, Reply};

/// Sends each call to the queue of its pool and awaits the answer.
#[derive(Clone)]
pub struct ChainHandle {
    pub(crate) ordinary: UnboundedSender<OrdinaryRequest>,
    pub(crate) critical: UnboundedSender<CriticalRequest>,
}

impl Chain for ChainHandle {
    async fn validate_headers(&self, headers: Vec<Header>) -> Result<ValidatedHeaders, ChainError> {
        call(&self.ordinary, |reply| OrdinaryRequest::ValidateHeaders {
            headers,
            reply,
        })
        .await
    }

    async fn store_headers(&self, headers: Vec<Header>) -> Result<(), ChainError> {
        call(&self.ordinary, |reply| OrdinaryRequest::StoreHeaders {
            headers,
            reply,
        })
        .await
    }

    async fn header(&self, hash: BlockHash) -> Result<Option<HeaderEntry>, ChainError> {
        call(&self.ordinary, |reply| OrdinaryRequest::Header {
            hash,
            reply,
        })
        .await
    }

    async fn header_at(&self, height: BlockHeight) -> Result<Option<HeaderEntry>, ChainError> {
        call(&self.ordinary, |reply| OrdinaryRequest::HeaderAt {
            height,
            reply,
        })
        .await
    }

    async fn store_block(&self, block: Block) -> Result<(), ChainError> {
        call(&self.ordinary, |reply| OrdinaryRequest::StoreBlock {
            block,
            reply,
        })
        .await
    }

    async fn connect_block(&self, hash: BlockHash) -> Result<Tip, ChainError> {
        call(&self.critical, |reply| CriticalRequest::ConnectBlock {
            hash,
            reply,
        })
        .await
    }

    async fn block(&self, hash: BlockHash) -> Result<Option<Block>, ChainError> {
        call(&self.ordinary, |reply| OrdinaryRequest::Block {
            hash,
            reply,
        })
        .await
    }

    async fn tip(&self) -> Result<Tip, ChainError> {
        call(&self.ordinary, |reply| OrdinaryRequest::Tip { reply }).await
    }

    async fn disconnect_tip(&self) -> Result<Tip, ChainError> {
        call(&self.critical, |reply| CriticalRequest::DisconnectTip {
            reply,
        })
        .await
    }

    async fn coin(&self, outpoint: OutPoint) -> Result<Option<Coin>, ChainError> {
        call(&self.ordinary, |reply| OrdinaryRequest::Coin {
            outpoint,
            reply,
        })
        .await
    }
}

/// Sends the request to the queue and awaits its answer.
async fn call<R, T>(
    queue: &UnboundedSender<R>,
    request: impl FnOnce(Reply<T>) -> R,
) -> Result<T, ChainError> {
    let (reply, answer) = oneshot::channel();
    queue
        .send(request(reply))
        .map_err(|_| ChainError::Stopped)?;
    answer.await.map_err(|_| ChainError::Stopped)?
}
