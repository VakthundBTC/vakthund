use bitcoin::{Block, BlockHash, BlockHeight, OutPoint};
use interfaces::chain::{ChainError, Coin, HeaderEntry, Tip};

use crate::state::State;
use crate::tables::{Blocks, Coins};

pub fn header(state: &State, hash: BlockHash) -> Result<Option<HeaderEntry>, ChainError> {
    let index = state.index.read().map_err(|_| ChainError::Stopped)?;
    Ok(index.header(&hash).cloned())
}

pub fn header_at(state: &State, height: BlockHeight) -> Result<Option<HeaderEntry>, ChainError> {
    let index = state.index.read().map_err(|_| ChainError::Stopped)?;
    Ok(index.header_at(height).cloned())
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
