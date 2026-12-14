//! How a machine runs (`docs/modules/block-sync/state-machines.md`, "Actions and transitions").

use std::future::Future;
use std::time::Duration;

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
    /// No event until what it waits for; the loop then runs the action again.
    Wait(Until),
    /// Emitted by a terminal state, instead of an event.
    ModeChange(Mode),
}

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
    pub async fn new(mode: Mode, cx: BlockSync<N, C>) -> Result<Self, Error> {
        Ok(match mode {
            Mode::Ibd => Self::Ibd(IbdMachine::new(cx).await?),
            Mode::Standard => Self::Standard(StandardMachine::new(cx)),
            Mode::Reorg(fork) => Self::Reorg(ReorgMachine::new(cx, fork)),
        })
    }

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
    pub fn into_context(self) -> BlockSync<N, C> {
        match self {
            Self::Ibd(machine) => machine.into_context(),
            Self::Standard(machine) => machine.into_context(),
            Self::Reorg(machine) => machine.into_context(),
        }
    }
}
