//! The loop (`docs/modules/block-sync/state-machines.md`, "The loop" and "Modes").

use std::collections::HashSet;
use std::convert::Infallible;

use bitcoin::pow::Work;
use bitcoin::{BlockHash, BlockHeight, Network};
use interfaces::chain::Chain;
use interfaces::net::Net;

use crate::config::BlockSyncConfig;
use crate::error::Error;
use crate::machine::{Input, Machine, Mode, Outcome};
use crate::queue::QueueReceiver;

/// The context of the machines ("Context"): handed from machine to machine.
pub struct BlockSync<N, C> {
    pub(crate) net: N,
    pub(crate) chain: C,
    pub(crate) settings: Settings,
    pub(crate) invalid_blocks: HashSet<BlockHash>,
    /// Put by the loop for an action that waits; the action takes it when it runs again.
    pub(crate) input: Option<Input>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Settings {
    pub sync_peer_attempts: u32,
    pub blocks_per_request: usize,
    pub minimum_chain_work: Work,
}

impl<N: Net, C: Chain> BlockSync<N, C> {
    pub fn new(net: N, chain: C, config: &BlockSyncConfig, network: Network) -> Self {
        Self {
            net,
            chain,
            settings: Settings {
                sync_peer_attempts: config.sync_peer_attempts,
                blocks_per_request: config.blocks_per_request,
                minimum_chain_work: config.minimum_chain_work(network),
            },
            invalid_blocks: HashSet::new(),
            input: None,
        }
    }

    /// One step of the current machine per pass, and the next announcement while it waits;
    /// returns only on a node failure. How it stops is not specified yet
    /// (`docs/architecture/overview.md`, "Lifecycle").
    pub async fn run(self, mut announcements: QueueReceiver) -> Result<Infallible, Error> {
        let tip = self.chain.tip().await?;
        let mode = if tip.height == BlockHeight::ZERO
            || tip.chain_work < self.settings.minimum_chain_work
        {
            Mode::Ibd
        } else {
            Mode::Standard
        };
        let mut machine = Machine::new(mode, self);
        loop {
            match machine.step().await? {
                Outcome::Event(()) => {}
                Outcome::Wait => {
                    let message = announcements.recv().await.ok_or(Error::QueueClosed)?;
                    machine.context_mut().input = Some(Input::Announcement(message));
                }
                Outcome::ModeChange(mode) => machine = Machine::new(mode, machine.into_context()),
            }
        }
    }
}
