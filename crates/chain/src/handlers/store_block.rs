use bitcoin::block::{WitnessCommitment, compute_merkle_root};
use bitcoin::script::ScriptExt as _;
use bitcoin::transaction::TransactionExt as _;
use bitcoin::{Block, BlockHeight};
use interfaces::chain::{ChainError, RejectReason};

use crate::consensus::Consensus;
use crate::requests::StoreBlockRequest;
use crate::state::State;
use crate::tables::{Blocks, Headers};

/// BIP141's commitment output: `OP_RETURN`, a 36-byte push and the commitment header.
const WITNESS_COMMITMENT_PREFIX: [u8; 6] = [0x6a, 0x24, 0xaa, 0x21, 0xa9, 0xed];
/// Bitcoin Core's `MAX_BLOCK_SIGOPS_COST` divided by `WITNESS_SCALE_FACTOR`.
const MAX_BLOCK_LEGACY_SIGOPS: usize = 80_000 / 4;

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
    check_mutation(&state.consensus, &block, height)?;
    check_block(&block)?;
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

/// Bitcoin Core's `IsBlockMutated`: the transactions do not match the header.
fn check_mutation(
    consensus: &Consensus,
    block: &Block,
    height: BlockHeight,
) -> Result<(), ChainError> {
    let (header, transactions) = block.as_parts();
    match compute_merkle_root(transactions) {
        Some(root) if root == header.merkle_root => {}
        // Bitcoin Core's root of no transactions is zero; `CheckBlock` rejects the block.
        None if transactions.is_empty() && header.merkle_root.to_byte_array() == [0; 32] => {}
        // `None` here means duplicates (CVE-2012-2459). With a wrong root too, Bitcoin Core
        // answers `bad-txnmrklroot`; both are mutations.
        None if !transactions.is_empty() => {
            return Err(ChainError::Mutated {
                reason: RejectReason("bad-txns-duplicate".into()),
            });
        }
        _ => {
            return Err(ChainError::Mutated {
                reason: RejectReason("bad-txnmrklroot".into()),
            });
        }
    }
    let Some(coinbase) = transactions.first().filter(|tx| tx.is_coinbase()) else {
        // Without a coinbase, a 64-byte transaction can be an inner node of the merkle tree.
        // `CheckBlock` rejects the block otherwise.
        if transactions.iter().any(|tx| tx.base_size() == 64) {
            return Err(ChainError::Mutated {
                reason: RejectReason("bad-txns-64-byte".into()),
            });
        }
        return Ok(());
    };
    // Bitcoin Core's `CheckWitnessMalleation`. The last matching output is the commitment.
    let commitment = coinbase.outputs.iter().rev().find_map(|output| {
        let payload = output
            .script_pubkey
            .as_bytes()
            .strip_prefix(&WITNESS_COMMITMENT_PREFIX)?;
        <[u8; 32]>::try_from(payload.get(..32)?).ok()
    });
    if let Some(commitment) = commitment.filter(|_| height >= consensus.segwit_height) {
        let reserved = coinbase
            .inputs
            .first()
            .filter(|input| input.witness.len() == 1)
            .and_then(|input| input.witness.get(0))
            .filter(|reserved| reserved.len() == 32)
            .ok_or_else(|| ChainError::Mutated {
                reason: RejectReason("bad-witness-nonce-size".into()),
            })?;
        let matches = block
            .compute_witness_commitment(reserved)
            .is_some_and(|(_, computed)| {
                computed == WitnessCommitment::from_byte_array(commitment)
            });
        if !matches {
            return Err(ChainError::Mutated {
                reason: RejectReason("bad-witness-merkle-match".into()),
            });
        }
        return Ok(());
    }
    // Witness data is allowed only under a commitment.
    let has_witness = transactions
        .iter()
        .any(|tx| tx.inputs.iter().any(|input| !input.witness.is_empty()));
    if has_witness {
        return Err(ChainError::Mutated {
            reason: RejectReason("unexpected-witness".into()),
        });
    }
    Ok(())
}

/// The rest of Bitcoin Core's `CheckBlock`. rust-bitcoin's decoder already rejects the block
/// weight limit and every `CheckTransaction` failure except empty inputs.
fn check_block(block: &Block) -> Result<(), ChainError> {
    let (_, transactions) = block.as_parts();
    let Some((first, rest)) = transactions.split_first() else {
        return Err(ChainError::Consensus {
            reason: RejectReason("bad-blk-length".into()),
        });
    };
    if !first.is_coinbase() {
        return Err(ChainError::Consensus {
            reason: RejectReason("bad-cb-missing".into()),
        });
    }
    if rest.iter().any(|tx| tx.is_coinbase()) {
        return Err(ChainError::Consensus {
            reason: RejectReason("bad-cb-multiple".into()),
        });
    }
    if transactions.iter().any(|tx| tx.inputs.is_empty()) {
        return Err(ChainError::Consensus {
            reason: RejectReason("bad-txns-vin-empty".into()),
        });
    }
    let sigops: usize = transactions
        .iter()
        .map(|tx| {
            let inputs = tx
                .inputs
                .iter()
                .map(|input| input.script_sig.count_sigops_legacy());
            let outputs = tx
                .outputs
                .iter()
                .map(|output| output.script_pubkey.count_sigops_legacy());
            inputs.chain(outputs).sum::<usize>()
        })
        .sum();
    if sigops > MAX_BLOCK_LEGACY_SIGOPS {
        return Err(ChainError::Consensus {
            reason: RejectReason("bad-blk-sigops".into()),
        });
    }
    Ok(())
}
