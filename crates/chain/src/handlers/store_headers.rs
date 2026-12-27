//! `store_headers` and its checks (`docs/modules/chain/README.md`, "Headers" and "store_headers").

use std::iter;
use std::time::{SystemTime, UNIX_EPOCH};

use bitcoin::block::{Header, HeaderExt as _};
use bitcoin::pow::{CompactTargetExt as _, TargetExt as _, Work};
use bitcoin::{BlockHash, BlockHeight, BlockMtp, CompactTarget, Target};
use interfaces::chain::{ChainError, ChainFailure, HeaderEntry, ValidatedHeaders};

use crate::consensus::{Consensus, MAX_FUTURE_BLOCK_TIME, MAX_TIMEWARP, MEDIAN_TIME_SPAN};
use crate::handlers::StorageResultExt as _;
use crate::index::Index;
use crate::state::State;
use crate::tables::Headers;

/// The headers are checked in order, and the first failure is the answer; a rejection writes
/// nothing. Headers already stored are not checked or written again: rewriting them would reset
/// `has_block`. One batch, then the index.
pub fn store_headers(
    state: &State,
    headers: &[Header],
    min_chain_work: Option<Work>,
) -> Result<ValidatedHeaders, ChainError> {
    let branch = {
        // A read lock is enough for validation: headers are never removed, and those stored after
        // it is released are skipped below.
        let index = state.read_index()?;
        validate_headers(&state.consensus, &index, headers)
    }?;

    let result = validate_last_chain_work(&branch, headers.len(), min_chain_work)?;

    if branch.len() > 1 {
        // Held across the write, so no other call sees the store and the index disagree.
        let mut index = state.write_index()?;
        // Skip any header stored concurrently after the read lock was released, so `has_block` is
        // never overwritten with `false`.
        let new_entries: Vec<(BlockHash, HeaderEntry)> = branch
            .into_iter()
            .skip(1)
            .filter(|(hash, _)| index.header(hash).is_none())
            .collect();

        if !new_entries.is_empty() {
            let mut batch = state.store.batch();
            for (hash, entry) in &new_entries {
                batch.put::<Headers>(hash, entry).or_storage_err()?;
            }
            batch.write().or_storage_err()?;
            for (hash, entry) in new_entries {
                index.insert_header(hash, entry);
            }
        }
    }

    Ok(result)
}

fn validate_headers(
    consensus: &Consensus,
    index: &Index,
    headers: &[Header],
) -> Result<Vec<(BlockHash, HeaderEntry)>, ChainError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| ChainFailure::Clock(error.to_string()))?
        .as_secs();

    let first = headers
        .first()
        .ok_or_else(|| ChainError::invalid_header(0, "no-headers"))?;

    let parent = index
        .header(&first.prev_blockhash)
        .ok_or(ChainError::NotConnected)?
        .clone();

    let mut ctx =
        HeaderValidationContext::new(consensus, index, (first.prev_blockhash, parent), now);

    for (position, header) in headers.iter().enumerate() {
        ctx.add_header(header, position)?;
    }

    Ok(ctx.into_branch())
}

fn validate_last_chain_work(
    branch: &[(BlockHash, HeaderEntry)],
    headers_number: usize,
    min_chain_work: Option<Work>,
) -> Result<ValidatedHeaders, ChainError> {
    let headers_number =
        u32::try_from(headers_number).map_err(|_| ChainError::storage("invalid headers_number"))?;

    let last = branch
        .last()
        .ok_or_else(|| ChainError::storage("the branch is empty"))?;

    let last_height = last.1.height.to_u32();
    let last_chain_work = last.1.chain_work;

    if min_chain_work.is_some_and(|min_chain_work| last_chain_work <= min_chain_work) {
        return Err(ChainError::NotEnoughWork(last_chain_work));
    }

    if last_height < headers_number {
        return Err(ChainError::storage(
            "invalid branch: last height is less than number headers",
        ));
    }

    Ok(ValidatedHeaders {
        first_height: BlockHeight::from_u32(last_height - headers_number + 1),
        last_height: last.1.height,
        last_chain_work: last.1.chain_work,
    })
}

struct HeaderValidationContext<'a> {
    consensus: &'a Consensus,
    index: &'a Index,
    /// The last stored header, then this call's new headers, in chain order. The last entry is the
    /// parent of the next header.
    branch: Vec<(BlockHash, HeaderEntry)>,
    now: u64,
}

impl<'a> HeaderValidationContext<'a> {
    fn new(
        consensus: &'a Consensus,
        index: &'a Index,
        root: (BlockHash, HeaderEntry),
        now: u64,
    ) -> Self {
        Self {
            consensus,
            index,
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
        if self.parent_blockhash()? != &header.prev_blockhash {
            return Err(ChainError::invalid_header(
                index,
                "non-continuous headers sequence",
            ));
        }

        let hash = header.block_hash();

        // The header can already be stored, so the index is checked first.
        match self.index.header(&hash) {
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
        let (_, parent) = self
            .branch
            .last()
            .ok_or_else(|| ChainError::storage("the branch is empty"))?;
        Ok(parent)
    }

    fn parent_blockhash(&self) -> Result<&BlockHash, ChainError> {
        let (blockhash, _) = self
            .branch
            .last()
            .ok_or_else(|| ChainError::storage("the branch is empty"))?;
        Ok(blockhash)
    }

    /// Bitcoin Core's `CheckBlockHeader` and `ContextualCheckBlockHeader`, in its order.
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
            return Err(ChainError::invalid_header(index, "high-hash"));
        }

        if new_header.bits != self.required_bits(new_header)? {
            return Err(ChainError::invalid_header(index, "bad-diffbits"));
        }

        Ok(())
    }

    /// Bitcoin Core's `GetNextWorkRequired` and `CalculateNextWorkRequired`, BIP94 included.
    fn required_bits(&self, new_header: &Header) -> Result<CompactTarget, ChainError> {
        let parent = self.parent()?;
        let interval = self.consensus.params.difficulty_adjustment_interval();

        let is_difficulty_change = (parent.height.to_u32() + 1).is_multiple_of(interval);

        // Check if the difficulty was adjusted at this block
        if !is_difficulty_change {
            if !self.consensus.params.allow_min_difficulty_blocks {
                // Mainnet and Signet: the difficulty stays the same
                return Ok(parent.header.bits);
            }

            return self.min_difficulty_block_bits(new_header, parent, interval);
        }

        self.next_difficulty_required_bits(parent, interval)
    }

    /// For testnet networks with `allow_min_difficulty_blocks`
    fn min_difficulty_block_bits(
        &self,
        new_header: &Header,
        parent: &HeaderEntry,
        interval: u32,
    ) -> Result<CompactTarget, ChainError> {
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
            .ok_or_else(|| ChainError::storage("an ancestor of a header is missing"))?;

        Ok(entry.header.bits)
    }

    fn next_difficulty_required_bits(
        &self,
        parent: &HeaderEntry,
        interval: u32,
    ) -> Result<CompactTarget, ChainError> {
        let steps = usize::try_from(interval - 1)
            .map_err(|_| ChainError::storage("retarget interval overflow"))?;

        let first = self
            .ancestors()
            .nth(steps)
            .ok_or_else(|| ChainError::storage("an ancestor of a header is missing"))?;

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
        let time = u64::from(new_header.time.to_u32());

        // 1. The time must be later than the median time of the previous 11 blocks
        if time <= u64::from(self.median_time_past().to_u32()) {
            return Err(ChainError::invalid_header(index, "time-too-old"));
        }

        // 2. Only for BIP94 (testnet4) and the first block of a 2016-block period.
        // Its time can't be more than 10 minutes (MAX_TIMEWARP) before its parent's.
        let interval = self.consensus.params.difficulty_adjustment_interval();

        if self.consensus.params.enforce_bip94
            && (parent.height.to_u32() + 1).is_multiple_of(interval)
            && time + MAX_TIMEWARP < u64::from(parent.header.time.to_u32())
        {
            return Err(ChainError::invalid_header(index, "time-timewarp-attack"));
        }

        // 3. The time can't be more than 2 hours ahead of our own clock
        if time > self.now + MAX_FUTURE_BLOCK_TIME {
            return Err(ChainError::invalid_header(index, "time-too-new"));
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
            return Err(ChainError::invalid_header(
                index,
                format!("bad-version(0x{version:08x})"),
            ));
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
            .and_then(|(_, first)| self.index.header(&first.header.prev_blockhash));
        self.branch
            .iter()
            .rev()
            .map(|(_, entry)| entry)
            .chain(iter::successors(before, |entry| {
                self.index.header(&entry.header.prev_blockhash)
            }))
    }

    /// The median time of the last entry of `branch` and its 10 ancestors, or of all its ancestors
    /// near the genesis, as Bitcoin Core's `GetMedianTimePast`.
    fn median_time_past(&self) -> BlockMtp {
        // Near the genesis there are fewer: the walk ends there.
        let mut times: Vec<u32> = self
            .ancestors()
            .take(MEDIAN_TIME_SPAN)
            .map(|entry| entry.header.time.to_u32())
            .collect();

        times.sort_unstable();
        BlockMtp::from_u32(times[times.len() / 2])
    }
}
