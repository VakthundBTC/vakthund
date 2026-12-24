//! Configuration for the `[rpc]` table in `config.toml`.

use std::net::SocketAddr;

use bitcoin::{Network, TestnetVersion};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RpcConfig {
    pub enabled: bool,
    /// Listen address; defaults to `127.0.0.1` with the network's standard RPC port when omitted.
    pub bind: Option<SocketAddr>,
}

impl Default for RpcConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bind: None,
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
