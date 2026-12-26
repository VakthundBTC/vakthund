//! Stores (`docs/architecture/storage.md`): each store is a separate RocksDB instance, each table a
//! column family. Modules describe their tables with [`Table`]; this crate does not know their
//! keys and values.

use std::path::Path;

use rocksdb::{
    BlockBasedOptions, Cache, ColumnFamily, ColumnFamilyDescriptor, DB, IteratorMode, Options,
    WriteBatch,
};

/// Files RocksDB keeps open per store. By default it never closes a file, and the blob files of a
/// synced `chain` store are far more than the usual limit of 1024 open files per process.
const MAX_OPEN_FILES: i32 = 512;

/// A table and its tuning (`docs/architecture/storage.md`, "Engine").
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TableSpec {
    pub name: &'static str,
    /// Bits per key of a bloom filter.
    pub bloom_filter: Option<f64>,
    pub blob_files: bool,
    /// The store's shared block cache; `false` caches nothing.
    pub block_cache: bool,
}

pub trait Table {
    const SPEC: TableSpec;
    type Key;
    type Value;

    fn encode_key(key: &Self::Key) -> Vec<u8>;
    fn decode_key(bytes: &[u8]) -> Result<Self::Key, DecodeError>;
    fn encode_value(value: &Self::Value) -> Vec<u8>;
    fn decode_value(bytes: &[u8]) -> Result<Self::Value, DecodeError>;
}

pub type Entry<T> = (<T as Table>::Key, <T as Table>::Value);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct DecodeError(pub String);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Engine(#[from] rocksdb::Error),
    #[error("table {0} was not opened with the store")]
    NoTable(&'static str),
    #[error("cannot decode an entry of table {table}: {error}")]
    Decode {
        table: &'static str,
        error: DecodeError,
    },
}

pub struct Store {
    db: DB,
}

impl Store {
    /// Creates the directory and the tables if missing. The tables share one block cache of
    /// `cache_mib`; `None` keeps the RocksDB default.
    pub fn open(
        path: &Path,
        tables: &[TableSpec],
        cache_mib: Option<u64>,
    ) -> Result<Self, StoreError> {
        let mut options = Options::default();
        options.create_if_missing(true);
        options.create_missing_column_families(true);
        options.set_max_open_files(MAX_OPEN_FILES);
        let cache = cache_mib.map(|mib| {
            let bytes = mib.saturating_mul(1024 * 1024);
            Cache::new_lru_cache(usize::try_from(bytes).unwrap_or(usize::MAX))
        });
        let tables = tables
            .iter()
            .map(|table| ColumnFamilyDescriptor::new(table.name, tuning(table, cache.as_ref())));
        let db = DB::open_cf_descriptors(&options, path, tables)?;
        Ok(Self { db })
    }

    pub fn get<T: Table>(&self, key: &T::Key) -> Result<Option<T::Value>, StoreError> {
        let table = self.table::<T>()?;
        let Some(bytes) = self.db.get_pinned_cf(table, T::encode_key(key))? else {
            return Ok(None);
        };
        let value = T::decode_value(&bytes).map_err(|error| StoreError::Decode {
            table: T::SPEC.name,
            error,
        })?;
        Ok(Some(value))
    }

    pub fn put<T: Table>(&self, key: &T::Key, value: &T::Value) -> Result<(), StoreError> {
        let table = self.table::<T>()?;
        self.db
            .put_cf(table, T::encode_key(key), T::encode_value(value))?;
        Ok(())
    }

    /// Deleting a missing key is not an error.
    pub fn delete<T: Table>(&self, key: &T::Key) -> Result<(), StoreError> {
        let table = self.table::<T>()?;
        self.db.delete_cf(table, T::encode_key(key))?;
        Ok(())
    }

    pub fn batch(&self) -> Batch<'_> {
        Batch {
            store: self,
            batch: WriteBatch::default(),
        }
    }

    pub fn load_all<T: Table>(&self) -> Result<Vec<Entry<T>>, StoreError> {
        let table = self.table::<T>()?;
        self.db
            .iterator_cf(table, IteratorMode::Start)
            .map(|entry| {
                let (key, value) = entry?;
                let decode = |error| StoreError::Decode {
                    table: T::SPEC.name,
                    error,
                };
                let key = T::decode_key(&key).map_err(decode)?;
                let value = T::decode_value(&value).map_err(decode)?;
                Ok((key, value))
            })
            .collect()
    }

    fn table<T: Table>(&self) -> Result<&ColumnFamily, StoreError> {
        self.db
            .cf_handle(T::SPEC.name)
            .ok_or(StoreError::NoTable(T::SPEC.name))
    }
}

/// Puts and deletes on the tables of one store, applied all or nothing by [`Batch::write`].
/// Dropping a batch without writing it writes nothing.
pub struct Batch<'a> {
    store: &'a Store,
    batch: WriteBatch,
}

impl Batch<'_> {
    pub fn put<T: Table>(&mut self, key: &T::Key, value: &T::Value) -> Result<(), StoreError> {
        let table = self.store.table::<T>()?;
        self.batch
            .put_cf(table, T::encode_key(key), T::encode_value(value));
        Ok(())
    }

    /// Deleting a missing key is not an error.
    pub fn delete<T: Table>(&mut self, key: &T::Key) -> Result<(), StoreError> {
        let table = self.store.table::<T>()?;
        self.batch.delete_cf(table, T::encode_key(key));
        Ok(())
    }

    pub fn write(self) -> Result<(), StoreError> {
        self.store.db.write(self.batch)?;
        Ok(())
    }
}

fn tuning(spec: &TableSpec, cache: Option<&Cache>) -> Options {
    let mut table = BlockBasedOptions::default();
    if let Some(bits) = spec.bloom_filter {
        table.set_bloom_filter(bits, false);
    }
    match (spec.block_cache, cache) {
        (true, Some(cache)) => table.set_block_cache(cache),
        (true, None) => {}
        // Without a cache set, RocksDB would create one for the table.
        (false, _) => table.disable_cache(),
    }
    let mut options = Options::default();
    options.set_enable_blob_files(spec.blob_files);
    options.set_block_based_table_factory(&table);
    options
}
