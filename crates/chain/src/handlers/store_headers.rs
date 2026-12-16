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
    // Held across the checks and the write, so no other call sees the store and the index
    // disagree.
    let mut index = state.index.write().map_err(|_| ChainError::Stopped)?;
    let first = headers.first().ok_or_else(|| ChainError::InvalidHeader {
        index: 0,
        reason: RejectReason("no-headers".into()),
    })?;
    let parent = index
        .header(&first.prev_blockhash)
        .ok_or(ChainError::NotConnected)?
        .clone();
    let first_height = BlockHeight::from_u32(parent.height.to_u32() + 1);
    // The last stored header, then this call's new headers, in chain order. The last entry is the
    // parent of the next header.
    let mut branch = vec![(first.prev_blockhash, parent)];
    for (position, header) in headers.iter().enumerate() {
        if branch
            .last()
            .is_none_or(|(parent_hash, _)| *parent_hash != header.prev_blockhash)
        {
            return Err(ChainError::InvalidHeader {
                index: position,
                reason: RejectReason("non-continuous headers sequence".into()),
            });
        }
        let hash = header.block_hash();
        // The header can already be stored, so the index is checked first.
        match index.header(&hash) {
            // A stored header's parent is stored too, so the stored headers come before the new
            // ones, and the branch holds only the previous stored header.
            Some(entry) => branch = vec![(hash, entry.clone())],
            None => {
                let entry = check_header(
                    &state.consensus,
                    &index,
                    &branch,
                    header,
                    hash,
                    position,
                    now,
                )?;
                branch.push((hash, entry));
            }
        }
    }
    let (last_height, last_chain_work) = branch
        .last()
        .map(|(_, last)| (last.height, last.chain_work))
        .ok_or_else(|| ChainError::Storage("the branch is empty".into()))?;
    if let Some(min_chain_work) = min_chain_work
        && last_chain_work <= min_chain_work
    {
        return Err(ChainError::NotEnoughWork(last_chain_work));
    }
    let mut batch = state.store.batch();
    for (hash, entry) in branch.iter().skip(1) {
        batch
            .put::<Headers>(hash, entry)
            .map_err(|error| ChainError::Storage(error.to_string()))?;
    }
    batch
        .write()
        .map_err(|error| ChainError::Storage(error.to_string()))?;
    for (hash, entry) in branch.into_iter().skip(1) {
        index.insert_header(hash, entry);
    }
    Ok(ValidatedHeaders {
        first_height,
        last_height,
        last_chain_work,
    })
}

/// The checks of Bitcoin Core's `CheckBlockHeader` and `ContextualCheckBlockHeader`, in its order.
/// Returns the header's entry. `branch` ends with the header's parent, `index` is the header's
/// position in the call's input, `now` the current time in seconds since the epoch.
fn check_header(
    consensus: &Consensus,
    stored: &Index,
    branch: &[(BlockHash, HeaderEntry)],
    new_header: &Header,
    hash: BlockHash,
    index: usize,
    now: i64,
) -> Result<HeaderEntry, ChainError> {
    let (_, parent) = branch
        .last()
        .ok_or_else(|| ChainError::Storage("the branch is empty".into()))?;
    let height = BlockHeight::from_u32(parent.height.to_u32() + 1);
    check_pow(consensus, stored, branch, new_header, hash, index)?;
    check_time(consensus, stored, branch, new_header, index, now)?;
    check_version(consensus, new_header, height, index)?;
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
    consensus: &Consensus,
    stored: &Index,
    branch: &[(BlockHash, HeaderEntry)],
    new_header: &Header,
    hash: BlockHash,
    index: usize,
) -> Result<(), ChainError> {
    let target = Target::from_compact(new_header.bits).unwrap_or(Target::ZERO);
    let meets_target = target != Target::ZERO
        && target <= consensus.params.max_attainable_target
        && target.is_met_by(hash);
    if !meets_target {
        return Err(ChainError::InvalidHeader {
            index,
            reason: RejectReason("high-hash".into()),
        });
    }
    if new_header.bits != required_bits(consensus, stored, branch, new_header)? {
        return Err(ChainError::InvalidHeader {
            index,
            reason: RejectReason("bad-diffbits".into()),
        });
    }
    Ok(())
}

/// Bitcoin Core's `GetNextWorkRequired` and `CalculateNextWorkRequired`, BIP94 included.
fn required_bits(
    consensus: &Consensus,
    stored: &Index,
    branch: &[(BlockHash, HeaderEntry)],
    new_header: &Header,
) -> Result<CompactTarget, ChainError> {
    let (_, parent) = branch
        .last()
        .ok_or_else(|| ChainError::Storage("the branch is empty".into()))?;
    let interval = consensus.params.difficulty_adjustment_interval();
    if !(parent.height.to_u32() + 1).is_multiple_of(interval) {
        if !consensus.params.allow_min_difficulty_blocks {
            return Ok(parent.header.bits);
        }
        let pow_limit = consensus.params.max_attainable_target.to_compact_lossy();
        // Testnet's min-difficulty rule: a header more than 20 minutes after its parent may use
        // the proof-of-work limit. The sum saturates instead of overflowing, as Bitcoin Core's
        // 64-bit sum is then above every header time.
        if new_header.time.to_u32()
            > parent
                .header
                .time
                .to_u32()
                .saturating_add(consensus.params.pow_target_spacing * 2)
        {
            return Ok(pow_limit);
        }
        // The bits of the last header not mined under the min-difficulty rule.
        let entry = ancestors(stored, branch)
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
    let first = ancestor(stored, branch, first_height)
        .ok_or_else(|| ChainError::Storage("an ancestor of a header is missing".into()))?;
    let timespan = i64::from(parent.header.time.to_u32()) - i64::from(first.header.time.to_u32());
    // BIP94 starts from the first header of the period: it cannot use the min-difficulty rule.
    let bits = if consensus.params.enforce_bip94 {
        first.header.bits
    } else {
        parent.header.bits
    };
    Ok(CompactTarget::from_next_work_required(
        bits,
        timespan,
        &consensus.params,
    ))
}

fn check_time(
    consensus: &Consensus,
    stored: &Index,
    branch: &[(BlockHash, HeaderEntry)],
    new_header: &Header,
    index: usize,
    now: i64,
) -> Result<(), ChainError> {
    let (_, parent) = branch
        .last()
        .ok_or_else(|| ChainError::Storage("the branch is empty".into()))?;
    // Signed, so differences of times can be negative.
    let time = i64::from(new_header.time.to_u32());
    let median_time_past = median_time_past(stored, branch)
        .ok_or_else(|| ChainError::Storage("an ancestor of a header is missing".into()))?;
    if time <= i64::from(median_time_past.to_u32()) {
        return Err(ChainError::InvalidHeader {
            index,
            reason: RejectReason("time-too-old".into()),
        });
    }
    let interval = consensus.params.difficulty_adjustment_interval();
    if consensus.params.enforce_bip94
        && (parent.height.to_u32() + 1).is_multiple_of(interval)
        && time < i64::from(parent.header.time.to_u32()) - MAX_TIMEWARP
    {
        return Err(ChainError::InvalidHeader {
            index,
            reason: RejectReason("time-timewarp-attack".into()),
        });
    }
    if time > now + MAX_FUTURE_BLOCK_TIME {
        return Err(ChainError::InvalidHeader {
            index,
            reason: RejectReason("time-too-new".into()),
        });
    }
    Ok(())
}

/// The minimum versions after BIP34, BIP66 and BIP65.
fn check_version(
    consensus: &Consensus,
    new_header: &Header,
    height: BlockHeight,
    index: usize,
) -> Result<(), ChainError> {
    let version = new_header.version.to_consensus();
    let outdated = (version < 2 && height >= consensus.params.bip34_height)
        || (version < 3 && height >= consensus.params.bip66_height)
        || (version < 4 && height >= consensus.params.bip65_height);
    if outdated {
        return Err(ChainError::InvalidHeader {
            index,
            reason: RejectReason(format!("bad-version(0x{version:08x})")),
        });
    }
    Ok(())
}

/// The last entry of `branch` and its ancestors, newest first: the branch backwards, then the
/// stored headers before it, back to the genesis. Lazy: each stored entry is one index lookup by
/// parent hash, made only when the caller asks for it, so callers take only what they need.
fn ancestors<'a>(
    stored: &'a Index,
    branch: &'a [(BlockHash, HeaderEntry)],
) -> impl Iterator<Item = &'a HeaderEntry> {
    let before = branch
        .first()
        .and_then(|(_, first)| stored.header(&first.header.prev_blockhash));
    branch
        .iter()
        .rev()
        .map(|(_, entry)| entry)
        .chain(iter::successors(before, |entry| {
            stored.header(&entry.header.prev_blockhash)
        }))
}

/// The ancestor of the last entry of `branch` at `height`, or that entry itself. Below the branch,
/// walks back by parent hash until it reaches the active chain, then reads that by height.
fn ancestor<'a>(
    stored: &'a Index,
    branch: &'a [(BlockHash, HeaderEntry)],
    height: BlockHeight,
) -> Option<&'a HeaderEntry> {
    let (first_hash, first) = branch.first()?;
    if height >= first.height {
        let position = usize::try_from(height.to_u32() - first.height.to_u32()).ok()?;
        return branch.get(position).map(|(_, entry)| entry);
    }
    let mut hash = *first_hash;
    let mut entry = first;
    while entry.height > height {
        if stored.is_active(hash, entry.height) {
            return stored.header_at(height);
        }
        hash = entry.header.prev_blockhash;
        entry = stored.header(&hash)?;
    }
    (entry.height == height).then_some(entry)
}

/// The median time of the last entry of `branch` and its 10 ancestors, or of all its ancestors
/// near the genesis, as Bitcoin Core's `GetMedianTimePast`. `None` if an ancestor is missing.
fn median_time_past(stored: &Index, branch: &[(BlockHash, HeaderEntry)]) -> Option<BlockMtp> {
    let (_, last) = branch.last()?;
    let expected = MEDIAN_TIME_SPAN.min(usize::try_from(last.height.to_u32()).ok()? + 1);
    let mut times: Vec<u32> = ancestors(stored, branch)
        .take(MEDIAN_TIME_SPAN)
        .map(|entry| entry.header.time.to_u32())
        .collect();
    if times.len() != expected {
        return None;
    }
    times.sort_unstable();
    Some(BlockMtp::from_u32(times[times.len() / 2]))
}
