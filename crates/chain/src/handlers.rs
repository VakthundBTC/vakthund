//! A handler per call. Handlers run on the blocking thread pool and never send requests to a
//! queue: they call internal functions directly. A poisoned index lock means a handler panicked
//! while writing, so it is answered with `Stopped`.
#![expect(
    unused_variables,
    reason = "the handlers are written in the next steps"
)]

use bitcoin::block::Header;
use bitcoin::{Block, BlockHash, BlockHeight, OutPoint};
use interfaces::chain::{ChainError, Coin, HeaderEntry, Tip, ValidatedHeaders};

use crate::state::State;
use crate::tables::{Blocks, Coins};

pub fn validate_headers(
    state: &State,
    headers: Vec<Header>,
) -> Result<ValidatedHeaders, ChainError> {
    todo!()
}

pub fn store_headers(state: &State, headers: Vec<Header>) -> Result<(), ChainError> {
    todo!()
}

pub fn header(state: &State, hash: BlockHash) -> Result<Option<HeaderEntry>, ChainError> {
    let index = state.index.read().map_err(|_| ChainError::Stopped)?;
    Ok(index.header(&hash).cloned())
}

pub fn header_at(state: &State, height: BlockHeight) -> Result<Option<HeaderEntry>, ChainError> {
    let index = state.index.read().map_err(|_| ChainError::Stopped)?;
    Ok(index.header_at(height).cloned())
}

pub fn store_block(state: &State, block: Block) -> Result<(), ChainError> {
    todo!()
}

pub fn block(state: &State, hash: BlockHash) -> Result<Option<Block>, ChainError> {
    state
        .store
        .get::<Blocks>(&hash)
        .map_err(|error| ChainError::Storage(error.to_string()))
}

pub fn tip(state: &State) -> Result<Tip, ChainError> {
    let index = state.index.read().map_err(|_| ChainError::Stopped)?;
    index
        .tip()
        .ok_or_else(|| ChainError::Storage("the index has no tip".to_string()))
}

pub fn coin(state: &State, outpoint: OutPoint) -> Result<Option<Coin>, ChainError> {
    state
        .store
        .get::<Coins>(&outpoint)
        .map_err(|error| ChainError::Storage(error.to_string()))
}

pub fn connect_block(state: &State, hash: BlockHash) -> Result<Tip, ChainError> {
    todo!()
}

pub fn disconnect_tip(state: &State) -> Result<Tip, ChainError> {
    todo!()
}
