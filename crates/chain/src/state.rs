//! The `chain` store and the genesis written on the first start (`docs/modules/chain/README.md`,
//! "Genesis").

use std::path::Path;
use std::sync::RwLock;

use bitcoin::block::HeaderExt as _;
use bitcoin::constants::genesis_block;
use bitcoin::pow::Work;
use bitcoin::{Block, BlockHeight, BlockMtp, Network};
use interfaces::chain::{ChainError, ChainFailure, HeaderEntry};
use store::{Store, StoreError, Table};

use crate::ChainConfig;
use crate::consensus::Consensus;
use crate::error::Error;
use crate::index::Index;
use crate::tables::{Active, ActiveEntry, Blocks, Coins, Headers, Meta, MetaKey, TipRecord, Undo};

pub struct State {
    pub consensus: Consensus,
    pub store: Store,
    /// Reached only through [`State::with_index`] and [`State::with_index_mut`].
    index: RwLock<Index>,
}

impl State {
    /// Opens the `chain` store under `<dir>/chain/` and loads the index. On the first start, when
    /// there is no tip yet, writes the genesis.
    pub fn open(config: &ChainConfig, network: Network, dir: &Path) -> Result<Self, Error> {
        let consensus = Consensus::new(network)?;
        let tables = [
            Coins::SPEC,
            Undo::SPEC,
            Active::SPEC,
            Meta::SPEC,
            Headers::SPEC,
            Blocks::SPEC,
        ];
        let store = Store::open(&dir.join("chain"), &tables, Some(config.cache_mib))?;
        if store.get::<Meta>(&MetaKey::Tip)?.is_none() {
            write_genesis(&store, network)?;
        }
        let index = RwLock::new(Index::load(&store)?);
        Ok(Self {
            consensus,
            store,
            index,
        })
    }

    /// Runs `f` with the index locked for reading and returns its result. `f` must use only the
    /// index it is given: locking the index again inside it can deadlock.
    pub fn with_index<T>(
        &self,
        f: impl FnOnce(&Index) -> Result<T, ChainError>,
    ) -> Result<T, ChainError> {
        let index = self.index.read().map_err(|_| ChainFailure::Stopped)?;
        f(&index)
    }

    /// As [`State::with_index`], with the index locked for writing. A handler that saves to the
    /// store does it inside `f`, before it updates the index, so no other call sees the two
    /// disagree.
    pub fn with_index_mut<T>(
        &self,
        f: impl FnOnce(&mut Index) -> Result<T, ChainError>,
    ) -> Result<T, ChainError> {
        let mut index = self.index.write().map_err(|_| ChainFailure::Stopped)?;
        f(&mut index)
    }
}

/// One batch, so a crash leaves either no genesis or all of it. The genesis coinbase output is
/// not added to `coins`, as in Bitcoin Core.
fn write_genesis(store: &Store, network: Network) -> Result<(), StoreError> {
    let genesis = genesis_block(network);
    let header = *genesis.header();
    let hash = header.block_hash();
    let height = BlockHeight::ZERO;
    let entry = HeaderEntry {
        header,
        height,
        // Bitcoin Core counts invalid `bits` as zero work; the genesis `bits` are valid.
        chain_work: header.work().unwrap_or(Work::ZERO),
        has_block: true,
    };
    // The median time past of a block with no ancestors is its own time.
    let active = ActiveEntry {
        hash,
        time: header.time,
        median_time_past: BlockMtp::from_u32(header.time.to_u32()),
    };
    let mut batch = store.batch();
    let block = Block::new_unchecked(header, genesis.transactions().to_vec());
    batch.put::<Blocks>(&hash, &block)?;
    batch.put::<Headers>(&hash, &entry)?;
    batch.put::<Active>(&height, &active)?;
    batch.put::<Meta>(&MetaKey::Tip, &TipRecord { hash, height })?;
    batch.write()
}
