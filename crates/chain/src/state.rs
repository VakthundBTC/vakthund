//! The `chain` store and the genesis written on the first start (`docs/modules/chain/README.md`,
//! "Genesis").

use std::path::Path;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use bitcoin::block::HeaderExt as _;
use bitcoin::constants::genesis_block;
use bitcoin::pow::Work;
use bitcoin::{Block, BlockHeight, BlockMtp, Network};
use interfaces::chain::{ChainError, HeaderEntry};
use store::{Store, StoreError, Table};

use crate::ChainConfig;
use crate::consensus::Consensus;
use crate::error::Error;
use crate::index::Index;
use crate::tables::{Active, ActiveEntry, Blocks, Coins, Headers, Meta, MetaKey, TipRecord, Undo};

pub struct State {
    pub consensus: Consensus,
    pub store: Store,
    pub index: RwLock<Index>,
}

impl State {
    /// Opens the `chain` store under `<dir>/chain/` and loads the index. On the first start, when
    /// there is no tip yet, writes the genesis.
    pub fn open(config: &ChainConfig, network: Network, dir: &Path) -> Result<Self, Error> {
        let consensus = Consensus::new(network).ok_or(Error::UnsupportedNetwork(network))?;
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

    pub fn read_index(&self) -> Result<RwLockReadGuard<'_, Index>, ChainError> {
        self.index.read().map_err(|_| ChainError::Stopped)
    }

    pub fn write_index(&self) -> Result<RwLockWriteGuard<'_, Index>, ChainError> {
        self.index.write().map_err(|_| ChainError::Stopped)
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
