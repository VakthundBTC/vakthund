use bitcoin::block::{Header, HeaderExt as _};
use bitcoin::pow::Work;
use bitcoin::{BlockHash, BlockHeight};
use interfaces::chain::{ChainError, HeaderEntry};

use crate::state::State;
use crate::tables::Headers;

/// Only for headers that `validate_headers` accepted, so they are not checked again. Headers
/// already stored are skipped: rewriting them would reset `has_block`. One batch, then the index.
pub fn store_headers(state: &State, headers: Vec<Header>) -> Result<(), ChainError> {
    // Held across the write, so no other call sees the store and the index disagree.
    let mut index = state.index.write().map_err(|_| ChainError::Stopped)?;
    let mut new: Vec<(BlockHash, HeaderEntry)> = Vec::with_capacity(headers.len());
    for header in headers {
        let hash = header.block_hash();
        if index.header(&hash).is_some() {
            continue;
        }
        let parent = match new.last() {
            Some((last_hash, last)) if *last_hash == header.prev_blockhash => last,
            _ => index
                .header(&header.prev_blockhash)
                .ok_or(ChainError::NotConnected)?,
        };
        let entry = HeaderEntry {
            header,
            height: BlockHeight::from_u32(parent.height.to_u32() + 1),
            // Bitcoin Core counts invalid `bits` as zero work; validated headers have valid ones.
            chain_work: parent.chain_work + header.work().unwrap_or(Work::ZERO),
            has_block: false,
        };
        new.push((hash, entry));
    }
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
    Ok(())
}
