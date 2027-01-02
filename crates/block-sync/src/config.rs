use std::num::{NonZeroU32, NonZeroUsize};

use bitcoin::Network;
use bitcoin::pow::Work;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

/// The `[block-sync]` table of the configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlockSyncConfig {
    pub sync_peer_attempts: NonZeroU32,
    pub blocks_per_request: NonZeroUsize,
    /// `None` takes the network's default: see [`BlockSyncConfig::minimum_chain_work`].
    #[serde(deserialize_with = "deserialize_work")]
    pub minimum_chain_work: Option<Work>,
}

impl Default for BlockSyncConfig {
    fn default() -> Self {
        Self {
            sync_peer_attempts: const { NonZeroU32::new(3).unwrap() },
            blocks_per_request: const { NonZeroUsize::new(16).unwrap() },
            minimum_chain_work: None,
        }
    }
}

impl BlockSyncConfig {
    /// The configured value, or Bitcoin Core v32.1's default for the network.
    pub fn minimum_chain_work(&self, network: Network) -> Work {
        self.minimum_chain_work.unwrap_or_else(|| match network {
            Network::Bitcoin => work(0x145ec036acc5ba740052af1a0),
            Network::Testnet(_) => work(0xe346a558455ade8eca9),
            Network::Signet => work(0x1090e9dc1520),
            Network::Regtest => Work::ZERO,
        })
    }
}

fn work(value: u128) -> Work {
    let mut bytes = [0; 32];
    bytes[16..].copy_from_slice(&value.to_be_bytes());
    Work::from_be_bytes(bytes)
}

/// A `0x`-prefixed hex string.
fn deserialize_work<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Work>, D::Error> {
    let hex = String::deserialize(deserializer)?;
    Work::from_hex(&hex).map(Some).map_err(D::Error::custom)
}
