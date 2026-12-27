use bitcoin::{BlockHeight, OutPoint};
use interfaces::chain::{ChainError, Tip};

use crate::handlers::{StorageResultExt as _, read};
use crate::state::State;
use crate::tables::{Active, Coins, Meta, MetaKey, TipRecord, Undo};

/// `docs/architecture/storage.md`, "Disconnecting the tip block".
pub fn disconnect_tip(state: &State) -> Result<Tip, ChainError> {
    // Only `connect_block` and `disconnect_tip` change the active chain, and the caller never
    // overlaps them, so the tip read here stays the tip until the whole write.
    let tip = read::tip(state)?;

    if tip.height == BlockHeight::ZERO {
        return Err(ChainError::TipIsGenesis);
    }

    let block = read::block(state, tip.hash)?
        .ok_or_else(|| ChainError::storage("the tip block is not stored"))?;

    let mut spent = read::undo(state, tip.hash)?
        .ok_or_else(|| ChainError::storage("the tip block has no undo entry"))?;

    let mut batch = state.store.batch();

    // Batch operations apply in order, so an output created and spent in this block is
    // restored by its spender first and then removed by its creator.
    for tx in block.as_parts().1.iter().rev() {
        let txid = tx.compute_txid();

        for (vout, _) in (0u32..).zip(&tx.outputs) {
            batch
                .delete::<Coins>(&OutPoint { txid, vout })
                .or_storage_err()?;
        }

        if tx.is_coinbase() {
            continue;
        }

        for input in tx.inputs.iter().rev() {
            let coin = spent
                .pop()
                .ok_or_else(|| ChainError::storage("the undo entry has fewer coins than inputs"))?;

            batch
                .put::<Coins>(&input.previous_output, &coin)
                .or_storage_err()?;
        }
    }

    if !spent.is_empty() {
        return Err(ChainError::storage(
            "the undo entry has more coins than inputs",
        ));
    }

    let parent = TipRecord {
        hash: block.as_parts().0.prev_blockhash,
        height: BlockHeight::from_u32(tip.height.to_u32() - 1),
    };

    batch.delete::<Undo>(&tip.hash).or_storage_err()?;
    batch.delete::<Active>(&tip.height).or_storage_err()?;
    batch.put::<Meta>(&MetaKey::Tip, &parent).or_storage_err()?;

    // Held across the write, so no other call sees the store and the index disagree.
    let mut index = state.write_index()?;
    batch.write().or_storage_err()?;
    index.pop_active();
    index
        .tip()
        .ok_or_else(|| ChainError::storage("the index has no tip"))
}
