//! A handler per call. Handlers run on the blocking thread pool and never send requests to a
//! queue: they call internal functions directly.
#![expect(
    unused_variables,
    reason = "the handlers are written in the next steps"
)]

use bitcoin::block::Header;
use bitcoin::{Block, BlockHash, BlockHeight, OutPoint};
use interfaces::chain::{ChainError, Coin, HeaderEntry, Tip, ValidatedHeaders};

use crate::state::State;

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
    todo!()
}

pub fn header_at(state: &State, height: BlockHeight) -> Result<Option<HeaderEntry>, ChainError> {
    todo!()
}

pub fn store_block(state: &State, block: Block) -> Result<(), ChainError> {
    todo!()
}

pub fn block(state: &State, hash: BlockHash) -> Result<Option<Block>, ChainError> {
    todo!()
}

pub fn tip(state: &State) -> Result<Tip, ChainError> {
    todo!()
}

pub fn coin(state: &State, outpoint: OutPoint) -> Result<Option<Coin>, ChainError> {
    todo!()
}

pub fn connect_block(state: &State, hash: BlockHash) -> Result<Tip, ChainError> {
    todo!()
}

pub fn disconnect_tip(state: &State) -> Result<Tip, ChainError> {
    todo!()
}
