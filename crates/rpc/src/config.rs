//! Configuration for the `[rpc]` table in `config.toml`.

use std::net::SocketAddr;
use std::num::NonZeroU32;

use bitcoin::{Network, TestnetVersion};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RpcConfig {
    /// Whether to start the optional TCP server (the local Unix socket is always on).
    pub enabled: bool,
    /// Listen address; defaults to `127.0.0.1` with the network's standard RPC port when omitted.
    pub bind: Option<SocketAddr>,
    /// Requests handled at once, counted separately for each socket, so that stuck clients of one
    /// cannot block the other.
    pub max_requests: NonZeroU32,
}

impl Default for RpcConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: None,
            max_requests: const { NonZeroU32::new(100).unwrap() },
        }
    }
}

impl RpcConfig {
    pub fn bind_addr(&self, network: Network) -> SocketAddr {
        self.bind.unwrap_or_else(|| {
            let port = match network {
                Network::Bitcoin => 8332,
                Network::Testnet(TestnetVersion::V4) => 48332,
                Network::Regtest => 18443,
                _ => 8332,
            };
            SocketAddr::from(([127, 0, 0, 1], port))
        })
    }
}
