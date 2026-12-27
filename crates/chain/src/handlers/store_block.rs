use std::collections::HashSet;

use bitcoin::block::Header;
use bitcoin::constants::{MAX_BLOCK_SIGOPS_COST, WITNESS_SCALE_FACTOR};
use bitcoin::encoding::CompactSizeEncoder;
use bitcoin::transaction::TransactionExt as _;
use bitcoin::{Amount, Block, BlockHeight, OutPoint, Transaction, Weight};
use interfaces::chain::ChainError;

use crate::consensus::Consensus;
use crate::handlers::StorageResultExt;
use crate::state::State;
use crate::tables::{Blocks, Headers};

/// `docs/modules/chain/README.md`, "Blocks": the checks, then one batch with the block and
/// `has_block`, then the index.
pub fn store_block(state: &State, block: &Block) -> Result<(), ChainError> {
    let hash = block.block_hash();

    // Not held during the checks, so they do not block the other calls.
    let height = state
        .read_index()?
        .header(&hash)
        .ok_or(ChainError::UnknownHeader)?
        .height;

    check_block(&state.consensus, block, height)?;

    // Held across the write, so no other call sees the store and the index disagree.
    let mut index = state.write_index()?;

    let mut entry = index
        .header(&hash)
        .cloned()
        .ok_or(ChainError::UnknownHeader)?;

    if entry.has_block {
        return Ok(());
    }

    entry.has_block = true;

    let mut batch = state.store.batch();
    batch.put::<Blocks>(&hash, block).or_storage_err()?;
    batch.put::<Headers>(&hash, &entry).or_storage_err()?;
    batch.write().or_storage_err()?;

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

    check_coinbase(transactions)?;
    check_block_weight(transactions)?;
    for tx in transactions {
        check_transaction(tx)?;
    }

    if !block.check_merkle_root() {
        return Err(ChainError::invalid_block("bad-txnmrklroot"));
    }

    // This is the only check in `store_block` that uses chain context (`height`):
    // run before writing so a peer cannot store corrupted witnesses
    // that `connect_block` would later blacklist.
    check_witness_commitment(block, height, consensus)?;

    check_sigop_cost(transactions)?;

    Ok(())
}

/// The first transaction, and only the first, must be a coinbase
fn check_coinbase(transactions: &[Transaction]) -> Result<(), ChainError> {
    let Some((first, rest)) = transactions.split_first() else {
        return Err(ChainError::invalid_block("bad-blk-length"));
    };

    if !first.is_coinbase() {
        return Err(ChainError::invalid_block("bad-cb-missing"));
    }
    if rest.iter().any(|tx| tx.is_coinbase()) {
        return Err(ChainError::invalid_block("bad-cb-multiple"));
    }

    Ok(())
}

/// Bitcoin Core's `CheckTransaction` (individual output amounts are already bounded by `Amount`).
fn check_transaction(tx: &Transaction) -> Result<(), ChainError> {
    if tx.inputs.is_empty() {
        return Err(ChainError::invalid_block("bad-txns-vin-empty"));
    }

    if tx.outputs.is_empty() {
        return Err(ChainError::invalid_block("bad-txns-vout-empty"));
    }

    tx.outputs
        .iter()
        .try_fold(Amount::ZERO, |sum, output| sum.checked_add(output.amount))
        .ok_or_else(|| ChainError::invalid_block("bad-txns-txouttotal-toolarge"))?;

    let mut seen = HashSet::with_capacity(tx.inputs.len());

    if tx
        .inputs
        .iter()
        .any(|input| !seen.insert(input.previous_output))
    {
        return Err(ChainError::invalid_block("bad-txns-inputs-duplicate"));
    }

    if tx.is_coinbase() {
        if !(2..=100).contains(&tx.inputs[0].script_sig.len()) {
            return Err(ChainError::invalid_block("bad-cb-length"));
        }
        return Ok(());
    }

    let has_coinbase_input = tx
        .inputs
        .iter()
        .any(|input| input.previous_output == OutPoint::COINBASE_PREVOUT);

    if has_coinbase_input {
        return Err(ChainError::invalid_block("bad-txns-prevout-null"));
    }

    Ok(())
}

/// Check the consensus weight in weight units: non-witness header and tx count,
/// plus each transaction's weight.
fn check_block_weight(transactions: &[Transaction]) -> Result<(), ChainError> {
    let header_and_count = Header::SIZE + CompactSizeEncoder::encoded_size(transactions.len());

    let mut weight = (header_and_count as u64).saturating_mul(WITNESS_SCALE_FACTOR as u64);
    for tx in transactions {
        weight = weight.saturating_add(tx.weight().to_wu());
    }

    if weight > Weight::MAX_BLOCK.to_wu() {
        return Err(ChainError::invalid_block("bad-blk-weight"));
    }

    Ok(())
}

fn check_sigop_cost(transactions: &[Transaction]) -> Result<(), ChainError> {
    let sigop_cost = transactions.iter().fold(0usize, |cost, tx| {
        cost.saturating_add(tx.total_sigop_cost(|_| None))
    });

    if sigop_cost > MAX_BLOCK_SIGOPS_COST as usize {
        return Err(ChainError::invalid_block("bad-blk-sigops"));
    }

    Ok(())
}

/// BIP141: a valid commitment when there is one or when any input has witness data.
/// No witness data before SegWit.
fn check_witness_commitment(
    block: &Block,
    height: BlockHeight,
    consensus: &Consensus,
) -> Result<(), ChainError> {
    if height >= consensus.segwit_height {
        if !block.check_witness_commitment().0 {
            return Err(ChainError::invalid_block("bad-witness-commitment"));
        }

        return Ok(());
    }

    let txs_with_witness = block
        .as_parts()
        .1
        .iter()
        .any(|tx| tx.inputs.iter().any(|input| !input.witness.is_empty()));

    if txs_with_witness {
        return Err(ChainError::invalid_block("unexpected-witness"));
    }

    Ok(())
}
