use bitcoin::{BlockHeight, OutPoint};
use interfaces::chain::{ChainError, Tip};

use crate::handlers::StorageResultExt as _;
use crate::requests::DisconnectTipRequest;
use crate::state::State;
use crate::tables::{Active, Blocks, Coins, Meta, MetaKey, TipRecord, Undo};

/// `docs/architecture/storage.md`, "Disconnecting the tip block".
pub fn disconnect_tip(state: &State, _: DisconnectTipRequest) -> Result<Tip, ChainError> {
    // Only `connect_block` and `disconnect_tip` change the active chain, and they run one at a
    // time, so the tip read here stays the tip until the write.
    let (tip, parent_hash) = {
        let index = state.read_index()?;
        let tip = index
            .tip()
            .ok_or_else(|| ChainError::Storage("the index has no tip".into()))?;
        let entry = index
            .header(&tip.hash)
            .ok_or_else(|| ChainError::Storage("the tip has no header entry".into()))?;
        (tip, entry.header.prev_blockhash)
    };
    if tip.height == BlockHeight::ZERO {
        return Err(ChainError::TipIsGenesis);
    }
    let block = state
        .store
        .get::<Blocks>(&tip.hash)
        .or_storage()?
        .ok_or_else(|| ChainError::Storage("the tip block is not stored".into()))?;
    let mut spent = state
        .store
        .get::<Undo>(&tip.hash)
        .or_storage()?
        .ok_or_else(|| ChainError::Storage("the tip block has no undo entry".into()))?;
    let mut batch = state.store.batch();
    // Batch operations apply in order, so an output created and spent in this block is
    // restored by its spender first and then removed by its creator.
    for tx in block.as_parts().1.iter().rev() {
        let txid = tx.compute_txid();
        for (vout, _) in (0u32..).zip(&tx.outputs) {
            batch
                .delete::<Coins>(&OutPoint { txid, vout })
                .or_storage()?;
        }
        if tx.is_coinbase() {
            continue;
        }
        for input in tx.inputs.iter().rev() {
            let coin = spent.pop().ok_or_else(|| {
                ChainError::Storage("the undo entry has fewer coins than inputs".into())
            })?;
            batch
                .put::<Coins>(&input.previous_output, &coin)
                .or_storage()?;
        }
    }
    if !spent.is_empty() {
        return Err(ChainError::Storage(
            "the undo entry has more coins than inputs".into(),
        ));
    }
    let parent = TipRecord {
        hash: parent_hash,
        height: BlockHeight::from_u32(tip.height.to_u32() - 1),
    };
    batch.delete::<Undo>(&tip.hash).or_storage()?;
    batch.delete::<Active>(&tip.height).or_storage()?;
    batch.put::<Meta>(&MetaKey::Tip, &parent).or_storage()?;
    // Held across the write, so no other call sees the store and the index disagree.
    let mut index = state.write_index()?;
    batch.write().or_storage()?;
    index.pop_active();
    index
        .tip()
        .ok_or_else(|| ChainError::Storage("the index has no tip".into()))
}
