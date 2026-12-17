//! `store_headers` and its checks (`docs/modules/chain/README.md`, "Headers" and "store_headers").

use std::iter;
use std::time::{SystemTime, UNIX_EPOCH};

use bitcoin::block::{Header, HeaderExt as _};
use bitcoin::pow::{CompactTargetExt as _, TargetExt as _, Work};
use bitcoin::{BlockHash, BlockHeight, BlockMtp, CompactTarget, Target};
use interfaces::chain::{ChainError, HeaderEntry, RejectReason, ValidatedHeaders};

use crate::consensus::{Consensus, MAX_FUTURE_BLOCK_TIME, MAX_TIMEWARP, MEDIAN_TIME_SPAN};
use crate::index::Index;
use crate::requests::StoreHeadersRequest;
use crate::state::State;
use crate::tables::Headers;

/// The headers are checked in order, and the first failure is the answer; a rejection writes
/// nothing. Headers already stored are not checked or written again: rewriting them would reset
/// `has_block`. One batch, then the index.
pub fn store_headers(
    state: &State,
    StoreHeadersRequest {
        headers,
        min_chain_work,
    }: StoreHeadersRequest,
) -> Result<ValidatedHeaders, ChainError> {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| ChainError::Clock(error.to_string()))?;
    let now = i64::try_from(since_epoch.as_secs())
        .map_err(|error| ChainError::Clock(error.to_string()))?;
    let first = headers.first().ok_or_else(|| ChainError::InvalidHeader {
        index: 0,
        reason: RejectReason("no-headers".into()),
    })?;
    // Only the single ordinary worker writes headers, so a read lock is enough for validation.
    let (first_height, branch) = {
        let index = state.index.read().map_err(|_| ChainError::Stopped)?;
        let parent = index
            .header(&first.prev_blockhash)
            .ok_or(ChainError::NotConnected)?
            .clone();
        let first_height = BlockHeight::from_u32(parent.height.to_u32() + 1);
        let mut ctx = HeaderValidationContext::new(
            &state.consensus,
            &index,
            (first.prev_blockhash, parent),
            now,
        );
        for (position, header) in headers.iter().enumerate() {
            ctx.add_header(header, position)?;
        }
        (first_height, ctx.into_branch())
    };
    let (last_height, last_chain_work) = branch
        .last()
        .map(|(_, last)| (last.height, last.chain_work))
        .ok_or_else(|| ChainError::Storage("the branch is empty".into()))?;
    if let Some(min_chain_work) = min_chain_work
        && last_chain_work <= min_chain_work
    {
        return Err(ChainError::NotEnoughWork(last_chain_work));
    }
    if branch.len() > 1 {
        let mut batch = state.store.batch();
        for (hash, entry) in branch.iter().skip(1) {
            batch
                .put::<Headers>(hash, entry)
                .map_err(|error| ChainError::Storage(error.to_string()))?;
        }
        // Held across the write, so no other call sees the store and the index disagree.
        let mut index = state.index.write().map_err(|_| ChainError::Stopped)?;
        batch
            .write()
            .map_err(|error| ChainError::Storage(error.to_string()))?;
        for (hash, entry) in branch.into_iter().skip(1) {
            index.insert_header(hash, entry);
        }
    }
    Ok(ValidatedHeaders {
        first_height,
        last_height,
        last_chain_work,
    })
}

struct HeaderValidationContext<'a> {
    consensus: &'a Consensus,
    stored: &'a Index,
    /// The last stored header, then this call's new headers, in chain order. The last entry is the
    /// parent of the next header.
    branch: Vec<(BlockHash, HeaderEntry)>,
    now: i64,
}

impl<'a> HeaderValidationContext<'a> {
    fn new(
        consensus: &'a Consensus,
        stored: &'a Index,
        root: (BlockHash, HeaderEntry),
        now: i64,
    ) -> Self {
        Self {
            consensus,
            stored,
            branch: vec![root],
            now,
        }
    }

    fn into_branch(self) -> Vec<(BlockHash, HeaderEntry)> {
        self.branch
    }

    /// Checks continuity, advances the branch root for headers already stored, and validates and
    /// appends new headers.
    fn add_header(&mut self, header: &Header, index: usize) -> Result<(), ChainError> {
        if self
            .branch
            .last()
            .is_none_or(|(parent_hash, _)| *parent_hash != header.prev_blockhash)
        {
            return Err(ChainError::InvalidHeader {
                index,
                reason: RejectReason("non-continuous headers sequence".into()),
            });
        }
        let hash = header.block_hash();
        // The header can already be stored, so the index is checked first.
        match self.stored.header(&hash) {
            // A stored header's parent is stored too, so the stored headers come before the new
            // ones, and the branch holds only the previous stored header.
            Some(entry) => self.branch = vec![(hash, entry.clone())],
            None => {
                let entry = self.check_header(header, hash, index)?;
                self.branch.push((hash, entry));
            }
        }
        Ok(())
    }

    fn parent(&self) -> Result<&HeaderEntry, ChainError> {
        self.branch
            .last()
            .map(|(_, entry)| entry)
            .ok_or_else(|| ChainError::Storage("the branch is empty".into()))
    }

    /// The checks of Bitcoin Core's `CheckBlockHeader` and `ContextualCheckBlockHeader`, in its
    /// order. Returns the header's entry. `branch` ends with the header's parent, `index` is the
    /// header's position in the call's input, `now` the current time in seconds since the epoch.
    fn check_header(
        &self,
        new_header: &Header,
        hash: BlockHash,
        index: usize,
    ) -> Result<HeaderEntry, ChainError> {
        let parent = self.parent()?;
        let height = BlockHeight::from_u32(parent.height.to_u32() + 1);
        self.check_pow(new_header, hash, index)?;
        self.check_time(new_header, index)?;
        self.check_version(new_header, height, index)?;
        Ok(HeaderEntry {
            header: *new_header,
            height,
            // Valid `bits` after the checks above, so the work is never the fallback.
            chain_work: parent.chain_work + new_header.work().unwrap_or(Work::ZERO),
            has_block: false,
        })
    }

    /// Bitcoin Core's `CheckProofOfWork`, then the `bits` check of `ContextualCheckBlockHeader`.
    fn check_pow(
        &self,
        new_header: &Header,
        hash: BlockHash,
        index: usize,
    ) -> Result<(), ChainError> {
        let target = Target::from_compact(new_header.bits).unwrap_or(Target::ZERO);
        let meets_target = target != Target::ZERO
            && target <= self.consensus.params.max_attainable_target
            && target.is_met_by(hash);
        if !meets_target {
            return Err(ChainError::InvalidHeader {
                index,
                reason: RejectReason("high-hash".into()),
            });
        }
        if new_header.bits != self.required_bits(new_header)? {
            return Err(ChainError::InvalidHeader {
                index,
                reason: RejectReason("bad-diffbits".into()),
            });
        }
        Ok(())
    }

    /// Bitcoin Core's `GetNextWorkRequired` and `CalculateNextWorkRequired`, BIP94 included.
    fn required_bits(&self, new_header: &Header) -> Result<CompactTarget, ChainError> {
        let parent = self.parent()?;
        let interval = self.consensus.params.difficulty_adjustment_interval();
        if !(parent.height.to_u32() + 1).is_multiple_of(interval) {
            if !self.consensus.params.allow_min_difficulty_blocks {
                return Ok(parent.header.bits);
            }
            let pow_limit = self
                .consensus
                .params
                .max_attainable_target
                .to_compact_lossy();
            // Testnet's min-difficulty rule: a header more than 20 minutes after its parent may
            // use the proof-of-work limit. The sum saturates instead of overflowing, as Bitcoin
            // Core's 64-bit sum is then above every header time.
            if new_header.time.to_u32()
                > parent
                    .header
                    .time
                    .to_u32()
                    .saturating_add(self.consensus.params.pow_target_spacing * 2)
            {
                return Ok(pow_limit);
            }
            // The bits of the last header not mined under the min-difficulty rule.
            let entry = self
                .ancestors()
                .find(|entry| {
                    entry.height == BlockHeight::ZERO
                        || entry.height.to_u32().is_multiple_of(interval)
                        || entry.header.bits != pow_limit
                })
                .ok_or_else(|| ChainError::Storage("an ancestor of a header is missing".into()))?;
            return Ok(entry.header.bits);
        }
        // A retarget height is a positive multiple of the interval, so this cannot underflow.
        let first_height = BlockHeight::from_u32(parent.height.to_u32() - (interval - 1));
        let first = self
            .ancestor(first_height)
            .ok_or_else(|| ChainError::Storage("an ancestor of a header is missing".into()))?;
        let timespan =
            i64::from(parent.header.time.to_u32()) - i64::from(first.header.time.to_u32());
        // BIP94 starts from the first header of the period: it cannot use the min-difficulty rule.
        let bits = if self.consensus.params.enforce_bip94 {
            first.header.bits
        } else {
            parent.header.bits
        };
        Ok(CompactTarget::from_next_work_required(
            bits,
            timespan,
            &self.consensus.params,
        ))
    }

    fn check_time(&self, new_header: &Header, index: usize) -> Result<(), ChainError> {
        let parent = self.parent()?;
        // Signed, so differences of times can be negative.
        let time = i64::from(new_header.time.to_u32());
        let median_time_past = self
            .median_time_past()
            .ok_or_else(|| ChainError::Storage("an ancestor of a header is missing".into()))?;
        if time <= i64::from(median_time_past.to_u32()) {
            return Err(ChainError::InvalidHeader {
                index,
                reason: RejectReason("time-too-old".into()),
            });
        }
        let interval = self.consensus.params.difficulty_adjustment_interval();
        if self.consensus.params.enforce_bip94
            && (parent.height.to_u32() + 1).is_multiple_of(interval)
            && time < i64::from(parent.header.time.to_u32()) - MAX_TIMEWARP
        {
            return Err(ChainError::InvalidHeader {
                index,
                reason: RejectReason("time-timewarp-attack".into()),
            });
        }
        if time > self.now + MAX_FUTURE_BLOCK_TIME {
            return Err(ChainError::InvalidHeader {
                index,
                reason: RejectReason("time-too-new".into()),
            });
        }
        Ok(())
    }

    /// The minimum versions after BIP34, BIP66 and BIP65.
    fn check_version(
        &self,
        new_header: &Header,
        height: BlockHeight,
        index: usize,
    ) -> Result<(), ChainError> {
        let version = new_header.version.to_consensus();
        let outdated = (version < 2 && height >= self.consensus.params.bip34_height)
            || (version < 3 && height >= self.consensus.params.bip66_height)
            || (version < 4 && height >= self.consensus.params.bip65_height);
        if outdated {
            return Err(ChainError::InvalidHeader {
                index,
                reason: RejectReason(format!("bad-version(0x{version:08x})")),
            });
        }
        Ok(())
    }

    /// The last entry of `branch` and its ancestors, newest first: the branch backwards, then the
    /// stored headers before it, back to the genesis. Lazy: each stored entry is one index lookup
    /// by parent hash, made only when the caller asks for it, so callers take only what they need.
    fn ancestors(&self) -> impl Iterator<Item = &HeaderEntry> {
        let before = self
            .branch
            .first()
            .and_then(|(_, first)| self.stored.header(&first.header.prev_blockhash));
        self.branch
            .iter()
            .rev()
            .map(|(_, entry)| entry)
            .chain(iter::successors(before, |entry| {
                self.stored.header(&entry.header.prev_blockhash)
            }))
    }

    /// The ancestor of the last entry of `branch` at `height`, or that entry itself. Below the
    /// branch, walks back by parent hash until it reaches the active chain, then reads that by
    /// height.
    fn ancestor(&self, height: BlockHeight) -> Option<&HeaderEntry> {
        let (first_hash, first) = self.branch.first()?;
        if height >= first.height {
            let position = usize::try_from(height.to_u32() - first.height.to_u32()).ok()?;
            return self.branch.get(position).map(|(_, entry)| entry);
        }
        let mut hash = *first_hash;
        let mut entry = first;
        while entry.height > height {
            if self.stored.is_active(hash, entry.height) {
                return self.stored.header_at(height);
            }
            hash = entry.header.prev_blockhash;
            entry = self.stored.header(&hash)?;
        }
        (entry.height == height).then_some(entry)
    }

    /// The median time of the last entry of `branch` and its 10 ancestors, or of all its ancestors
    /// near the genesis, as Bitcoin Core's `GetMedianTimePast`. `None` if an ancestor is missing.
    fn median_time_past(&self) -> Option<BlockMtp> {
        let (_, last) = self.branch.last()?;
        let expected = MEDIAN_TIME_SPAN.min(usize::try_from(last.height.to_u32()).ok()? + 1);
        let mut times: Vec<u32> = self
            .ancestors()
            .take(MEDIAN_TIME_SPAN)
            .map(|entry| entry.header.time.to_u32())
            .collect();
        if times.len() != expected {
            return None;
        }
        times.sort_unstable();
        Some(BlockMtp::from_u32(times[times.len() / 2]))
    }
}
