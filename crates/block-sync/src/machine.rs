//! How a machine runs (`docs/modules/block-sync/state-machines.md`, "Actions and transitions").

use std::fmt::Debug;
use std::future::Future;

use bitcoin::BlockHash;
use interfaces::chain::Chain;
use interfaces::net::Net;

use crate::block_sync::BlockSync;
use crate::error::Error;
use crate::ibd::IbdMachine;
use crate::reorg::ReorgMachine;
use crate::standard::StandardMachine;

#[expect(dead_code, reason = "constructed by the actions, not written yet")]
pub enum Mode {
    Ibd,
    Standard,
    /// The candidate's LCA and its blocks after the LCA, in height order.
    Reorg {
        lca: BlockHash,
        blocks: Vec<BlockHash>,
    },
}

#[expect(dead_code, reason = "constructed by the actions, not written yet")]
pub enum Outcome<E> {
    Event(E),
    /// Emitted by a terminal state, instead of an event.
    ModeChange(Mode),
}

pub trait StateMachine {
    const NAME: &'static str;
    type State: Copy + Debug;
    type Event: Copy + Debug;

    fn state(&self) -> Self::State;
    fn set_state(&mut self, state: Self::State);

    /// The action of the current state. Changes the machine's data, never its state.
    fn act(&mut self) -> impl Future<Output = Result<Outcome<Self::Event>, Error>> + Send;

    /// Pure. `None` when the state has no transition on the event.
    fn next(state: Self::State, event: Self::Event) -> Option<Self::State>;

    /// The action of the current state, and the transition on its event. `Some` on
    /// `ModeChange`.
    async fn step(&mut self) -> Result<Option<Mode>, Error> {
        match self.act().await? {
            Outcome::Event(event) => {
                let state = self.state();
                let next = Self::next(state, event).ok_or_else(|| Error::Transition {
                    machine: Self::NAME,
                    state: format!("{state:?}"),
                    event: format!("{event:?}"),
                })?;
                self.set_state(next);
                Ok(None)
            }
            Outcome::ModeChange(mode) => Ok(Some(mode)),
        }
    }
}

/// The machine of the current mode.
pub enum Machine<N, C> {
    Ibd(IbdMachine<N, C>),
    Standard(StandardMachine<N, C>),
    Reorg(ReorgMachine<N, C>),
}

impl<N: Net, C: Chain> Machine<N, C> {
    /// The machine of the mode, in its first state.
    pub fn new(mode: Mode, cx: BlockSync<N, C>) -> Self {
        match mode {
            Mode::Ibd => Self::Ibd(IbdMachine::new(cx)),
            Mode::Standard => Self::Standard(StandardMachine::new(cx)),
            Mode::Reorg { lca, blocks } => Self::Reorg(ReorgMachine::new(cx, lca, blocks)),
        }
    }

    pub async fn step(&mut self) -> Result<Option<Mode>, Error> {
        match self {
            Self::Ibd(machine) => machine.step().await,
            Self::Standard(machine) => machine.step().await,
            Self::Reorg(machine) => machine.step().await,
        }
    }

    /// Ends the machine; its context goes to the next one.
    pub fn into_context(self) -> BlockSync<N, C> {
        match self {
            Self::Ibd(machine) => machine.into_context(),
            Self::Standard(machine) => machine.into_context(),
            Self::Reorg(machine) => machine.into_context(),
        }
    }
}
