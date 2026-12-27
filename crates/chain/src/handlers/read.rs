use bitcoin::{Block, BlockHash, BlockHeight, OutPoint};
use interfaces::chain::{ChainError, Coin, HeaderEntry, Tip};

use crate::handlers::StorageResultExt as _;
use crate::state::State;
use crate::tables::{Blocks, Coins, Undo};

pub fn header(state: &State, hash: BlockHash) -> Result<Option<HeaderEntry>, ChainError> {
    let index = state.read_index()?;
    Ok(index.header(&hash).cloned())
}

pub fn header_at(state: &State, height: BlockHeight) -> Result<Option<HeaderEntry>, ChainError> {
    let index = state.read_index()?;
    Ok(index.header_at(height).cloned())
}

pub fn block(state: &State, hash: BlockHash) -> Result<Option<Block>, ChainError> {
    state.store.get::<Blocks>(&hash).or_storage_err()
}

pub fn undo(state: &State, hash: BlockHash) -> Result<Option<Vec<Coin>>, ChainError> {
    state.store.get::<Undo>(&hash).or_storage_err()
}

pub fn tip(state: &State) -> Result<Tip, ChainError> {
    let index = state.read_index()?;
    index
        .tip()
        .ok_or_else(|| ChainError::storage("the index has no tip"))
}

pub fn coin(state: &State, outpoint: OutPoint) -> Result<Option<Coin>, ChainError> {
    state.store.get::<Coins>(&outpoint).or_storage_err()
}
