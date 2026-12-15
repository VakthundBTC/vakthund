//! `store_headers` and its checks (`docs/modules/chain/README.md`, "Headers" and "store_headers").

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use bitcoin::block::{Header, HeaderExt as _};
use bitcoin::pow::{CompactTargetExt as _, TargetExt as _, Work};
use bitcoin::{BlockHash, BlockHeight, BlockMtp, CompactTarget, Target};
use interfaces::chain::{ChainError, HeaderEntry, RejectReason, ValidatedHeaders};

use crate::consensus::Consensus;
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
    // A clock before the epoch makes every header too new, which is the safe side.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        });
    // Held across the checks and the write, so no other call sees the store and the index
    // disagree.
    let mut index = state.index.write().map_err(|_| ChainError::Stopped)?;
    let first = headers.first().ok_or_else(|| ChainError::InvalidHeader {
        index: 0,
        reason: RejectReason("no-headers".into()),
    })?;
    let mut parent_hash = first.prev_blockhash;
    let parent = index.header(&parent_hash).ok_or(ChainError::NotConnected)?;
    let first_height = BlockHeight::from_u32(parent.height.to_u32() + 1);
    let mut last = (parent.height, parent.chain_work);
    let mut view = HeaderView::new(&index);
    for (position, header) in headers.iter().enumerate() {
        if header.prev_blockhash != parent_hash {
            return Err(ChainError::InvalidHeader {
                index: position,
                reason: RejectReason("non-continuous headers sequence".into()),
            });
        }
        let hash = header.block_hash();
        let entry = match view.get(&hash) {
            Some(entry) => entry.clone(),
            None => {
                let entry = check_header(
                    &state.consensus,
                    &view,
                    header,
                    hash,
                    parent_hash,
                    position,
                    now,
                )?;
                view.add(hash, entry.clone());
                entry
            }
        };
        last = (entry.height, entry.chain_work);
        parent_hash = hash;
    }
    if let Some(min_chain_work) = min_chain_work
        && last.1 <= min_chain_work
    {
        return Err(ChainError::NotEnoughWork(last.1));
    }
    let new = view.pending;
    let mut batch = state.store.batch();
    for (hash, entry) in &new {
        batch
            .put::<Headers>(hash, entry)
            .map_err(|error| ChainError::Storage(error.to_string()))?;
    }
    batch
        .write()
        .map_err(|error| ChainError::Storage(error.to_string()))?;
    for (hash, entry) in new {
        index.insert_header(hash, entry);
    }
    Ok(ValidatedHeaders {
        first_height,
        last_height: last.0,
        last_chain_work: last.1,
    })
}

/// Bitcoin Core's `MedianTimeSpan`.
const MEDIAN_TIME_SPAN: usize = 11;
/// Bitcoin Core's `MAX_FUTURE_BLOCK_TIME`, in seconds.
const MAX_FUTURE_BLOCK_TIME: i64 = 2 * 60 * 60;
/// Bitcoin Core's `MAX_TIMEWARP` of BIP94, in seconds.
const MAX_TIMEWARP: i64 = 600;

/// The checks of Bitcoin Core's `CheckBlockHeader` and `ContextualCheckBlockHeader`, in its order.
/// Returns the header's entry. `index` is the header's position in the call's input, `now` the
/// current time in seconds since the epoch.
fn check_header(
    consensus: &Consensus,
    view: &HeaderView,
    header: &Header,
    hash: BlockHash,
    parent_hash: BlockHash,
    index: usize,
    now: i64,
) -> Result<HeaderEntry, ChainError> {
    let parent = view
        .get(&parent_hash)
        .ok_or_else(|| ChainError::Storage("an ancestor of a header is missing".into()))?;
    let height = BlockHeight::from_u32(parent.height.to_u32() + 1);
    check_pow(consensus, header, hash, index)?;
    if header.bits != required_bits(consensus, view, header, parent_hash, parent)? {
        return Err(ChainError::InvalidHeader {
            index,
            reason: RejectReason("bad-diffbits".into()),
        });
    }
    check_time(consensus, view, header, parent_hash, parent, index, now)?;
    check_version(consensus, header, height, index)?;
    Ok(HeaderEntry {
        header: *header,
        height,
        // Valid `bits` after the checks above, so the work is never the fallback.
        chain_work: parent.chain_work + header.work().unwrap_or(Work::ZERO),
        has_block: false,
    })
}

/// Bitcoin Core's `CheckProofOfWork`.
fn check_pow(
    consensus: &Consensus,
    header: &Header,
    hash: BlockHash,
    index: usize,
) -> Result<(), ChainError> {
    let target = Target::from_compact(header.bits).unwrap_or(Target::ZERO);
    let valid = target != Target::ZERO
        && target <= consensus.pow.max_attainable_target
        && target.is_met_by(hash);
    if valid {
        Ok(())
    } else {
        Err(ChainError::InvalidHeader {
            index,
            reason: RejectReason("high-hash".into()),
        })
    }
}

/// Bitcoin Core's `GetNextWorkRequired` and `CalculateNextWorkRequired`, BIP94 included.
fn required_bits(
    consensus: &Consensus,
    view: &HeaderView,
    header: &Header,
    parent_hash: BlockHash,
    parent: &HeaderEntry,
) -> Result<CompactTarget, ChainError> {
    let pow = &consensus.pow;
    let interval = pow.difficulty_adjustment_interval();
    if !(parent.height.to_u32() + 1).is_multiple_of(interval) {
        if !pow.allow_min_difficulty_blocks {
            return Ok(parent.header.bits);
        }
        let pow_limit = pow.max_attainable_target.to_compact_lossy();
        let spacing = u64::from(pow.pow_target_spacing);
        if u64::from(header.time.to_u32()) > u64::from(parent.header.time.to_u32()) + spacing * 2 {
            return Ok(pow_limit);
        }
        // The bits of the last header not mined under the min-difficulty rule.
        let mut entry = parent;
        while entry.height != BlockHeight::ZERO
            && !entry.height.to_u32().is_multiple_of(interval)
            && entry.header.bits == pow_limit
        {
            entry = view
                .get(&entry.header.prev_blockhash)
                .ok_or_else(|| ChainError::Storage("an ancestor of a header is missing".into()))?;
        }
        return Ok(entry.header.bits);
    }
    // A retarget height is a positive multiple of the interval, so this cannot underflow.
    let first_height = BlockHeight::from_u32(parent.height.to_u32() - (interval - 1));
    let first = view
        .ancestor(parent_hash, first_height)
        .ok_or_else(|| ChainError::Storage("an ancestor of a header is missing".into()))?;
    let timespan = i64::from(parent.header.time.to_u32()) - i64::from(first.header.time.to_u32());
    // BIP94 starts from the first header of the period: it cannot use the min-difficulty rule.
    let bits = if consensus.bip94 {
        first.header.bits
    } else {
        parent.header.bits
    };
    Ok(CompactTarget::from_next_work_required(bits, timespan, pow))
}

fn check_time(
    consensus: &Consensus,
    view: &HeaderView,
    header: &Header,
    parent_hash: BlockHash,
    parent: &HeaderEntry,
    index: usize,
    now: i64,
) -> Result<(), ChainError> {
    // Signed, so differences of times can be negative.
    let time = i64::from(header.time.to_u32());
    let median_time_past = view
        .median_time_past(parent_hash)
        .ok_or_else(|| ChainError::Storage("an ancestor of a header is missing".into()))?;
    if time <= i64::from(median_time_past.to_u32()) {
        return Err(ChainError::InvalidHeader {
            index,
            reason: RejectReason("time-too-old".into()),
        });
    }
    let interval = consensus.pow.difficulty_adjustment_interval();
    if consensus.bip94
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
    header: &Header,
    height: BlockHeight,
    index: usize,
) -> Result<(), ChainError> {
    let version = header.version.to_consensus();
    let outdated = (version < 2 && height >= consensus.bip34_height)
        || (version < 3 && height >= consensus.bip66_height)
        || (version < 4 && height >= consensus.bip65_height);
    if outdated {
        return Err(ChainError::InvalidHeader {
            index,
            reason: RejectReason(format!("bad-version(0x{version:08x})")),
        });
    }
    Ok(())
}

/// The stored headers together with the headers of this call that passed their checks but are
/// not stored yet, so the checks of a header can reach its ancestors on any branch.
struct HeaderView<'a> {
    index: &'a Index,
    pending: HashMap<BlockHash, HeaderEntry>,
}

impl<'a> HeaderView<'a> {
    fn new(index: &'a Index) -> Self {
        Self {
            index,
            pending: HashMap::new(),
        }
    }

    fn add(&mut self, hash: BlockHash, entry: HeaderEntry) {
        self.pending.insert(hash, entry);
    }

    fn get(&self, hash: &BlockHash) -> Option<&HeaderEntry> {
        self.pending.get(hash).or_else(|| self.index.header(hash))
    }

    /// The ancestor of the header `hash` at `height`, or the header itself at its own height.
    /// Walks back by parent hash until it reaches the active chain, then reads the active chain by
    /// height.
    fn ancestor(&self, hash: BlockHash, height: BlockHeight) -> Option<&HeaderEntry> {
        let mut hash = hash;
        let mut entry = self.get(&hash)?;
        while entry.height > height {
            if self.index.is_active(hash, entry.height) {
                return self.index.header_at(height);
            }
            hash = entry.header.prev_blockhash;
            entry = self.get(&hash)?;
        }
        (entry.height == height).then_some(entry)
    }

    /// The median time of the header `hash` and its 10 ancestors, or of all its ancestors near the
    /// genesis, as Bitcoin Core's `GetMedianTimePast`.
    fn median_time_past(&self, hash: BlockHash) -> Option<BlockMtp> {
        let mut times = Vec::with_capacity(MEDIAN_TIME_SPAN);
        let mut hash = hash;
        while times.len() < MEDIAN_TIME_SPAN {
            let entry = self.get(&hash)?;
            times.push(entry.header.time.to_u32());
            if entry.height == BlockHeight::ZERO {
                break;
            }
            hash = entry.header.prev_blockhash;
        }
        times.sort_unstable();
        Some(BlockMtp::from_u32(times[times.len() / 2]))
    }
}
