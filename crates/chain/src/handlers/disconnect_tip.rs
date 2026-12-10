use interfaces::chain::{ChainError, Tip};

use crate::state::State;

#[expect(unused_variables, reason = "written in a next step")]
pub fn disconnect_tip(state: &State) -> Result<Tip, ChainError> {
    todo!()
}
