//! The loop (`docs/modules/block-sync/state-machines.md`, "The loop" and "Modes").

use std::ops::ControlFlow;

use bitcoin::{BlockHeight, Network};
use interfaces::chain::Chain;
use interfaces::net::Net;
use tokio::sync::mpsc;

use crate::config::BlockSyncConfig;
use crate::context::Context;
use crate::error::Error;
use crate::handle::{BlockSyncHandle, Command};
use crate::machine::{Machine, Mode, Outcome};
use crate::queue::QueueReceiver;

/// `block-sync`: runs the machines ("The loop"). Holds the context until the first machine takes
/// it; from then on the current machine owns it and hands it to the next on a mode change.
pub struct BlockSync<N, C> {
    ctx: Context<N, C>,
    commands: mpsc::UnboundedReceiver<Command>,
    handle: BlockSyncHandle,
}

impl<N: Net, C: Chain> BlockSync<N, C> {
    pub fn new(
        net: N,
        chain: C,
        config: &BlockSyncConfig,
        network: Network,
        announcements: QueueReceiver,
    ) -> Self {
        let (sender, commands) = mpsc::unbounded_channel();

        Self {
            ctx: Context::new(net, chain, config, network, announcements),
            commands,
            handle: BlockSyncHandle { commands: sender },
        }
    }

    /// Queries and stops the loop. Take it before [`BlockSync::run`], which consumes `self`.
    pub fn handle(&self) -> BlockSyncHandle {
        self.handle.clone()
    }

    /// The machine of the mode `block-sync` starts in ("Modes"): IBD when the tip is the genesis
    /// block or below `minimum_chain_work`, standard mode otherwise.
    async fn init_machine(ctx: Context<N, C>) -> Result<Machine<N, C>, Error> {
        let tip = ctx.chain.tip().await?;

        let mut mode = Mode::Standard;

        if tip.height == BlockHeight::ZERO || tip.chain_work < ctx.minimum_chain_work() {
            mode = Mode::Ibd;
        }

        Machine::new(mode, ctx).await
    }

    /// Runs the state-machine loop until [`interfaces::block_sync::BlockSync::stop`] is called or
    /// a node failure occurs (`docs/architecture/overview.md`, "Lifecycle").
    pub async fn run(self) -> Result<(), Error> {
        let Self {
            ctx, mut commands, ..
        } = self;
        let mut machine = Self::init_machine(ctx).await?;

        loop {
            while let Ok(command) = commands.try_recv() {
                if handle_command(&machine, command).is_break() {
                    return Ok(());
                }
            }

            match machine.step().await? {
                Outcome::Event(_) => {}
                Outcome::Wait(delay) => tokio::time::sleep(delay).await,
                Outcome::ModeChange(mode) => {
                    machine = Machine::new(mode, machine.into_context()).await?;
                }
            }
        }
    }
}

fn handle_command<N: Net, C: Chain>(machine: &Machine<N, C>, command: Command) -> ControlFlow<()> {
    match command {
        Command::Status(reply) => {
            let _ = reply.send(machine.status());
            ControlFlow::Continue(())
        }
        Command::Stop => ControlFlow::Break(()),
    }
}
