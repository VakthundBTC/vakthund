//! The reorg machine (`docs/modules/block-sync/state-machines.md`, "Reorg machine").

use bitcoin::{BlockHash, BlockHeight};
use interfaces::chain::{Chain, ChainError};
use interfaces::net::Net;

use crate::context::{Context, ContextHolder};
use crate::error::Error;
use crate::machine::{Fork, Mode, Outcome, StateMachine};

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
pub enum State {
    Start,
    RevertOldBlocks,
    ConnectNewBlocks,
    RevertNewBlocks,
    ConnectOldBlocks,
}

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
pub enum Event {
    Fork,
    Append,
    OldBlocksReverted,
    BlockRejected,
    NewBlocksReverted,
}

pub struct ReorgMachine<N, C> {
    ctx: Context<N, C>,
    lca: BlockHash,
    /// The candidate's blocks after the LCA, in height order.
    new_blocks: Vec<BlockHash>,
    /// The active chain's blocks after the LCA, in height order; recorded in Start. k is their
    /// number.
    old_blocks: Vec<BlockHash>,

    /// State machine state
    state: State,
}

impl<N: Net, C: Chain> ReorgMachine<N, C> {
    /// Starts in Start, to move the tip to the fork's blocks.
    pub fn new(ctx: Context<N, C>, fork: Fork) -> Self {
        Self {
            ctx,
            state: State::Start,
            lca: fork.lca,
            new_blocks: fork.blocks,
            old_blocks: Vec::new(),
        }
    }

    async fn start(&mut self) -> Result<Outcome<Event>, Error> {
        let lca = self
            .ctx
            .chain
            .header(self.lca)
            .await?
            .ok_or(ChainError::UnknownHeader)?;

        let tip = self.ctx.chain.tip().await?;
        self.old_blocks.clear();

        for height in lca.height.to_u32() + 1..=tip.height.to_u32() {
            let entry = self
                .ctx
                .chain
                .header_at(BlockHeight::from_u32(height))
                .await?
                .ok_or(ChainError::UnknownHeader)?;

            self.old_blocks.push(entry.header.block_hash());
        }

        if self.old_blocks.is_empty() {
            Ok(Outcome::Event(Event::Append))
        } else {
            Ok(Outcome::Event(Event::Fork))
        }
    }

    async fn revert_old_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        let mut tip = self.ctx.chain.tip().await?;
        while tip.hash != self.lca {
            tip = self.ctx.chain.disconnect_tip().await?;
        }

        Ok(Outcome::Event(Event::OldBlocksReverted))
    }

    /// Only `Consensus` is a rejection of the block; any other error means the chain is not
    /// what the machine expects: a node failure.
    async fn connect_new_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        for &hash in &self.new_blocks {
            match self.ctx.chain.connect_block(hash).await {
                Ok(_) => {}
                Err(ChainError::Consensus { .. }) => {
                    self.ctx.invalid_blocks.insert(hash);
                    return Ok(Outcome::Event(Event::BlockRejected));
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Outcome::ModeChange(Mode::Standard))
    }

    async fn revert_new_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        let mut tip = self.ctx.chain.tip().await?;

        while tip.hash != self.lca {
            tip = self.ctx.chain.disconnect_tip().await?;
        }

        if self.old_blocks.is_empty() {
            Ok(Outcome::ModeChange(Mode::Standard))
        } else {
            Ok(Outcome::Event(Event::NewBlocksReverted))
        }
    }

    /// A rejection is a node failure: these blocks were connected before.
    async fn connect_old_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        for &hash in &self.old_blocks {
            self.ctx.chain.connect_block(hash).await?;
        }

        Ok(Outcome::ModeChange(Mode::Standard))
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

impl<N: Net, C: Chain> ContextHolder<N, C> for ReorgMachine<N, C> {
    fn context_mut(&mut self) -> &mut Context<N, C> {
        &mut self.ctx
    }

    fn into_context(self) -> Context<N, C> {
        self.ctx
    }
}
