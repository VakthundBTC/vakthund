use bitcoin::block::Header;
use bitcoin::pow::Work;
use bitcoin::{Block, BlockHash, BlockHeight, OutPoint};
use interfaces::chain::{Chain, ChainError, Coin, HeaderEntry, Tip, ValidatedHeaders};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::requests::{
    BlockRequest, CoinRequest, ConnectBlockRequest, CriticalRequest, DisconnectTipRequest,
    HeaderAtRequest, HeaderRequest, OrdinaryRequest, Request, StoreBlockRequest,
    StoreHeadersRequest, TipRequest,
};

/// Sends each call to the queue of its pool and awaits the answer.
#[derive(Clone)]
pub struct ChainHandle {
    pub(crate) ordinary: UnboundedSender<OrdinaryRequest>,
    pub(crate) critical: UnboundedSender<CriticalRequest>,
}

impl Chain for ChainHandle {
    async fn store_headers(
        &self,
        headers: Vec<Header>,
        min_chain_work: Option<Work>,
    ) -> Result<ValidatedHeaders, ChainError> {
        let input = StoreHeadersRequest {
            headers,
            min_chain_work,
        };
        call(&self.ordinary, OrdinaryRequest::StoreHeaders, input).await
    }

    async fn header(&self, hash: BlockHash) -> Result<Option<HeaderEntry>, ChainError> {
        call(
            &self.ordinary,
            OrdinaryRequest::Header,
            HeaderRequest { hash },
        )
        .await
    }

    async fn header_at(&self, height: BlockHeight) -> Result<Option<HeaderEntry>, ChainError> {
        call(
            &self.ordinary,
            OrdinaryRequest::HeaderAt,
            HeaderAtRequest { height },
        )
        .await
    }

    async fn store_block(&self, block: Block) -> Result<(), ChainError> {
        call(
            &self.ordinary,
            OrdinaryRequest::StoreBlock,
            StoreBlockRequest { block },
        )
        .await
    }

    async fn connect_block(&self, hash: BlockHash) -> Result<Tip, ChainError> {
        call(
            &self.critical,
            CriticalRequest::ConnectBlock,
            ConnectBlockRequest { hash },
        )
        .await
    }

    async fn block(&self, hash: BlockHash) -> Result<Option<Block>, ChainError> {
        call(
            &self.ordinary,
            OrdinaryRequest::Block,
            BlockRequest { hash },
        )
        .await
    }

    async fn tip(&self) -> Result<Tip, ChainError> {
        call(&self.ordinary, OrdinaryRequest::Tip, TipRequest).await
    }

    async fn disconnect_tip(&self) -> Result<Tip, ChainError> {
        call(
            &self.critical,
            CriticalRequest::DisconnectTip,
            DisconnectTipRequest,
        )
        .await
    }

    async fn coin(&self, outpoint: OutPoint) -> Result<Option<Coin>, ChainError> {
        call(
            &self.ordinary,
            OrdinaryRequest::Coin,
            CoinRequest { outpoint },
        )
        .await
    }

    fn stop(&self) {
        let _ = self.ordinary.send(OrdinaryRequest::Stop);
        let _ = self.critical.send(CriticalRequest::Stop);
    }
}

/// Wraps the input in its pool's request with `variant`, sends it and awaits the answer.
async fn call<R, C, T>(
    queue: &UnboundedSender<R>,
    variant: fn(Request<C, T>) -> R,
    input: C,
) -> Result<T, ChainError> {
    let (reply, answer) = oneshot::channel();
    queue
        .send(variant(Request { call: input, reply }))
        .map_err(|_| ChainError::Stopped)?;
    answer.await.map_err(|_| ChainError::Stopped)?
}
