//! The loop (`docs/modules/block-sync/state-machines.md`, "The loop" and "Modes").

use std::collections::HashSet;
use std::convert::Infallible;

use bitcoin::pow::Work;
use bitcoin::{BlockHash, BlockHeight, Network};
use interfaces::chain::Chain;
use interfaces::net::Net;

use crate::config::BlockSyncConfig;
use crate::error::Error;
use crate::machine::{Machine, Mode};
use crate::queue::QueueReceiver;

/// The context of the machines ("Context"): handed from machine to machine.
pub struct BlockSync<N, C> {
    #[expect(dead_code, reason = "read by the actions, not written yet")]
    pub(crate) net: N,
    pub(crate) chain: C,
    pub(crate) settings: Settings,
    #[expect(dead_code, reason = "read by the actions, not written yet")]
    pub(crate) invalid_blocks: HashSet<BlockHash>,
    #[expect(dead_code, reason = "read by Idle, not written yet")]
    pub(crate) announcements: QueueReceiver,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Settings {
    #[expect(dead_code, reason = "read by the actions, not written yet")]
    pub sync_peer_attempts: u32,
    #[expect(dead_code, reason = "read by the actions, not written yet")]
    pub blocks_per_request: usize,
    pub minimum_chain_work: Work,
}

impl<N: Net, C: Chain> BlockSync<N, C> {
    pub fn new(
        net: N,
        chain: C,
        announcements: QueueReceiver,
        config: &BlockSyncConfig,
        network: Network,
    ) -> Self {
        Self {
            net,
            chain,
            settings: Settings {
                sync_peer_attempts: config.sync_peer_attempts,
                blocks_per_request: config.blocks_per_request,
                minimum_chain_work: config.minimum_chain_work(network),
            },
            invalid_blocks: HashSet::new(),
            announcements,
        }
    }

    /// One step of the current machine per pass; returns only on a node failure. How it stops is
    /// not specified yet (`docs/architecture/overview.md`, "Lifecycle").
    pub async fn run(self) -> Result<Infallible, Error> {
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
            if let Some(mode) = machine.step().await? {
                machine = Machine::new(mode, machine.into_context());
            }
        }
    }
}
