#![expect(unused_variables, reason = "written in a next step")]

use bitcoin::BlockHash;
use interfaces::chain::{ChainError, Tip};

use crate::state::State;

pub fn connect_block(state: &State, hash: BlockHash) -> Result<Tip, ChainError> {
    todo!()
}
