#![expect(unused_variables, reason = "written in a next step")]

use interfaces::chain::{ChainError, Tip};

use crate::requests::ConnectBlockRequest;
use crate::state::State;

pub fn connect_block(
    state: &State,
    ConnectBlockRequest { hash }: ConnectBlockRequest,
) -> Result<Tip, ChainError> {
    todo!()
}
