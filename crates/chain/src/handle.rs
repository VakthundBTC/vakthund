use std::sync::Arc;

use bitcoin::block::Header;
use bitcoin::pow::Work;
use bitcoin::{Block, BlockHash, BlockHeight, OutPoint};
use interfaces::chain::{
    Chain, ChainError, ChainFailure, Coin, HeaderEntry, Tip, ValidatedHeaders,
};
use tokio::task;

use crate::handlers;
use crate::state::State;

/// Runs the handler of each call (`docs/modules/chain/README.md`, "Execution").
#[derive(Clone)]
pub struct ChainHandle {
    pub(crate) state: Arc<State>,
}

impl ChainHandle {
    /// Runs a handler that uses the store or validates a block on the blocking thread pool. The
    /// handler runs to its end even if the caller stops waiting.
    async fn run_blocking<T: Send + 'static>(
        &self,
        handler: impl FnOnce(&State) -> Result<T, ChainError> + Send + 'static,
    ) -> Result<T, ChainError> {
        let state = Arc::clone(&self.state);
        task::spawn_blocking(move || handler(&state))
            .await
            .map_err(|_| ChainFailure::Stopped)?
    }
}

impl Chain for ChainHandle {
    async fn store_headers(
        &self,
        headers: Vec<Header>,
        min_chain_work: Option<Work>,
    ) -> Result<ValidatedHeaders, ChainError> {
        self.run_blocking(move |state| handlers::store_headers(state, &headers, min_chain_work))
            .await
    }

    async fn header(&self, hash: BlockHash) -> Result<Option<HeaderEntry>, ChainError> {
        handlers::header(&self.state, hash)
    }

    async fn header_at(&self, height: BlockHeight) -> Result<Option<HeaderEntry>, ChainError> {
        handlers::header_at(&self.state, height)
    }

    async fn store_block(&self, block: Block) -> Result<(), ChainError> {
        self.run_blocking(move |state| handlers::store_block(state, &block))
            .await
    }

    async fn connect_block(&self, hash: BlockHash) -> Result<Tip, ChainError> {
        self.run_blocking(move |state| handlers::connect_block(state, hash))
            .await
    }

    async fn block(&self, hash: BlockHash) -> Result<Option<Block>, ChainError> {
        self.run_blocking(move |state| handlers::block(state, hash))
            .await
    }

    async fn tip(&self) -> Result<Tip, ChainError> {
        handlers::tip(&self.state)
    }

    async fn disconnect_tip(&self) -> Result<Tip, ChainError> {
        self.run_blocking(handlers::disconnect_tip).await
    }

    async fn coin(&self, outpoint: OutPoint) -> Result<Option<Coin>, ChainError> {
        self.run_blocking(move |state| handlers::coin(state, outpoint))
            .await
    }
}
