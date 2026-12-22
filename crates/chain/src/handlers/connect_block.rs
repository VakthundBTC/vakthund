use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use bitcoin::constants::MAX_BLOCK_SIGOPS_COST;
use bitcoin::encoding::encode_to_vec;
use bitcoin::locktime::{absolute, relative};
use bitcoin::script::ScriptBufExt as _;
use bitcoin::transaction::{TransactionExt as _, Version};
use bitcoin::{
    Amount, Block, BlockHash, BlockHeight, BlockMtp, OutPoint, ScriptSigBuf, Transaction, TxOut,
    Txid,
};
use bitcoinkernel::{KernelError, ScriptVerificationFlags, ScriptVerifyError};
use interfaces::chain::{ChainError, Coin, HeaderEntry, RejectReason, Tip};

use crate::consensus::{BIP30_REACTIVATION_HEIGHT, COINBASE_MATURITY, MAX_SCRIPT_SIZE};
use crate::requests::ConnectBlockRequest;
use crate::state::State;
use crate::tables::{Active, ActiveEntry, Blocks, Coins, Meta, MetaKey, TipRecord, Undo};

struct Candidate {
    hash: BlockHash,
    entry: HeaderEntry,
    block: Block,
    parent_mtp: BlockMtp,
    enforce_bip30: bool,
}

struct TxToVerify {
    tx_index: usize,
    spent_outputs: Vec<TxOut>,
}

struct PreparedBlock {
    /// Diff over `coins` before Phase 3 commits: absent = untouched (fall back to store),
    /// `Some(coin)` = created in this block, `None` = spent tombstone (blocks store fallback).
    overlay: HashMap<OutPoint, Option<Coin>>,
    undo: Vec<Coin>,
    to_verify: Vec<TxToVerify>,
}

/// `docs/modules/chain/README.md`, "Blocks" (`connect_block`).
pub fn connect_block(
    state: &State,
    ConnectBlockRequest { hash }: ConnectBlockRequest,
) -> Result<Tip, ChainError> {
    let candidate = load_candidate(state, hash)?;
    let flags = state
        .consensus
        .script_flags(candidate.entry.height, candidate.hash);
    let prepared = prepare_block(state, &candidate, flags)?;
    verify_block_scripts(candidate.block.as_parts().1, &prepared.to_verify, flags)?;
    commit_block(state, &candidate, &prepared)
}

/// Phase 0: preconditions and loading the candidate block from storage.
fn load_candidate(state: &State, hash: BlockHash) -> Result<Candidate, ChainError> {
    // Only `connect_block` and `disconnect_tip` mutate the active chain, and they run one at a
    // time, so the tip and parent MTP read here stay valid until the commit.
    let (entry, parent_mtp, enforce_bip30) = {
        let index = state.index.read().map_err(|_| ChainError::Stopped)?;
        let entry = index
            .header(&hash)
            .cloned()
            .ok_or(ChainError::UnknownHeader)?;
        if !entry.has_block {
            return Err(ChainError::NoBlock);
        }
        let tip = index
            .tip()
            .ok_or_else(|| ChainError::Storage("the index has no tip".into()))?;
        if entry.header.prev_blockhash != tip.hash {
            return Err(ChainError::NotSequential);
        }
        let parent_mtp = index
            .active_entry(tip.height)
            .ok_or_else(|| ChainError::Storage("the tip has no active entry".into()))?
            .median_time_past;
        let enforce_bip30 = if state.consensus.is_bip30_exception(entry.height, hash) {
            false
        } else if entry.height >= BIP30_REACTIVATION_HEIGHT {
            true
        } else {
            // Core skips BIP30 only when the BIP34 activation block is an active ancestor (so
            // `height > bip34_height` on mainnet). Testnet4 and regtest have no BIP34 hash and
            // always enforce BIP30.
            !state.consensus.bip34_hash.is_some_and(|bip34_hash| {
                index.is_active(bip34_hash, state.consensus.params.bip34_height)
            })
        };
        (entry, parent_mtp, enforce_bip30)
    };

    let block = state
        .store
        .get::<Blocks>(&hash)
        .map_err(|error| ChainError::Storage(error.to_string()))?
        .ok_or_else(|| {
            ChainError::Storage("header has_block is true but block is missing".into())
        })?;
    if block.block_hash() != hash {
        return Err(ChainError::Storage(
            "stored block hash does not match key".into(),
        ));
    }

    Ok(Candidate {
        hash,
        entry,
        block,
        parent_mtp,
        enforce_bip30,
    })
}

/// Phase 1: contextual block checks, BIP30, sequential UTXO walk, BIP68, sigops and subsidy.
fn prepare_block(
    state: &State,
    candidate: &Candidate,
    flags: ScriptVerificationFlags,
) -> Result<PreparedBlock, ChainError> {
    let height = candidate.entry.height;
    let (header, transactions) = candidate.block.as_parts();
    let Some((coinbase, non_coinbase)) = transactions.split_first() else {
        return Err(ChainError::Storage(
            "stored block has no transactions".into(),
        ));
    };

    let lock_time_cutoff = if height >= state.consensus.csv_height {
        candidate.parent_mtp.to_u32()
    } else {
        header.time.to_u32()
    };
    for tx in transactions {
        if !is_final_tx(tx, height, lock_time_cutoff) {
            return Err(consensus_error("bad-txns-nonfinal"));
        }
    }

    if height >= state.consensus.params.bip34_height {
        check_bip34(coinbase, height)?;
    }

    let txids: Vec<Txid> = transactions.iter().map(Transaction::compute_txid).collect();
    if candidate.enforce_bip30 {
        check_bip30(state, transactions, &txids)?;
    }

    let mut overlay: HashMap<OutPoint, Option<Coin>> = HashMap::new();
    let mut undo = Vec::new();
    let mut to_verify = Vec::with_capacity(non_coinbase.len());
    let mut total_fees = Amount::ZERO;

    let mut total_sigop_cost = coinbase.total_sigop_cost(|_| None);
    if total_sigop_cost > MAX_BLOCK_SIGOPS_COST as usize {
        return Err(consensus_error("bad-blk-sigops"));
    }
    insert_spendable_outputs(&mut overlay, coinbase, txids[0], height, true);

    let count_p2sh_and_witness =
        (flags & (bitcoinkernel::VERIFY_P2SH | bitcoinkernel::VERIFY_WITNESS)) != 0;
    let enforce_bip68 = height >= state.consensus.csv_height;

    for (offset, tx) in non_coinbase.iter().enumerate() {
        let tx_index = offset + 1;
        let txid = txids[tx_index];

        let mut spent_coins = Vec::with_capacity(tx.inputs.len());
        for input in &tx.inputs {
            let coin = lookup_coin(state, &overlay, &input.previous_output)?
                .ok_or_else(|| consensus_error("bad-txns-inputs-missingorspent"))?;
            spent_coins.push(coin);
        }

        let tx_fee = check_tx_inputs(tx, &spent_coins, height)?;
        total_fees = total_fees
            .checked_add(tx_fee)
            .ok_or_else(|| consensus_error("bad-txns-accumulated-fee-outofrange"))?;

        if enforce_bip68 && tx.version >= Version::TWO {
            check_bip68(state, tx, &spent_coins, height, candidate.parent_mtp)?;
        }

        let tx_sigop_cost = if count_p2sh_and_witness {
            let prevouts: HashMap<OutPoint, &TxOut> = tx
                .inputs
                .iter()
                .zip(&spent_coins)
                .map(|(input, coin)| (input.previous_output, &coin.output))
                .collect();
            tx.total_sigop_cost(|outpoint| prevouts.get(outpoint).copied().cloned())
        } else {
            tx.total_sigop_cost(|_| None)
        };
        total_sigop_cost = total_sigop_cost.saturating_add(tx_sigop_cost);
        if total_sigop_cost > MAX_BLOCK_SIGOPS_COST as usize {
            return Err(consensus_error("bad-blk-sigops"));
        }

        let spent_outputs = spent_coins.iter().map(|coin| coin.output.clone()).collect();
        to_verify.push(TxToVerify {
            tx_index,
            spent_outputs,
        });
        for (input, coin) in tx.inputs.iter().zip(spent_coins) {
            overlay.insert(input.previous_output, None);
            undo.push(coin);
        }
        insert_spendable_outputs(&mut overlay, tx, txid, height, false);
    }

    let max_reward = state
        .consensus
        .block_subsidy(height)
        .saturating_add(total_fees.to_sat());
    let coinbase_value = coinbase.outputs.iter().fold(0u64, |sum, output| {
        sum.saturating_add(output.amount.to_sat())
    });
    if coinbase_value > max_reward {
        return Err(consensus_error("bad-cb-amount"));
    }

    Ok(PreparedBlock {
        overlay,
        undo,
        to_verify,
    })
}

/// Bitcoin Core's `IsFinalTx`.
fn is_final_tx(tx: &Transaction, height: BlockHeight, lock_time_cutoff: u32) -> bool {
    if !tx.is_lock_time_enabled() {
        return true;
    }
    match tx.lock_time {
        absolute::LockTime::Blocks(lock_height) => lock_height.to_u32() < height.to_u32(),
        absolute::LockTime::Seconds(lock_time) => lock_time.to_u32() < lock_time_cutoff,
    }
}

/// BIP34: the coinbase `scriptSig` must begin with the minimal script push of `height`.
fn check_bip34(coinbase: &Transaction, height: BlockHeight) -> Result<(), ChainError> {
    let mut expected = ScriptSigBuf::new();
    expected.push_int_unchecked(i64::from(height.to_u32()));
    let matches = coinbase
        .inputs
        .first()
        .is_some_and(|input| input.script_sig.as_bytes().starts_with(expected.as_bytes()));
    if !matches {
        return Err(consensus_error("bad-cb-height"));
    }
    Ok(())
}

/// BIP30: no transaction may overwrite an existing unspent output in the UTXO set.
fn check_bip30(
    state: &State,
    transactions: &[Transaction],
    txids: &[Txid],
) -> Result<(), ChainError> {
    for (tx, &txid) in transactions.iter().zip(txids) {
        for (vout, _) in (0u32..).zip(&tx.outputs) {
            let outpoint = OutPoint { txid, vout };
            let exists = state
                .store
                .get::<Coins>(&outpoint)
                .map_err(|error| ChainError::Storage(error.to_string()))?
                .is_some();
            if exists {
                return Err(consensus_error("bad-txns-BIP30"));
            }
        }
    }
    Ok(())
}

fn lookup_coin(
    state: &State,
    overlay: &HashMap<OutPoint, Option<Coin>>,
    outpoint: &OutPoint,
) -> Result<Option<Coin>, ChainError> {
    if let Some(entry) = overlay.get(outpoint) {
        return Ok(entry.clone());
    }
    state
        .store
        .get::<Coins>(outpoint)
        .map_err(|error| ChainError::Storage(error.to_string()))
}

/// Bitcoin Core's `Consensus::CheckTxInputs`: coinbase maturity, value ranges, and fee calculation.
fn check_tx_inputs(
    tx: &Transaction,
    spent_coins: &[Coin],
    height: BlockHeight,
) -> Result<Amount, ChainError> {
    let mut value_in = Amount::ZERO;
    for coin in spent_coins {
        let age = height
            .to_u32()
            .checked_sub(coin.height.to_u32())
            .ok_or_else(|| {
                ChainError::Storage("spent coin height exceeds candidate height".into())
            })?;
        if coin.is_coinbase && age < COINBASE_MATURITY {
            return Err(consensus_error("bad-txns-premature-spend-of-coinbase"));
        }
        value_in = value_in
            .checked_add(coin.output.amount)
            .ok_or_else(|| consensus_error("bad-txns-inputvalues-outofrange"))?;
    }
    let value_out = tx
        .outputs
        .iter()
        .try_fold(Amount::ZERO, |sum, output| sum.checked_add(output.amount))
        .ok_or_else(|| consensus_error("bad-txns-txouttotal-toolarge"))?;
    value_in
        .checked_sub(value_out)
        .ok_or_else(|| consensus_error("bad-txns-in-belowout"))
}

/// BIP68: relative sequence locks (`CalculateSequenceLocks` and `EvaluateSequenceLocks`).
fn check_bip68(
    state: &State,
    tx: &Transaction,
    spent_coins: &[Coin],
    height: BlockHeight,
    parent_mtp: BlockMtp,
) -> Result<(), ChainError> {
    let mut index_guard = None;
    for (input, coin) in tx.inputs.iter().zip(spent_coins) {
        let Some(lock) = input.sequence.to_relative_lock_time() else {
            continue;
        };
        match lock {
            relative::LockTime::Blocks(blocks) => {
                // `min_height` is the last invalid block height, as in Bitcoin Core.
                let min_height = i64::from(coin.height.to_u32()) + i64::from(blocks.to_count()) - 1;
                if min_height >= i64::from(height.to_u32()) {
                    return Err(consensus_error("bad-txns-nonfinal"));
                }
            }
            relative::LockTime::Time(time) => {
                let index = match &index_guard {
                    Some(guard) => guard,
                    None => {
                        index_guard.insert(state.index.read().map_err(|_| ChainError::Stopped)?)
                    }
                };
                // For a same-block coin (`coin.height == height`), `height - 1` is the tip, whose
                // active entry holds `parent_mtp`.
                let prev_height = BlockHeight::from_u32(coin.height.to_u32().saturating_sub(1));
                let prev_mtp = index
                    .active_entry(prev_height)
                    .ok_or_else(|| {
                        ChainError::Storage("missing active entry for spent coin".into())
                    })?
                    .median_time_past;
                let lock_seconds = i64::from(time.to_512_second_intervals()) * 512;
                let min_time = i64::from(prev_mtp.to_u32()) + lock_seconds - 1;
                if min_time >= i64::from(parent_mtp.to_u32()) {
                    return Err(consensus_error("bad-txns-nonfinal"));
                }
            }
        }
    }
    Ok(())
}

fn insert_spendable_outputs(
    overlay: &mut HashMap<OutPoint, Option<Coin>>,
    tx: &Transaction,
    txid: Txid,
    height: BlockHeight,
    is_coinbase: bool,
) {
    for (vout, output) in (0u32..).zip(&tx.outputs) {
        // Bitcoin Core's `CScript::IsUnspendable`.
        if output.script_pubkey.is_op_return() || output.script_pubkey.len() > MAX_SCRIPT_SIZE {
            continue;
        }
        overlay.insert(
            OutPoint { txid, vout },
            Some(Coin {
                output: output.clone(),
                height,
                is_coinbase,
            }),
        );
    }
}

/// Minimum number of non-coinbase transactions before spawning worker threads for Phase 2.
const PARALLEL_VERIFY_MIN_TXS: usize = 16;

/// Phase 2: verifies scripts of every non-coinbase transaction via `bitcoinkernel`.
fn verify_block_scripts(
    transactions: &[Transaction],
    to_verify: &[TxToVerify],
    flags: ScriptVerificationFlags,
) -> Result<(), ChainError> {
    // Leave one core free for Tokio I/O and RocksDB background work.
    let workers = thread::available_parallelism()
        .map_or(1, |count| count.get().saturating_sub(1).max(1))
        .min(to_verify.len());
    if workers <= 1 || to_verify.len() < PARALLEL_VERIFY_MIN_TXS {
        for job in to_verify {
            verify_transaction_scripts(&transactions[job.tx_index], &job.spent_outputs, flags)?;
        }
        return Ok(());
    }

    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let run_worker = || -> Result<(), ChainError> {
        loop {
            if failed.load(Ordering::Relaxed) {
                return Ok(());
            }
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(job) = to_verify.get(index) else {
                return Ok(());
            };
            if let Err(error) =
                verify_transaction_scripts(&transactions[job.tx_index], &job.spent_outputs, flags)
            {
                failed.store(true, Ordering::Relaxed);
                return Err(error);
            }
        }
    };

    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers - 1);
        for _ in 0..(workers - 1) {
            handles.push(scope.spawn(run_worker));
        }
        let mut first_error = run_worker().err();
        for handle in handles {
            match handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    if matches!(error, ChainError::Kernel(_)) || first_error.is_none() {
                        first_error = Some(error);
                    }
                }
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    })
}

/// Verifies every input script of one transaction. Pure and thread-safe, so Phase 2 can be
/// parallelized across threads without locking.
fn verify_transaction_scripts(
    tx: &Transaction,
    spent_outputs: &[TxOut],
    flags: ScriptVerificationFlags,
) -> Result<(), ChainError> {
    let tx_bytes = encode_to_vec(tx);
    let kernel_tx = bitcoinkernel::Transaction::new(&tx_bytes)
        .map_err(|error| ChainError::Kernel(error.to_string()))?;

    let mut prevouts = Vec::with_capacity(spent_outputs.len());
    let mut kernel_outputs = Vec::with_capacity(spent_outputs.len());
    for output in spent_outputs {
        let script = bitcoinkernel::ScriptPubkey::new(output.script_pubkey.as_bytes())
            .map_err(|error| ChainError::Kernel(error.to_string()))?;
        let amount = i64::try_from(output.amount.to_sat())
            .map_err(|error| ChainError::Kernel(error.to_string()))?;
        kernel_outputs.push(bitcoinkernel::TxOut::new(&script, amount));
        prevouts.push((script, amount));
    }

    let precomputed = bitcoinkernel::PrecomputedTransactionData::new(&kernel_tx, &kernel_outputs)
        .map_err(|error| ChainError::Kernel(error.to_string()))?;

    for (input_index, (script, amount)) in prevouts.iter().enumerate() {
        match bitcoinkernel::verify(
            script,
            Some(*amount),
            &kernel_tx,
            input_index,
            Some(flags),
            &precomputed,
        ) {
            Ok(()) => {}
            Err(KernelError::ScriptVerify(ScriptVerifyError::Invalid)) => {
                return Err(consensus_error("block-script-verify-flag-failed"));
            }
            Err(error) => return Err(ChainError::Kernel(error.to_string())),
        }
    }
    Ok(())
}

/// Phase 3: applies the UTXO diff, undo, active entry and tip move in one batch, then updates the
/// in-memory index (`docs/architecture/storage.md`, "Connecting a block to the tip block").
fn commit_block(
    state: &State,
    candidate: &Candidate,
    prepared: &PreparedBlock,
) -> Result<Tip, ChainError> {
    let mut batch = state.store.batch();
    for (outpoint, coin) in &prepared.overlay {
        match coin {
            Some(coin) => batch
                .put::<Coins>(outpoint, coin)
                .map_err(|error| ChainError::Storage(error.to_string()))?,
            None => batch
                .delete::<Coins>(outpoint)
                .map_err(|error| ChainError::Storage(error.to_string()))?,
        }
    }
    batch
        .put::<Undo>(&candidate.hash, &prepared.undo)
        .map_err(|error| ChainError::Storage(error.to_string()))?;

    // Held across the write, so no other call sees the store and the index disagree.
    let mut index = state.index.write().map_err(|_| ChainError::Stopped)?;
    let active_entry = ActiveEntry {
        hash: candidate.hash,
        time: candidate.entry.header.time,
        median_time_past: index.next_median_time_past(candidate.entry.header.time),
    };
    batch
        .put::<Active>(&candidate.entry.height, &active_entry)
        .map_err(|error| ChainError::Storage(error.to_string()))?;
    batch
        .put::<Meta>(
            &MetaKey::Tip,
            &TipRecord {
                hash: candidate.hash,
                height: candidate.entry.height,
            },
        )
        .map_err(|error| ChainError::Storage(error.to_string()))?;
    batch
        .write()
        .map_err(|error| ChainError::Storage(error.to_string()))?;
    index.push_active(active_entry);

    Ok(Tip {
        hash: candidate.hash,
        height: candidate.entry.height,
        chain_work: candidate.entry.chain_work,
    })
}

fn consensus_error(reason: &str) -> ChainError {
    ChainError::Consensus {
        reason: RejectReason(reason.into()),
    }
}
