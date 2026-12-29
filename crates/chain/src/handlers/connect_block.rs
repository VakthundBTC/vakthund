//! `connect_block` (`docs/modules/chain/README.md`, "Blocks"): load the candidate block, run
//! contextual and UTXO checks without writing, verify all input scripts via `bitcoinkernel`, then
//! commit the net changes in one batch.

use std::collections::HashMap;
use std::ops::Range;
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
use interfaces::chain::{ChainError, Coin, HeaderEntry, Tip};
use store::{Batch, Store};

use crate::consensus::{BIP30_REACTIVATION_HEIGHT, COINBASE_MATURITY, MAX_SCRIPT_SIZE};
use crate::handlers::StorageResultExt as _;
use crate::requests::ConnectBlockRequest;
use crate::state::State;
use crate::tables::{Active, ActiveEntry, Blocks, Coins, Meta, MetaKey, TipRecord, Undo};

/// Minimum number of non-coinbase transactions before spawning worker threads for script checks.
const PARALLEL_VERIFY_MIN_TXS: usize = 16;

/// `docs/modules/chain/README.md`, "Blocks" (`connect_block`).
pub fn connect_block(
    state: &State,
    ConnectBlockRequest { hash }: ConnectBlockRequest,
) -> Result<Tip, ChainError> {
    let block = BlockToConnect::load(state, hash)?;
    let prepared = BlockValidationContext::new(state, &block).validate()?;
    verify_block_scripts(&block, &prepared)?;
    commit_block(state, &block, &prepared)
}

/// Immutable candidate block and its chain-context inputs loaded before validation.
struct BlockToConnect {
    hash: BlockHash,
    entry: HeaderEntry,
    block: Block,
    parent_mtp: BlockMtp,
    enforce_bip30: bool,
    script_flags: ScriptVerificationFlags,
}

impl BlockToConnect {
    fn load(state: &State, hash: BlockHash) -> Result<Self, ChainError> {
        // Only `connect_block` and `disconnect_tip` mutate the active chain, and they run one at a
        // time, so the tip and parent MTP read here stay valid until commit.
        let (entry, parent_mtp, enforce_bip30) = {
            let index = state.read_index()?;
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
            .or_storage()?
            .ok_or_else(|| {
                ChainError::Storage("header has_block is true but block is missing".into())
            })?;
        if block.block_hash() != hash {
            return Err(ChainError::Storage(
                "stored block hash does not match key".into(),
            ));
        }

        let script_flags = state.consensus.script_flags(entry.height, hash);
        Ok(Self {
            hash,
            entry,
            block,
            parent_mtp,
            enforce_bip30,
            script_flags,
        })
    }

    fn height(&self) -> BlockHeight {
        self.entry.height
    }

    fn transactions(&self) -> &[Transaction] {
        self.block.as_parts().1
    }
}

enum CoinChange {
    Created(Coin),
    /// Masks a persistent coin in RocksDB until commit.
    Spent,
}

/// In-memory diff over the persistent `coins` table during block validation.
struct CoinsView<'a> {
    store: &'a Store,
    changes: HashMap<OutPoint, CoinChange>,
}

impl<'a> CoinsView<'a> {
    fn new(store: &'a Store) -> Self {
        Self {
            store,
            changes: HashMap::new(),
        }
    }

    fn get(&self, outpoint: &OutPoint) -> Result<Option<Coin>, ChainError> {
        match self.changes.get(outpoint) {
            Some(CoinChange::Created(coin)) => Ok(Some(coin.clone())),
            Some(CoinChange::Spent) => Ok(None),
            None => self.store.get::<Coins>(outpoint).or_storage(),
        }
    }

    fn spend(&mut self, outpoint: OutPoint) {
        // An output created and spent in the same block never needs to touch RocksDB. This is safe
        // because coinbase outputs cannot be spent in the same block (maturity) and non-coinbase
        // outputs cannot overwrite store coins (BIP30/BIP34).
        if matches!(self.changes.get(&outpoint), Some(CoinChange::Created(_))) {
            self.changes.remove(&outpoint);
        } else {
            self.changes.insert(outpoint, CoinChange::Spent);
        }
    }

    fn add_outputs(
        &mut self,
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
            self.changes.insert(
                OutPoint { txid, vout },
                CoinChange::Created(Coin {
                    output: output.clone(),
                    height,
                    is_coinbase,
                }),
            );
        }
    }

    fn write_to(&self, batch: &mut Batch<'_>) -> Result<(), ChainError> {
        for (outpoint, change) in &self.changes {
            match change {
                CoinChange::Created(coin) => batch.put::<Coins>(outpoint, coin).or_storage()?,
                CoinChange::Spent => batch.delete::<Coins>(outpoint).or_storage()?,
            }
        }
        Ok(())
    }
}

/// References one non-coinbase transaction and its spent coins slice inside `PreparedBlock::undo`.
struct ScriptJob {
    tx_index: usize,
    spent_coins: Range<usize>,
}

struct PreparedBlock<'a> {
    coins: CoinsView<'a>,
    undo: Vec<Coin>,
    script_jobs: Vec<ScriptJob>,
}

/// Validates contextual rules, BIP30, the UTXO graph, BIP68, sigops and coinbase reward, building
/// the `CoinsView`, `undo` log and `ScriptJob` list without mutating storage.
struct BlockValidationContext<'a> {
    state: &'a State,
    block: &'a BlockToConnect,
    coins: CoinsView<'a>,
    undo: Vec<Coin>,
    script_jobs: Vec<ScriptJob>,
    total_sigop_cost: usize,
    total_fees: Amount,
    count_p2sh_and_witness: bool,
}

impl<'a> BlockValidationContext<'a> {
    fn new(state: &'a State, block: &'a BlockToConnect) -> Self {
        let has_p2sh = (block.script_flags & bitcoinkernel::VERIFY_P2SH) != 0;
        let has_witness = (block.script_flags & bitcoinkernel::VERIFY_WITNESS) != 0;
        // P2SH and WITNESS are always enabled together (neither only on block 170,060).
        debug_assert_eq!(has_p2sh, has_witness);
        let non_coinbase_len = block.transactions().len().saturating_sub(1);
        Self {
            state,
            block,
            coins: CoinsView::new(&state.store),
            undo: Vec::new(),
            script_jobs: Vec::with_capacity(non_coinbase_len),
            total_sigop_cost: 0,
            total_fees: Amount::ZERO,
            count_p2sh_and_witness: has_p2sh && has_witness,
        }
    }

    /// Runs contextual and UTXO checks in Bitcoin Core's order (`ContextualCheckBlock`, then
    /// `ConnectBlock` up to script verification).
    fn validate(mut self) -> Result<PreparedBlock<'a>, ChainError> {
        let transactions = self.block.transactions();
        let Some((coinbase, non_coinbase)) = transactions.split_first() else {
            return Err(ChainError::Storage(
                "stored block has no transactions".into(),
            ));
        };

        self.check_finality(transactions)?;
        self.check_bip34(coinbase)?;

        let txids: Vec<Txid> = transactions.iter().map(Transaction::compute_txid).collect();
        // Check BIP30 against the parent UTXO set before applying any transaction in this block.
        if self.block.enforce_bip30 {
            self.check_bip30(transactions, &txids)?;
        }

        self.apply_coinbase(coinbase, txids[0])?;
        for (offset, tx) in non_coinbase.iter().enumerate() {
            let tx_index = offset + 1;
            self.apply_transaction(tx_index, tx, txids[tx_index])?;
        }
        self.check_coinbase_reward(coinbase)?;

        Ok(PreparedBlock {
            coins: self.coins,
            undo: self.undo,
            script_jobs: self.script_jobs,
        })
    }

    /// Bitcoin Core's `IsFinalTx` with BIP113 median-time-past cutoff from `csv_height`.
    fn check_finality(&self, transactions: &[Transaction]) -> Result<(), ChainError> {
        let height = self.block.height();
        let cutoff = if height >= self.state.consensus.csv_height {
            self.block.parent_mtp.to_u32()
        } else {
            self.block.entry.header.time.to_u32()
        };
        for tx in transactions {
            if !is_final_tx(tx, height, cutoff) {
                return Err(ChainError::consensus("bad-txns-nonfinal"));
            }
        }
        Ok(())
    }

    /// BIP34: the coinbase `scriptSig` must begin with the minimal script push of `height`.
    fn check_bip34(&self, coinbase: &Transaction) -> Result<(), ChainError> {
        let height = self.block.height();
        if height < self.state.consensus.params.bip34_height {
            return Ok(());
        }
        let mut expected = ScriptSigBuf::new();
        expected.push_int_unchecked(i64::from(height.to_u32()));
        let matches = coinbase
            .inputs
            .first()
            .is_some_and(|input| input.script_sig.as_bytes().starts_with(expected.as_bytes()));
        if !matches {
            return Err(ChainError::consensus("bad-cb-height"));
        }
        Ok(())
    }

    /// BIP30: no transaction may overwrite an existing unspent output in the parent UTXO set.
    fn check_bip30(&self, transactions: &[Transaction], txids: &[Txid]) -> Result<(), ChainError> {
        for (tx, &txid) in transactions.iter().zip(txids) {
            for (vout, _) in (0u32..).zip(&tx.outputs) {
                let exists = self
                    .state
                    .store
                    .get::<Coins>(&OutPoint { txid, vout })
                    .or_storage()?
                    .is_some();
                if exists {
                    return Err(ChainError::consensus("bad-txns-BIP30"));
                }
            }
        }
        Ok(())
    }

    fn apply_coinbase(&mut self, coinbase: &Transaction, txid: Txid) -> Result<(), ChainError> {
        self.add_sigops(coinbase.total_sigop_cost(|_| None))?;
        self.coins
            .add_outputs(coinbase, txid, self.block.height(), true);
        Ok(())
    }

    fn apply_transaction(
        &mut self,
        tx_index: usize,
        tx: &Transaction,
        txid: Txid,
    ) -> Result<(), ChainError> {
        let spent_coins = self.resolve_inputs(tx)?;
        let tx_fee = self.check_tx_inputs(tx, &spent_coins)?;
        self.total_fees = self
            .total_fees
            .checked_add(tx_fee)
            .ok_or_else(|| ChainError::consensus("bad-txns-accumulated-fee-outofrange"))?;
        self.check_bip68(tx, &spent_coins)?;
        self.count_tx_sigops(tx, &spent_coins)?;
        self.record_transaction(tx_index, tx, txid, spent_coins);
        Ok(())
    }

    /// Resolves every input from the block overlay or persistent `coins`. Duplicate inputs within
    /// a transaction were already rejected by `store_block`.
    fn resolve_inputs(&self, tx: &Transaction) -> Result<Vec<Coin>, ChainError> {
        let mut spent_coins = Vec::with_capacity(tx.inputs.len());
        for input in &tx.inputs {
            let coin = self
                .coins
                .get(&input.previous_output)?
                .ok_or_else(|| ChainError::consensus("bad-txns-inputs-missingorspent"))?;
            spent_coins.push(coin);
        }
        Ok(spent_coins)
    }

    /// Bitcoin Core's `Consensus::CheckTxInputs`: coinbase maturity, value ranges and fee.
    fn check_tx_inputs(
        &self,
        tx: &Transaction,
        spent_coins: &[Coin],
    ) -> Result<Amount, ChainError> {
        let height = self.block.height();
        let mut value_in = Amount::ZERO;
        for coin in spent_coins {
            let age = height
                .to_u32()
                .checked_sub(coin.height.to_u32())
                .ok_or_else(|| {
                    ChainError::Storage("spent coin height exceeds candidate height".into())
                })?;
            if coin.is_coinbase && age < COINBASE_MATURITY {
                return Err(ChainError::consensus(
                    "bad-txns-premature-spend-of-coinbase",
                ));
            }
            value_in = value_in
                .checked_add(coin.output.amount)
                .ok_or_else(|| ChainError::consensus("bad-txns-inputvalues-outofrange"))?;
        }
        let value_out = tx
            .outputs
            .iter()
            .try_fold(Amount::ZERO, |sum, output| sum.checked_add(output.amount))
            .ok_or_else(|| ChainError::consensus("bad-txns-txouttotal-toolarge"))?;
        value_in
            .checked_sub(value_out)
            .ok_or_else(|| ChainError::consensus("bad-txns-in-belowout"))
    }

    /// BIP68: relative sequence locks (`CalculateSequenceLocks` and `EvaluateSequenceLocks`).
    fn check_bip68(&self, tx: &Transaction, spent_coins: &[Coin]) -> Result<(), ChainError> {
        let height = self.block.height();
        if height < self.state.consensus.csv_height || tx.version < Version::TWO {
            return Ok(());
        }
        let mut index_guard = None;
        for (input, coin) in tx.inputs.iter().zip(spent_coins) {
            let Some(lock) = input.sequence.to_relative_lock_time() else {
                continue;
            };
            match lock {
                relative::LockTime::Blocks(blocks) => {
                    // `min_height` is the last invalid block height, as in Bitcoin Core.
                    let min_height =
                        i64::from(coin.height.to_u32()) + i64::from(blocks.to_count()) - 1;
                    if min_height >= i64::from(height.to_u32()) {
                        return Err(ChainError::consensus("bad-txns-nonfinal"));
                    }
                }
                relative::LockTime::Time(time) => {
                    let index = match &index_guard {
                        Some(guard) => guard,
                        None => index_guard.insert(self.state.read_index()?),
                    };
                    // For a same-block coin (`coin.height == height`), `height - 1` is the tip,
                    // whose active entry holds `parent_mtp`.
                    let prev_height = BlockHeight::from_u32(coin.height.to_u32().saturating_sub(1));
                    let prev_mtp = index
                        .active_entry(prev_height)
                        .ok_or_else(|| {
                            ChainError::Storage("missing active entry for spent coin".into())
                        })?
                        .median_time_past;
                    let lock_seconds = i64::from(time.to_512_second_intervals()) * 512;
                    let min_time = i64::from(prev_mtp.to_u32()) + lock_seconds - 1;
                    if min_time >= i64::from(self.block.parent_mtp.to_u32()) {
                        return Err(ChainError::consensus("bad-txns-nonfinal"));
                    }
                }
            }
        }
        Ok(())
    }

    fn count_tx_sigops(
        &mut self,
        tx: &Transaction,
        spent_coins: &[Coin],
    ) -> Result<(), ChainError> {
        let cost = if !self.count_p2sh_and_witness {
            tx.total_sigop_cost(|_| None)
        } else if tx.inputs.len() <= 16 {
            tx.total_sigop_cost(|outpoint| {
                tx.inputs
                    .iter()
                    .zip(spent_coins)
                    .find(|(input, _)| &input.previous_output == outpoint)
                    .map(|(_, coin)| coin.output.clone())
            })
        } else {
            let prevouts: HashMap<OutPoint, &TxOut> = tx
                .inputs
                .iter()
                .zip(spent_coins)
                .map(|(input, coin)| (input.previous_output, &coin.output))
                .collect();
            tx.total_sigop_cost(|outpoint| prevouts.get(outpoint).copied().cloned())
        };
        self.add_sigops(cost)
    }

    fn add_sigops(&mut self, cost: usize) -> Result<(), ChainError> {
        self.total_sigop_cost = self.total_sigop_cost.saturating_add(cost);
        if self.total_sigop_cost > MAX_BLOCK_SIGOPS_COST as usize {
            return Err(ChainError::consensus("bad-blk-sigops"));
        }
        Ok(())
    }

    fn record_transaction(
        &mut self,
        tx_index: usize,
        tx: &Transaction,
        txid: Txid,
        spent_coins: Vec<Coin>,
    ) {
        let start = self.undo.len();
        for (input, coin) in tx.inputs.iter().zip(spent_coins) {
            self.coins.spend(input.previous_output);
            self.undo.push(coin);
        }
        self.script_jobs.push(ScriptJob {
            tx_index,
            spent_coins: start..self.undo.len(),
        });
        self.coins.add_outputs(tx, txid, self.block.height(), false);
    }

    fn check_coinbase_reward(&self, coinbase: &Transaction) -> Result<(), ChainError> {
        let max_reward = self
            .state
            .consensus
            .block_subsidy(self.block.height())
            .saturating_add(self.total_fees.to_sat());
        let coinbase_value = coinbase.outputs.iter().fold(0u64, |sum, output| {
            sum.saturating_add(output.amount.to_sat())
        });
        if coinbase_value > max_reward {
            return Err(ChainError::consensus("bad-cb-amount"));
        }
        Ok(())
    }
}

fn is_final_tx(tx: &Transaction, height: BlockHeight, lock_time_cutoff: u32) -> bool {
    if !tx.is_lock_time_enabled() {
        return true;
    }
    match tx.lock_time {
        absolute::LockTime::Blocks(lock_height) => lock_height.to_u32() < height.to_u32(),
        absolute::LockTime::Seconds(lock_time) => lock_time.to_u32() < lock_time_cutoff,
    }
}

/// Verifies scripts of every non-coinbase transaction via `bitcoinkernel`, using scoped worker
/// threads for larger blocks.
fn verify_block_scripts(
    block: &BlockToConnect,
    prepared: &PreparedBlock<'_>,
) -> Result<(), ChainError> {
    let transactions = block.transactions();
    let jobs = &prepared.script_jobs;
    let flags = block.script_flags;

    // Leave one core free for Tokio I/O and RocksDB background work.
    let workers = thread::available_parallelism()
        .map_or(1, |count| count.get().saturating_sub(1).max(1))
        .min(jobs.len());
    if workers <= 1 || jobs.len() < PARALLEL_VERIFY_MIN_TXS {
        for job in jobs {
            verify_transaction_scripts(
                &transactions[job.tx_index],
                &prepared.undo[job.spent_coins.clone()],
                flags,
            )?;
        }
        return Ok(());
    }

    let next = AtomicUsize::new(0);
    // Every worker is joined before commit; this flag only avoids unnecessary work after a failure.
    let failed = AtomicBool::new(false);
    let run_worker = || -> Result<(), ChainError> {
        loop {
            if failed.load(Ordering::Relaxed) {
                return Ok(());
            }
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(job) = jobs.get(index) else {
                return Ok(());
            };
            let result = verify_transaction_scripts(
                &transactions[job.tx_index],
                &prepared.undo[job.spent_coins.clone()],
                flags,
            );
            if let Err(error) = result {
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

/// Pure, thread-safe script verification of every input of one transaction.
fn verify_transaction_scripts(
    tx: &Transaction,
    spent_coins: &[Coin],
    flags: ScriptVerificationFlags,
) -> Result<(), ChainError> {
    let tx_bytes = encode_to_vec(tx);
    let kernel_tx = bitcoinkernel::Transaction::new(&tx_bytes)
        .map_err(|error| ChainError::Kernel(error.to_string()))?;

    // Taproot verification requires every prevout in transaction input order.
    let mut prevouts = Vec::with_capacity(spent_coins.len());
    let mut kernel_outputs = Vec::with_capacity(spent_coins.len());
    for coin in spent_coins {
        let script = bitcoinkernel::ScriptPubkey::new(coin.output.script_pubkey.as_bytes())
            .map_err(|error| ChainError::Kernel(error.to_string()))?;
        let amount = i64::try_from(coin.output.amount.to_sat())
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
                return Err(ChainError::consensus("block-script-verify-flag-failed"));
            }
            Err(error) => return Err(ChainError::Kernel(error.to_string())),
        }
    }
    Ok(())
}

/// Applies the net UTXO diff, undo, active entry and tip move in one batch, then updates the
/// in-memory index (`docs/architecture/storage.md`, "Connecting a block to the tip block").
fn commit_block(
    state: &State,
    block: &BlockToConnect,
    prepared: &PreparedBlock<'_>,
) -> Result<Tip, ChainError> {
    let mut batch = state.store.batch();
    prepared.coins.write_to(&mut batch)?;
    batch
        .put::<Undo>(&block.hash, &prepared.undo)
        .or_storage()?;

    // Held across the write, so no other call sees the store and the index disagree.
    let mut index = state.write_index()?;
    let active_entry = ActiveEntry {
        hash: block.hash,
        time: block.entry.header.time,
        median_time_past: index.next_median_time_past(block.entry.header.time),
    };
    batch
        .put::<Active>(&block.height(), &active_entry)
        .or_storage()?;
    batch
        .put::<Meta>(
            &MetaKey::Tip,
            &TipRecord {
                hash: block.hash,
                height: block.height(),
            },
        )
        .or_storage()?;
    batch.write().or_storage()?;
    index.push_active(active_entry);

    Ok(Tip {
        hash: block.hash,
        height: block.height(),
        chain_work: block.entry.chain_work,
    })
}
