//! The reorg machine (`docs/modules/block-sync/state-machines.md`, "Reorg machine").
#![expect(dead_code, reason = "the actions are not written yet")]

use bitcoin::BlockHash;
use interfaces::chain::Chain;
use interfaces::net::Net;

use crate::block_sync::BlockSync;
use crate::error::Error;
use crate::machine::{Outcome, StateMachine};

#[derive(Debug, Clone, Copy)]
pub enum State {
    Start,
    RevertOldBlocks,
    ConnectNewBlocks,
    RevertNewBlocks,
    ConnectOldBlocks,
}

#[derive(Debug, Clone, Copy)]
pub enum Event {
    Fork,
    Append,
    OldBlocksReverted,
    BlockRejected,
    NewBlocksReverted,
}

pub struct ReorgMachine<N, C> {
    cx: BlockSync<N, C>,
    state: State,
    lca: BlockHash,
    /// The candidate's blocks after the LCA, in height order.
    new_blocks: Vec<BlockHash>,
    /// tip − height(LCA), computed in Start.
    k: Option<u32>,
    /// The active chain's blocks after the LCA, in height order; recorded in Start when k > 0.
    old_blocks: Vec<BlockHash>,
}

impl<N: Net, C: Chain> ReorgMachine<N, C> {
    pub fn new(cx: BlockSync<N, C>, lca: BlockHash, new_blocks: Vec<BlockHash>) -> Self {
        Self {
            cx,
            state: State::Start,
            lca,
            new_blocks,
            k: None,
            old_blocks: Vec::new(),
        }
    }

    pub fn into_context(self) -> BlockSync<N, C> {
        self.cx
    }

    async fn start(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn revert_old_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn connect_new_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn revert_new_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn connect_old_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }
}

impl<N: Net, C: Chain> StateMachine for ReorgMachine<N, C> {
    const NAME: &'static str = "reorg";
    type State = State;
    type Event = Event;

    fn state(&self) -> State {
        self.state
    }

    fn set_state(&mut self, state: State) {
        self.state = state;
    }

    async fn act(&mut self) -> Result<Outcome<Event>, Error> {
        match self.state {
            State::Start => self.start().await,
            State::RevertOldBlocks => self.revert_old_blocks().await,
            State::ConnectNewBlocks => self.connect_new_blocks().await,
            State::RevertNewBlocks => self.revert_new_blocks().await,
            State::ConnectOldBlocks => self.connect_old_blocks().await,
        }
    }

    fn next(state: State, event: Event) -> Option<State> {
        use {Event::*, State::*};
        Some(match (state, event) {
            (Start, Fork) => RevertOldBlocks,
            (Start, Append) => ConnectNewBlocks,
            (RevertOldBlocks, OldBlocksReverted) => ConnectNewBlocks,
            (ConnectNewBlocks, BlockRejected) => RevertNewBlocks,
            (RevertNewBlocks, NewBlocksReverted) => ConnectOldBlocks,
            _ => return None,
        })
    }
}
