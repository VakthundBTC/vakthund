//! Questions about the active chain, answered with `chain` alone.

use bitcoin::{BlockHash, BlockHeight};
use interfaces::chain::{Chain, ChainError, HeaderEntry};
use interfaces::net::Net;

use crate::block_sync::BlockSync;
use crate::error::Error;

/// Where a candidate leaves the active chain.
pub struct Fork {
    pub lca: BlockHash,
    /// The candidate's blocks after the LCA, in height order.
    pub blocks: Vec<BlockHash>,
}

#[expect(dead_code, reason = "used by the machines, not written yet")]
impl<N: Net, C: Chain> BlockSync<N, C> {
    /// A full locator (`docs/flows/mode-standard.md`, "Block locator").
    pub(crate) async fn full_locator(&self) -> Result<Vec<BlockHash>, Error> {
        let tip = self.chain.tip().await?;
        let mut locator = Vec::new();
        for height in locator_heights(tip.height.to_u32()) {
            let entry = self
                .chain
                .header_at(BlockHeight::from_u32(height))
                .await?
                .ok_or(ChainError::UnknownHeader)?;
            locator.push(entry.header.block_hash());
        }
        Ok(locator)
    }

    /// `header_at` of its height returns it.
    pub(crate) async fn is_active(&self, entry: &HeaderEntry) -> Result<bool, Error> {
        let active = self.chain.header_at(entry.height).await?;
        Ok(active.is_some_and(|active| active.header == entry.header))
    }

    /// Walks back from the candidate with `chain.header` to the first header of the active
    /// chain: the LCA.
    pub(crate) async fn fork(&self, candidate: BlockHash) -> Result<Fork, Error> {
        let mut blocks = Vec::new();
        let mut entry = self.stored_header(candidate).await?;
        while !self.is_active(&entry).await? {
            blocks.push(entry.header.block_hash());
            entry = self.stored_header(entry.header.prev_blockhash).await?;
        }
        blocks.reverse();
        Ok(Fork {
            lca: entry.header.block_hash(),
            blocks,
        })
    }

    async fn stored_header(&self, hash: BlockHash) -> Result<HeaderEntry, Error> {
        Ok(self
            .chain
            .header(hash)
            .await?
            .ok_or(ChainError::UnknownHeader)?)
    }
}

/// As Core's `GetLocator`: the tip, the 10 heights before it, then steps that double, ending
/// with genesis. For 1000: 1000, 999, ..., 990, 988, 984, 976, 960, 928, 864, 736, 480, 0.
fn locator_heights(tip: u32) -> Vec<u32> {
    let mut heights = Vec::new();
    let mut height = tip;
    let mut step = 1u32;
    loop {
        heights.push(height);
        if height == 0 {
            return heights;
        }
        if heights.len() > 10 {
            step = step.saturating_mul(2);
        }
        height = height.saturating_sub(step);
    }
}
