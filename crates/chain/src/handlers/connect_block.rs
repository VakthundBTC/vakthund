//! `connect_block` (`docs/modules/chain/README.md`, "Blocks"): load the candidate block, run
//! contextual and UTXO checks without writing, verify all input scripts via `bitcoinkernel`, then
//! commit the net changes in one batch.

use std::collections::HashMap;
use std::ops::Range;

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
use interfaces::chain::{ChainError, ChainFailure, Coin, HeaderEntry, Tip};
use rayon::prelude::*;
use store::Batch;

use crate::consensus::{BIP30_REACTIVATION_HEIGHT, COINBASE_MATURITY, MAX_SCRIPT_SIZE};
use crate::handlers::{StorageResultExt as _, read};
use crate::state::State;
use crate::tables::{Active, ActiveEntry, Coins, Meta, MetaKey, TipRecord, Undo};

/// The script checks of a large transaction are split into tasks of at least this many inputs.
const MIN_INPUTS_PER_TASK: usize = 16;
/// The coins of a block are read in tasks of at least this many.
const MIN_COINS_PER_TASK: usize = 32;

/// `docs/modules/chain/README.md`, "Blocks" (`connect_block`).
pub fn connect_block(state: &State, hash: BlockHash) -> Result<Tip, ChainError> {
    let block = BlockToConnect::load(state, hash)?;
    let prepared = BlockValidationContext::new(state, &block)?.validate()?;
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
        // Only `connect_block` and `disconnect_tip` mutate the active chain, and the caller never
        // overlaps them, so the tip and parent MTP read here stay valid until commit.
        let entry = read::header(state, hash)?.ok_or(ChainError::UnknownHeader)?;
        if !entry.has_block {
            return Err(ChainError::NoBlock);
        }

        let tip = read::tip(state)?;
        if entry.header.prev_blockhash != tip.hash {
            return Err(ChainError::NotSequential);
        }

        let block = read::block(state, hash)?
            .ok_or_else(|| ChainError::storage("header has_block is true but block is missing"))?;
        if block.block_hash() != hash {
            return Err(ChainError::storage("stored block hash does not match key"));
        }

        let height = entry.height;

        Ok(Self {
            hash,
            entry,
            block,
            parent_mtp: read::active_entry(state, tip.height)?
                .ok_or_else(|| ChainError::storage("the tip has no active entry"))?
                .median_time_past,
            enforce_bip30: enforce_bip30(state, height, hash)?,
            script_flags: state.consensus.script_flags(height, hash),
        })
    }

    fn height(&self) -> BlockHeight {
        self.entry.height
    }

    fn transactions(&self) -> &[Transaction] {
        self.block.as_parts().1
    }
}

fn enforce_bip30(state: &State, height: BlockHeight, hash: BlockHash) -> Result<bool, ChainError> {
    if state.consensus.is_bip30_exception(height, hash) {
        return Ok(false);
    }

    if height >= BIP30_REACTIVATION_HEIGHT {
        return Ok(true);
    }
    // Core skips BIP30 only when the BIP34 activation block is an active ancestor (so
    // `height > bip34_height` on mainnet). Testnet4 and regtest have no BIP34 hash and
    // always enforce BIP30.

    let Some(bip34_hash) = state.consensus.bip34_hash else {
        return Ok(true);
    };

    Ok(!read::is_active(
        state,
        bip34_hash,
        state.consensus.params.bip34_height,
    )?)
}

enum CoinChange {
    Created(Coin),
    /// Masks a stored coin until commit.
    Spent,
}

/// The coins a block can spend during its validation, and its changes to the `coins` table.
struct CoinsView {
    /// The coins of the block's inputs that were in the store before the block.
    stored: HashMap<OutPoint, Coin>,
    changes: HashMap<OutPoint, CoinChange>,
}

impl CoinsView {
    /// Reads the coins of all inputs on rayon's global thread pool. The store does not change until
    /// the block is committed, so reading them before the checks gives the same coins. A coin that
    /// is not stored is left out: the block creates it, or it is missing or already spent.
    fn load(state: &State, transactions: &[Transaction]) -> Result<Self, ChainError> {
        let outpoints: Vec<OutPoint> = transactions
            .iter()
            .flat_map(|tx| tx.inputs.iter().map(|input| input.previous_output))
            .collect();

        let stored = outpoints
            .par_iter()
            .with_min_len(MIN_COINS_PER_TASK)
            .filter_map(|&outpoint| match read::coin(state, outpoint) {
                Ok(coin) => coin.map(|coin| Ok((outpoint, coin))),
                Err(error) => Some(Err(error)),
            })
            .collect::<Result<_, _>>()?;

        Ok(Self {
            stored,
            changes: HashMap::new(),
        })
    }

    /// The changes of this block win over the stored coins.
    fn get(&self, outpoint: &OutPoint) -> Option<&Coin> {
        match self.changes.get(outpoint) {
            Some(CoinChange::Created(coin)) => Some(coin),
            Some(CoinChange::Spent) => None,
            None => self.stored.get(outpoint),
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
                CoinChange::Created(coin) => batch.put::<Coins>(outpoint, coin).or_storage_err()?,
                CoinChange::Spent => batch.delete::<Coins>(outpoint).or_storage_err()?,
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

struct PreparedBlock {
    coins: CoinsView,
    undo: Vec<Coin>,
    script_jobs: Vec<ScriptJob>,
}

/// Validates contextual rules, BIP30, the UTXO graph, BIP68, sigops and coinbase reward, building
/// the `CoinsView`, `undo` log and `ScriptJob` list without mutating storage.
struct BlockValidationContext<'a> {
    state: &'a State,
    block: &'a BlockToConnect,
    coins: CoinsView,
    undo: Vec<Coin>,
    script_jobs: Vec<ScriptJob>,
    total_sigop_cost: usize,
    total_fees: Amount,
    count_p2sh_and_witness: bool,
}

impl<'a> BlockValidationContext<'a> {
    fn new(state: &'a State, block: &'a BlockToConnect) -> Result<Self, ChainError> {
        let has_p2sh = (block.script_flags & bitcoinkernel::VERIFY_P2SH) != 0;
        let has_witness = (block.script_flags & bitcoinkernel::VERIFY_WITNESS) != 0;
        if has_p2sh ^ has_witness {
            return Err(ChainError::Fatal(ChainFailure::Kernel(
                "P2SH and WITNESS flags differ".into(),
            )));
        }

        let non_coinbase = block.transactions().get(1..).unwrap_or_default();

        Ok(Self {
            state,
            block,
            coins: CoinsView::load(state, non_coinbase)?,
            undo: Vec::new(),
            script_jobs: Vec::with_capacity(non_coinbase.len()),
            total_sigop_cost: 0,
            total_fees: Amount::ZERO,
            count_p2sh_and_witness: has_p2sh && has_witness,
        })
    }

    /// Runs contextual and UTXO checks in Bitcoin Core's order (`ContextualCheckBlock`, then
    /// `ConnectBlock` up to script verification).
    fn validate(mut self) -> Result<PreparedBlock, ChainError> {
        let transactions = self.block.transactions();
        let Some((coinbase, non_coinbase)) = transactions.split_first() else {
            return Err(ChainError::storage("stored block has no transactions"));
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
                let exists = read::coin(self.state, OutPoint { txid, vout })?.is_some();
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
        self.check_tx_sigops(tx, &spent_coins)?;
        self.record_transaction(tx_index, tx, txid, spent_coins);
        Ok(())
    }

    /// The coins the inputs spend: from earlier blocks or earlier transactions of this block.
    /// Duplicate inputs within a transaction were already rejected by `store_block`.
    fn resolve_inputs(&self, tx: &Transaction) -> Result<Vec<Coin>, ChainError> {
        let mut spent_coins = Vec::with_capacity(tx.inputs.len());
        for input in &tx.inputs {
            let coin = self
                .coins
                .get(&input.previous_output)
                .ok_or_else(|| ChainError::consensus("bad-txns-inputs-missingorspent"))?;
            spent_coins.push(coin.clone());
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
                .ok_or_else(|| ChainError::storage("spent coin height exceeds candidate height"))?;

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
                    // For a same-block coin (`coin.height == height`), `height - 1` is the tip,
                    // whose active entry holds `parent_mtp`.
                    let prev_height = BlockHeight::from_u32(coin.height.to_u32().saturating_sub(1));
                    let prev_mtp = read::active_entry(self.state, prev_height)?
                        .ok_or_else(|| ChainError::storage("missing active entry for spent coin"))?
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

    fn check_tx_sigops(
        &mut self,
        tx: &Transaction,
        spent_coins: &[Coin],
    ) -> Result<(), ChainError> {
        let cost = self.tx_sigops(tx, spent_coins);
        self.add_sigops(cost)
    }

    fn tx_sigops(&self, tx: &Transaction, spent_coins: &[Coin]) -> usize {
        if !self.count_p2sh_and_witness {
            return tx.total_sigop_cost(|_| None);
        }

        if tx.inputs.len() <= 16 {
            return tx.total_sigop_cost(|outpoint| {
                tx.inputs
                    .iter()
                    .zip(spent_coins)
                    .find(|(input, _)| &input.previous_output == outpoint)
                    .map(|(_, coin)| coin.output.clone())
            });
        }

        let prevouts: HashMap<OutPoint, &TxOut> = tx
            .inputs
            .iter()
            .zip(spent_coins)
            .map(|(input, coin)| (input.previous_output, &coin.output))
            .collect();

        tx.total_sigop_cost(|outpoint| prevouts.get(outpoint).copied().cloned())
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

/// Verifies the scripts of every non-coinbase transaction via `bitcoinkernel` on rayon's global
/// thread pool. Stops at the first failure.
fn verify_block_scripts(
    block: &BlockToConnect,
    prepared: &PreparedBlock,
) -> Result<(), ChainError> {
    let transactions = block.transactions();
    let undo = &prepared.undo;

    prepared.script_jobs.par_iter().try_for_each(|job| {
        verify_transaction_scripts(
            &transactions[job.tx_index],
            &undo[job.spent_coins.clone()],
            block.script_flags,
        )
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
        .map_err(|error| ChainFailure::Kernel(error.to_string()))?;

    // Taproot verification requires every prevout in transaction input order.
    let mut prevouts = Vec::with_capacity(spent_coins.len());
    let mut kernel_outputs = Vec::with_capacity(spent_coins.len());
    for coin in spent_coins {
        let script = bitcoinkernel::ScriptPubkey::new(coin.output.script_pubkey.as_bytes())
            .map_err(|error| ChainFailure::Kernel(error.to_string()))?;

        let amount = i64::try_from(coin.output.amount.to_sat())
            .map_err(|error| ChainFailure::Kernel(error.to_string()))?;

        kernel_outputs.push(bitcoinkernel::TxOut::new(&script, amount));
        prevouts.push((script, amount));
    }

    let precomputed = bitcoinkernel::PrecomputedTransactionData::new(&kernel_tx, &kernel_outputs)
        .map_err(|error| ChainFailure::Kernel(error.to_string()))?;

    prevouts
        .par_iter()
        .enumerate()
        .with_min_len(MIN_INPUTS_PER_TASK)
        .try_for_each(|(input_index, (script, amount))| {
            match bitcoinkernel::verify(
                script,
                Some(*amount),
                &kernel_tx,
                input_index,
                Some(flags),
                &precomputed,
            ) {
                Ok(()) => Ok(()),
                Err(KernelError::ScriptVerify(ScriptVerifyError::Invalid)) => {
                    Err(ChainError::consensus("block-script-verify-flag-failed"))
                }
                Err(error) => Err(ChainFailure::Kernel(error.to_string()).into()),
            }
        })
}

/// Applies the net UTXO diff, undo, active entry and tip move in one batch, then updates the
/// in-memory index (`docs/architecture/storage.md`, "Connecting a block to the tip block").
fn commit_block(
    state: &State,
    block: &BlockToConnect,
    prepared: &PreparedBlock,
) -> Result<Tip, ChainError> {
    let mut batch = state.store.batch();
    prepared.coins.write_to(&mut batch)?;
    batch
        .put::<Undo>(&block.hash, &prepared.undo)
        .or_storage_err()?;

    let tip = TipRecord {
        hash: block.hash,
        height: block.height(),
    };
    batch.put::<Meta>(&MetaKey::Tip, &tip).or_storage_err()?;

    state.with_index_mut(|index| {
        let active_entry = ActiveEntry {
            hash: block.hash,
            time: block.entry.header.time,
            median_time_past: index.next_median_time_past(block.entry.header.time),
        };
        batch
            .put::<Active>(&block.height(), &active_entry)
            .or_storage_err()?;
        batch.write().or_storage_err()?;
        index.push_active(active_entry);
        Ok(())
    })?;

    Ok(Tip {
        hash: block.hash,
        height: block.height(),
        chain_work: block.entry.chain_work,
    })
}
