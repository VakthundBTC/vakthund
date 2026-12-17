//! The loop (`docs/modules/block-sync/state-machines.md`, "The loop" and "Modes").

use std::convert::Infallible;

use bitcoin::{BlockHeight, Network};
use interfaces::chain::Chain;
use interfaces::net::Net;

use crate::config::BlockSyncConfig;
use crate::context::{Context, Settings};
use crate::error::Error;
use crate::machine::{Input, Machine, Mode, Outcome, Until};
use crate::queue::QueueReceiver;

/// `block-sync`: runs the machines ("The loop"). Holds the context until the first machine takes
/// it; from then on the current machine owns it and hands it to the next on a mode change.
pub struct BlockSync<N, C> {
    pub(crate) ctx: Context<N, C>,
}

impl<N: Net, C: Chain> BlockSync<N, C> {
    /// The context with the settings of `config` for `network`, and no invalid blocks yet.
    pub fn new(net: N, chain: C, config: &BlockSyncConfig, network: Network) -> Self {
        let settings = Settings {
            sync_peer_attempts: config.sync_peer_attempts,
            blocks_per_request: config.blocks_per_request,
            minimum_chain_work: config.minimum_chain_work(network),
        };

        Self {
            ctx: Context::new(net, chain, settings),
        }
    }

    /// The machine of the mode `block-sync` starts in ("Modes"): IBD when the tip is the genesis
    /// block or below `minimum_chain_work`, standard mode otherwise.
    async fn init_machine(self) -> Result<Machine<N, C>, Error> {
        let tip = self.ctx.chain.tip().await?;

        let mut mode = Mode::Standard;

        if tip.height == BlockHeight::ZERO || tip.chain_work < self.ctx.settings.minimum_chain_work
        {
            mode = Mode::Ibd;
        }

        Machine::new(mode, self.ctx).await
    }

    /// One step of the current machine per pass, and the next announcement while it waits;
    /// returns only on a node failure. How it stops is not specified yet
    /// (`docs/architecture/overview.md`, "Lifecycle").
    pub async fn run(self, mut announcements: QueueReceiver) -> Result<Infallible, Error> {
        let mut machine = self.init_machine().await?;
        loop {
            match machine.step().await? {
                Outcome::Event(_transition) => {}
                Outcome::Wait(Until::Input) => {
                    let message = announcements.recv().await.ok_or(Error::QueueClosed)?;
                    machine.set_input(Input::Announcement(message));
                }
                Outcome::Wait(Until::Delay(delay)) => tokio::time::sleep(delay).await,
                Outcome::ModeChange(mode) => {
                    machine = Machine::new(mode, machine.into_context()).await?
                }
            }
        }
    }
}
