#![expect(unused_variables, reason = "written in a next step")]

use bitcoin::Block;
use interfaces::chain::ChainError;

use crate::state::State;

pub fn store_block(state: &State, block: Block) -> Result<(), ChainError> {
    todo!()
}
