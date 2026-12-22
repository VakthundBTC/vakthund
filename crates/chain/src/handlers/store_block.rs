use std::collections::HashSet;

use bitcoin::block::Header;
use bitcoin::constants::{MAX_BLOCK_SIGOPS_COST, WITNESS_SCALE_FACTOR};
use bitcoin::encoding::CompactSizeEncoder;
use bitcoin::transaction::TransactionExt as _;
use bitcoin::{Amount, Block, BlockHeight, OutPoint, Transaction, Weight};
use interfaces::chain::{ChainError, RejectReason};

use crate::consensus::Consensus;
use crate::requests::StoreBlockRequest;
use crate::state::State;
use crate::tables::{Blocks, Headers};

/// `docs/modules/chain/README.md`, "Blocks": the checks, then one batch with the block and
/// `has_block`, then the index.
pub fn store_block(
    state: &State,
    StoreBlockRequest { block }: StoreBlockRequest,
) -> Result<(), ChainError> {
    let hash = block.block_hash();
    // Not held during the checks, so they do not block the other calls.
    let height = state
        .index
        .read()
        .map_err(|_| ChainError::Stopped)?
        .header(&hash)
        .ok_or(ChainError::UnknownHeader)?
        .height;
    check_block(&state.consensus, &block, height)?;
    // Held across the write, so no other call sees the store and the index disagree.
    let mut index = state.index.write().map_err(|_| ChainError::Stopped)?;
    let mut entry = index
        .header(&hash)
        .cloned()
        .ok_or(ChainError::UnknownHeader)?;
    if entry.has_block {
        return Ok(());
    }
    entry.has_block = true;
    let mut batch = state.store.batch();
    batch
        .put::<Blocks>(&hash, &block)
        .map_err(|error| ChainError::Storage(error.to_string()))?;
    batch
        .put::<Headers>(&hash, &entry)
        .map_err(|error| ChainError::Storage(error.to_string()))?;
    batch
        .write()
        .map_err(|error| ChainError::Storage(error.to_string()))?;
    index.insert_header(hash, entry);
    Ok(())
}

/// Block structure, `CheckTransaction`, Merkle root and witness commitment checks
/// (`docs/modules/chain/README.md`, "Blocks").
fn check_block(
    consensus: &Consensus,
    block: &Block,
    height: BlockHeight,
) -> Result<(), ChainError> {
    let (_, transactions) = block.as_parts();
    let Some((first, rest)) = transactions.split_first() else {
        return Err(invalid("bad-blk-length"));
    };
    if block_weight(transactions) > Weight::MAX_BLOCK.to_wu() {
        return Err(invalid("bad-blk-weight"));
    }
    if !first.is_coinbase() {
        return Err(invalid("bad-cb-missing"));
    }
    if rest.iter().any(|tx| tx.is_coinbase()) {
        return Err(invalid("bad-cb-multiple"));
    }
    for tx in transactions {
        check_transaction(tx)?;
    }
    if !block.check_merkle_root() {
        return Err(invalid("bad-txnmrklroot"));
    }
    // The only check in `store_block` that uses chain context (`height`): run before writing so a
    // peer cannot store corrupted witnesses that `connect_block` would later blacklist.
    if height >= consensus.segwit_height {
        if !block.check_witness_commitment().0 {
            return Err(invalid("bad-witness-commitment"));
        }
    } else if transactions
        .iter()
        .any(|tx| tx.inputs.iter().any(|input| !input.witness.is_empty()))
    {
        return Err(invalid("unexpected-witness"));
    }
    let sigop_cost = transactions.iter().fold(0usize, |cost, tx| {
        cost.saturating_add(tx.total_sigop_cost(|_| None))
    });
    if sigop_cost > MAX_BLOCK_SIGOPS_COST as usize {
        return Err(invalid("bad-blk-sigops"));
    }
    Ok(())
}

/// Bitcoin Core's `CheckTransaction` (individual output amounts are already bounded by `Amount`).
fn check_transaction(tx: &Transaction) -> Result<(), ChainError> {
    if tx.inputs.is_empty() {
        return Err(invalid("bad-txns-vin-empty"));
    }
    if tx.outputs.is_empty() {
        return Err(invalid("bad-txns-vout-empty"));
    }
    tx.outputs
        .iter()
        .try_fold(Amount::ZERO, |sum, output| sum.checked_add(output.amount))
        .ok_or_else(|| invalid("bad-txns-txouttotal-toolarge"))?;
    let mut seen = HashSet::with_capacity(tx.inputs.len());
    if tx
        .inputs
        .iter()
        .any(|input| !seen.insert(input.previous_output))
    {
        return Err(invalid("bad-txns-inputs-duplicate"));
    }
    if tx.is_coinbase() {
        if !(2..=100).contains(&tx.inputs[0].script_sig.len()) {
            return Err(invalid("bad-cb-length"));
        }
    } else if tx
        .inputs
        .iter()
        .any(|input| input.previous_output == OutPoint::COINBASE_PREVOUT)
    {
        return Err(invalid("bad-txns-prevout-null"));
    }
    Ok(())
}

/// Consensus weight in weight units: non-witness header and tx count, plus each transaction's
/// weight.
fn block_weight(transactions: &[Transaction]) -> u64 {
    let header_and_count = Header::SIZE + CompactSizeEncoder::encoded_size(transactions.len());
    let mut weight = (header_and_count as u64).saturating_mul(WITNESS_SCALE_FACTOR as u64);
    for tx in transactions {
        weight = weight.saturating_add(tx.weight().to_wu());
    }
    weight
}

fn invalid(reason: &str) -> ChainError {
    ChainError::InvalidBlock {
        reason: RejectReason(reason.into()),
    }
}
