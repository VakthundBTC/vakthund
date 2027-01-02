//! The loop (`docs/modules/block-sync/state-machines.md`, "The loop" and "Modes").

use bitcoin::{BlockHeight, Network};
use interfaces::block_sync::SyncStatus;
use interfaces::chain::Chain;
use interfaces::net::Net;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::config::BlockSyncConfig;
use crate::context::Context;
use crate::error::Error;
use crate::handle::BlockSyncHandle;
use crate::machine::{Machine, Mode, Outcome};
use crate::queue::QueueReceiver;

/// `block-sync`: runs the machines ("The loop"). Holds the context until the first machine takes
/// it; from then on the current machine owns it and hands it to the next on a mode change.
pub struct BlockSync<N, C> {
    ctx: Context<N, C>,
    /// Published after every step; `None` until [`BlockSync::run`] has created the first machine.
    status: watch::Sender<Option<SyncStatus>>,
}

impl<N: Net, C: Chain> BlockSync<N, C> {
    pub fn new(
        net: N,
        chain: C,
        config: &BlockSyncConfig,
        network: Network,
        announcements: QueueReceiver,
    ) -> Self {
        Self {
            ctx: Context::new(net, chain, config, network, announcements),
            status: watch::Sender::new(None),
        }
    }

    /// Take it before [`BlockSync::run`], which consumes `self`.
    pub fn handle(&self) -> BlockSyncHandle {
        BlockSyncHandle {
            status: self.status.subscribe(),
        }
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

    /// Runs the state-machine loop until `stop` is cancelled or a node failure occurs
    /// (`docs/architecture/overview.md`, "Lifecycle"). `stop` is checked only between steps, so a
    /// step always finishes: a `connect_block` or `disconnect_tip` must not be abandoned.
    pub async fn run(self, stop: CancellationToken) -> Result<(), Error> {
        let Self { ctx, status } = self;
        let mut machine = Self::init_machine(ctx).await?;
        status.send_replace(Some(machine.status()));

        while !stop.is_cancelled() {
            match machine.step().await? {
                Outcome::Event(_) => {}
                Outcome::Wait(delay) => tokio::time::sleep(delay).await,
                Outcome::ModeChange(mode) => {
                    machine = Machine::new(mode, machine.into_context()).await?;
                }
            }
            status.send_replace(Some(machine.status()));
        }

        Ok(())
    }
}
