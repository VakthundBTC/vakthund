use serde::Deserialize;

/// The `[chain]` table of the configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChainConfig {
    /// RocksDB block cache of the `chain` store.
    pub cache_mib: u64,
}

impl Default for ChainConfig {
    fn default() -> Self {
        Self { cache_mib: 768 }
    }
}
