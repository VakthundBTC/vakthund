//! Requests to a peer, tried again as "Failed requests" says
//! (`docs/modules/block-sync/state-machines.md`). `None` means the peer has failed.

use std::collections::HashMap;

use bitcoin::block::Header;
use bitcoin::{Block, BlockHash};
use interfaces::chain::Chain;
use interfaces::net::{Net, NetError, PeerId};

use crate::block_sync::BlockSync;

#[expect(dead_code, reason = "used by the machines, not written yet")]
impl<N: Net, C: Chain> BlockSync<N, C> {
    pub(crate) async fn get_headers(
        &self,
        peer: PeerId,
        locator: Vec<BlockHash>,
        stop: BlockHash,
    ) -> Option<Vec<Header>> {
        for _ in 0..self.settings.sync_peer_attempts {
            match self.net.get_headers(peer, locator.clone(), stop).await {
                Ok(headers) => return Some(headers),
                Err(NetError::Timeout) => {}
                Err(_) => return None,
            }
        }
        None
    }

    /// The blocks in the order asked for. Each try asks only for the blocks still missing.
    pub(crate) async fn get_blocks(
        &self,
        peer: PeerId,
        hashes: Vec<BlockHash>,
    ) -> Option<Vec<Block>> {
        let mut received = HashMap::new();
        for _ in 0..self.settings.sync_peer_attempts {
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
