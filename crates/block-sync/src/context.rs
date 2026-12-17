//! The context of the machines (`docs/modules/block-sync/state-machines.md`, "Context"): what an
//! action reads and calls. It passes from machine to machine on a mode change.

use std::collections::{HashMap, HashSet};

use bitcoin::block::Header;
use bitcoin::{Block, BlockHash, Network, Work};
use interfaces::chain::Chain;
use interfaces::net::{Net, NetError, PeerId};

use crate::config::BlockSyncConfig;
use crate::machine::Input;

/// What every machine shares: the `net` and `chain` calls, the config, the invalid blocks and the
/// input. Owned by the current machine.
pub struct Context<N, C> {
    pub(crate) net: N,
    pub(crate) chain: C,
    /// Blocks found invalid by consensus ("Invalid blocks"). In memory only: lost on a restart.
    pub(crate) invalid_blocks: HashSet<BlockHash>,
    /// Put by the loop for an action that waits; the action takes it when it runs again.
    pub(crate) input: Option<Input>,
    pub(crate) config: BlockSyncConfig,
    pub(crate) network: Network,
}

/// A machine that owns the context. The loop reaches the context through it to give an input,
/// and takes it back on a mode change.
pub trait ContextHolder<N, C> {
    fn context_mut(&mut self) -> &mut Context<N, C>;

    /// Ends the machine; its context goes to the next one.
    fn into_context(self) -> Context<N, C>;
}

impl<N: Net, C: Chain> Context<N, C> {
    pub fn new(net: N, chain: C, config: &BlockSyncConfig, network: Network) -> Self {
        Self {
            net,
            chain,
            invalid_blocks: HashSet::new(),
            input: None,
            config: config.clone(),
            network,
        }
    }

    pub(crate) fn minimum_chain_work(&self) -> Work {
        self.config.minimum_chain_work(self.network)
    }

    /// `net.get_headers`, tried again after a timeout until `sync_peer_attempts` tries
    /// ("Failed requests"). `None`: the last try failed, or the peer disconnected or is not
    /// connected; the peer has failed.
    pub(crate) async fn get_headers(
        &self,
        peer: PeerId,
        locator: Vec<BlockHash>,
        stop: BlockHash,
    ) -> Option<Vec<Header>> {
        for _ in 0..self.config.sync_peer_attempts {
            match self.net.get_headers(peer, locator.clone(), stop).await {
                Ok(headers) => return Some(headers),
                Err(NetError::Timeout) => {}
                Err(_) => return None,
            }
        }
        None
    }

    /// `net.get_blocks`, tried again until `sync_peer_attempts` tries, each asking only for the
    /// blocks still missing: timed out or answered `notfound` ("Failed requests"). The blocks in
    /// the order asked for. `None`: a block is still missing after the last try, or the peer
    /// disconnected or is not connected; the peer has failed.
    pub(crate) async fn get_blocks(
        &self,
        peer: PeerId,
        hashes: Vec<BlockHash>,
    ) -> Option<Vec<Block>> {
        let mut received = HashMap::new();
        for _ in 0..self.config.sync_peer_attempts {
            let missing: Vec<BlockHash> = hashes
                .iter()
                .filter(|hash| !received.contains_key(*hash))
                .copied()
                .collect();
            if missing.is_empty() {
                break;
            }
            match self.net.get_blocks(peer, missing).await {
                Ok(answer) => {
                    for (hash, block) in answer {
                        if let Some(block) = block {
                            received.insert(hash, block);
                        }
                    }
                }
                Err(NetError::Timeout) => {}
                Err(_) => return None,
            }
        }
        hashes.iter().map(|hash| received.remove(hash)).collect()
    }
}
