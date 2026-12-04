//! How a machine runs (`docs/modules/block-sync/state-machines.md`, "Actions and transitions").

use std::fmt::Debug;
use std::future::Future;

use interfaces::chain::Chain;
use interfaces::net::Net;
use interfaces::queue::RoutedMessage;

use crate::active_chain::Fork;
use crate::block_sync::BlockSync;
use crate::error::Error;
use crate::ibd::IbdMachine;
use crate::reorg::ReorgMachine;
use crate::standard::StandardMachine;

pub enum Mode {
    Ibd,
    Standard,
    Reorg(Fork),
}

pub enum Outcome<E> {
    Event(E),
    /// No event until an input arrives.
    Wait,
    /// Emitted by a terminal state, instead of an event.
    ModeChange(Mode),
}

/// What the loop puts in the context for an action that waits.
pub enum Input {
    Announcement(RoutedMessage),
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

    /// The action of the current state, and the transition on its event: `Event(())` once it is
    /// taken.
    async fn step(&mut self) -> Result<Outcome<()>, Error> {
        match self.act().await? {
            Outcome::Event(event) => {
                let state = self.state();
                let next = Self::next(state, event).ok_or_else(|| Error::Transition {
                    machine: Self::NAME,
                    state: format!("{state:?}"),
                    event: format!("{event:?}"),
                })?;
                self.set_state(next);
                Ok(Outcome::Event(()))
            }
            Outcome::Wait => Ok(Outcome::Wait),
            Outcome::ModeChange(mode) => Ok(Outcome::ModeChange(mode)),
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
            Mode::Reorg(fork) => Self::Reorg(ReorgMachine::new(cx, fork)),
        }
    }

    pub async fn step(&mut self) -> Result<Outcome<()>, Error> {
        match self {
            Self::Ibd(machine) => machine.step().await,
            Self::Standard(machine) => machine.step().await,
            Self::Reorg(machine) => machine.step().await,
        }
    }

    pub fn context_mut(&mut self) -> &mut BlockSync<N, C> {
        match self {
            Self::Ibd(machine) => machine.context_mut(),
            Self::Standard(machine) => machine.context_mut(),
            Self::Reorg(machine) => machine.context_mut(),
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
