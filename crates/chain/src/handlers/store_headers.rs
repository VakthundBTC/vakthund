#![expect(unused_variables, reason = "written in a next step")]

use bitcoin::block::Header;
use interfaces::chain::ChainError;

use crate::state::State;

pub fn store_headers(state: &State, headers: Vec<Header>) -> Result<(), ChainError> {
    todo!()
}
