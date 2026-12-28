//! Every header entry and the active chain in memory (`docs/modules/chain/README.md`, "State").
//! Writes update the store first and then the index, so the index never gets ahead of the store.

use std::collections::HashMap;

use bitcoin::{BlockHash, BlockHeight, BlockMtp, BlockTime};
use interfaces::chain::{ChainError, HeaderEntry, Tip};
use store::{Store, StoreError};

use crate::consensus::MEDIAN_TIME_SPAN;
use crate::tables::{Active, ActiveEntry, Headers};

pub struct Index {
    headers: HashMap<BlockHash, HeaderEntry>,
    /// Heights 0 to the tip with no gaps, so the position is the height.
    active: Vec<ActiveEntry>,
}

impl Index {
    pub fn load(store: &Store) -> Result<Self, StoreError> {
        let headers = store.load_all::<Headers>()?.into_iter().collect();
        let active = store
            .load_all::<Active>()?
            .into_iter()
            .map(|(_, entry)| entry)
            .collect();
        Ok(Self { headers, active })
    }

    /// Only after the entry is written to the store.
    pub fn insert_header(&mut self, hash: BlockHash, entry: HeaderEntry) {
        self.headers.insert(hash, entry);
    }

    /// Only after the entry is written to the store.
    pub fn push_active(&mut self, entry: ActiveEntry) {
        self.active.push(entry);
    }

    /// Only after the tip's `active` record is removed from the store.
    pub fn pop_active(&mut self) {
        self.active.pop();
    }

    pub fn header(&self, hash: &BlockHash) -> Option<&HeaderEntry> {
        self.headers.get(hash)
    }

    /// Whether the header `hash` at `height` is on the active chain: the active entry at that
    /// height has this hash.
    pub fn is_active(&self, hash: BlockHash, height: BlockHeight) -> bool {
        usize::try_from(height.to_u32())
            .ok()
            .and_then(|position| self.active.get(position))
            .is_some_and(|entry| entry.hash == hash)
    }

    /// The active-chain entry at this height.
    pub fn active_entry(&self, height: BlockHeight) -> Option<ActiveEntry> {
        let position = usize::try_from(height.to_u32()).ok()?;
        self.active.get(position).copied()
    }

    /// Median time past of a candidate block with `time` extending the active tip (its timestamp
    /// plus up to `MEDIAN_TIME_SPAN - 1` preceding active timestamps).
    pub fn next_median_time_past(&self, time: BlockTime) -> BlockMtp {
        let take = self.active.len().min(MEDIAN_TIME_SPAN - 1);
        let mut times = Vec::with_capacity(take + 1);
        times.push(time.to_u32());
        for entry in &self.active[self.active.len() - take..] {
            times.push(entry.time.to_u32());
        }
        times.sort_unstable();
        BlockMtp::from_u32(times[times.len() / 2])
    }

    /// The header at this height on the active chain.
    pub fn header_at(&self, height: BlockHeight) -> Option<&HeaderEntry> {
        let position = usize::try_from(height.to_u32()).ok()?;
        self.header(&self.active.get(position)?.hash)
    }

    /// `None` only if the store is inconsistent: the genesis and its header are always there.
    pub fn tip(&self) -> Result<Tip, ChainError> {
        let active = self
            .active
            .last()
            .ok_or_else(|| ChainError::storage("the index has no tip"))?;

        let entry = self
            .header(&active.hash)
            .ok_or_else(|| ChainError::storage("the index has no header for tip"))?;

        Ok(Tip {
            hash: active.hash,
            height: entry.height,
            chain_work: entry.chain_work,
        })
    }
}
