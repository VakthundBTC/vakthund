use bitcoin::{Block, BlockHash, BlockHeight, OutPoint};
use interfaces::chain::{ChainError, Coin, HeaderEntry, Tip};

use crate::handlers::StorageResultExt as _;
use crate::state::State;
use crate::tables::{ActiveEntry, Blocks, Coins, Undo};

pub fn header(state: &State, hash: BlockHash) -> Result<Option<HeaderEntry>, ChainError> {
    state.with_index(|index| Ok(index.header(&hash).cloned()))
}

pub fn header_at(state: &State, height: BlockHeight) -> Result<Option<HeaderEntry>, ChainError> {
    state.with_index(|index| Ok(index.header_at(height).cloned()))
}

pub fn block(state: &State, hash: BlockHash) -> Result<Option<Block>, ChainError> {
    state.store.get::<Blocks>(&hash).or_storage_err()
}

pub fn undo(state: &State, hash: BlockHash) -> Result<Option<Vec<Coin>>, ChainError> {
    state.store.get::<Undo>(&hash).or_storage_err()
}

pub fn active_entry(state: &State, height: BlockHeight) -> Result<Option<ActiveEntry>, ChainError> {
    state.with_index(|index| Ok(index.active_entry(height)))
}

pub fn is_active(state: &State, hash: BlockHash, height: BlockHeight) -> Result<bool, ChainError> {
    state.with_index(|index| Ok(index.is_active(hash, height)))
}

pub fn tip(state: &State) -> Result<Tip, ChainError> {
    state.with_index(|index| index.tip())
}

pub fn coin(state: &State, outpoint: OutPoint) -> Result<Option<Coin>, ChainError> {
    state.store.get::<Coins>(&outpoint).or_storage_err()
}
