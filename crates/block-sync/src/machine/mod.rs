//! How a machine runs (`docs/modules/block-sync/state-machines.md`, "Actions and transitions").

use std::future::Future;
use std::time::Duration;

use bitcoin::BlockHash;
use interfaces::block_sync::{SyncMode, SyncStatus};
use interfaces::chain::Chain;
use interfaces::net::Net;
use interfaces::queue::RoutedMessage;

use crate::context::{Context, ContextHolder};
use crate::error::Error;
use crate::machine::ibd::IbdMachine;
use crate::machine::reorg::ReorgMachine;
use crate::machine::standard::StandardMachine;

mod ibd;
mod reorg;
mod standard;

/// Where a candidate leaves the active chain.
pub struct Fork {
    pub lca: BlockHash,
    /// The candidate's blocks after the LCA, in height order.
    pub blocks: Vec<BlockHash>,
}

/// The mode to run ("Modes"), with what its machine starts from.
pub enum Mode {
    Ibd,
    Standard,
    Reorg(Fork),
}

/// What an action returns.
pub enum Outcome<E> {
    Event(E),
    /// No event until what it waits for; the loop then runs the action again.
    Wait(Until),
    /// Emitted by a terminal state, instead of an event.
    ModeChange(Mode),
}

/// What an action that returned `Wait` waits for.
pub enum Until {
    /// The loop puts it in the context.
    Input,
    Delay(Duration),
}

/// What the loop puts in the context for an action that waits.
pub enum Input {
    Announcement(RoutedMessage),
}

pub trait StateMachine {
    const NAME: &'static str;
    type State: Copy + Into<&'static str>;
    type Event: Copy + Into<&'static str>;

    fn state(&self) -> Self::State;
    fn set_state(&mut self, state: Self::State);

    /// The action of the current state. Changes the machine's data, never its state.
    fn act(&mut self) -> impl Future<Output = Result<Outcome<Self::Event>, Error>> + Send;

    /// Pure. `None` when the state has no transition on the event.
    fn next(state: Self::State, event: Self::Event) -> Option<Self::State>;

    /// The action of the current state, and the transition on its event.
    async fn step(&mut self) -> Result<Outcome<Transition>, Error> {
        match self.act().await? {
            Outcome::Event(event) => {
                let from = self.state();
                let to = Self::next(from, event).ok_or(Error::Transition {
                    machine: Self::NAME,
                    state: from.into(),
                    event: event.into(),
                })?;

                self.set_state(to);

                Ok(Outcome::Event(Transition {
                    machine: Self::NAME,
                    from: from.into(),
                    event: event.into(),
                    to: to.into(),
                }))
            }
            Outcome::Wait(until) => Ok(Outcome::Wait(until)),
            Outcome::ModeChange(mode) => Ok(Outcome::ModeChange(mode)),
        }
    }
}

/// A step the loop can log.
#[derive(Debug, Clone, Copy)]
#[expect(dead_code, reason = "read by the logs, not written yet")]
pub struct Transition {
    pub machine: &'static str,
    pub from: &'static str,
    pub event: &'static str,
    pub to: &'static str,
}

/// The machine of the current mode.
pub enum Machine<N, C> {
    Ibd(IbdMachine<N, C>),
    Standard(StandardMachine<N, C>),
    Reorg(ReorgMachine<N, C>),
}

impl<N: Net, C: Chain> Machine<N, C> {
    /// The machine of the mode, in its first state.
    pub async fn new(mode: Mode, ctx: Context<N, C>) -> Result<Self, Error> {
        Ok(match mode {
            Mode::Ibd => Self::Ibd(IbdMachine::new(ctx).await?),
            Mode::Standard => Self::Standard(StandardMachine::new(ctx)),
            Mode::Reorg(fork) => Self::Reorg(ReorgMachine::new(ctx, fork)),
        })
    }

    /// The action of the current state, and the transition on its event.
    pub async fn step(&mut self) -> Result<Outcome<Transition>, Error> {
        match self {
            Self::Ibd(machine) => machine.step().await,
            Self::Standard(machine) => machine.step().await,
            Self::Reorg(machine) => machine.step().await,
        }
    }

    /// For the action that waits for an input; it takes it when it runs again.
    pub fn set_input(&mut self, input: Input) {
        let cx = match self {
            Self::Ibd(machine) => machine.context_mut(),
            Self::Standard(machine) => machine.context_mut(),
            Self::Reorg(machine) => machine.context_mut(),
        };
        cx.input = Some(input);
    }

    /// Ends the machine; its context goes to the next one.
    pub fn into_context(self) -> Context<N, C> {
        match self {
            Self::Ibd(machine) => machine.into_context(),
            Self::Standard(machine) => machine.into_context(),
            Self::Reorg(machine) => machine.into_context(),
        }
    }

    pub fn status(&self) -> SyncStatus {
        match self {
            Self::Ibd(machine) => SyncStatus {
                mode: SyncMode::Ibd,
                state: machine.state().into(),
            },
            Self::Standard(machine) => SyncStatus {
                mode: SyncMode::Standard,
                state: machine.state().into(),
            },
            Self::Reorg(machine) => SyncStatus {
                mode: SyncMode::Reorg,
                state: machine.state().into(),
            },
        }
    }
}
