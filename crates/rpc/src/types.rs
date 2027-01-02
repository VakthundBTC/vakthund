//! Shared wire types and method names for JSON-RPC 2.0 server and clients (CLI / tests).

use std::net::SocketAddr;

use bitcoin::encoding::encode_to_vec;
use bitcoin::pow::Work;
use bitcoin::{Block, Network};
use interfaces::block_sync::{SyncMode, SyncStatus};
use interfaces::chain::{Coin, HeaderEntry, Tip};
use interfaces::net::{Peer, PeerFeatures, PeerState};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::RpcError;

pub const JSONRPC_VERSION: &str = "2.0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl JsonRpcResponse {
    pub fn success(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn error(id: Value, error: RpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// Canonical JSON-RPC method names shared between server dispatch and clients.
pub mod methods {
    pub const GET_STATUS: &str = "get_status";
    pub const STOP: &str = "stop";
    pub const GET_TIP: &str = "get_tip";
    pub const GET_HEADER: &str = "get_header";
    pub const GET_HEADER_AT: &str = "get_header_at";
    pub const GET_BLOCK: &str = "get_block";
    pub const GET_COIN: &str = "get_coin";
    pub const GET_PEERS: &str = "get_peers";
    pub const GET_PEER: &str = "get_peer";
    pub const ADD_PEER: &str = "add_peer";
    pub const REMOVE_PEER: &str = "remove_peer";
    pub const CONNECT_PEER: &str = "connect_peer";
    pub const DISCONNECT_PEER: &str = "disconnect_peer";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncModeInfo {
    Ibd,
    Standard,
    Reorg,
}

impl From<SyncMode> for SyncModeInfo {
    fn from(mode: SyncMode) -> Self {
        match mode {
            SyncMode::Ibd => Self::Ibd,
            SyncMode::Standard => Self::Standard,
            SyncMode::Reorg => Self::Reorg,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatusInfo {
    pub mode: SyncModeInfo,
    pub state: String,
}

impl From<SyncStatus> for SyncStatusInfo {
    fn from(status: SyncStatus) -> Self {
        Self {
            mode: status.mode.into(),
            state: status.state.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetStatusResult {
    pub network: String,
    pub sync: Option<SyncStatusInfo>,
}

impl GetStatusResult {
    pub fn new(network: Network, sync: Option<SyncStatus>) -> Self {
        Self {
            network: network.to_core_arg().to_owned(),
            sync: sync.map(SyncStatusInfo::from),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetTipResult {
    pub hash: String,
    pub height: u32,
    pub chain_work: String,
}

impl From<Tip> for GetTipResult {
    fn from(tip: Tip) -> Self {
        Self {
            hash: tip.hash.to_string(),
            height: tip.height.to_u32(),
            chain_work: encode_work(tip.chain_work),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetHeaderResult {
    pub hash: String,
    pub height: u32,
    pub chain_work: String,
    pub has_block: bool,
    pub version: i32,
    pub prev_blockhash: String,
    pub merkle_root: String,
    pub time: u32,
    pub bits: String,
    pub nonce: u32,
}

pub type GetHeaderAtResult = GetHeaderResult;

impl From<HeaderEntry> for GetHeaderResult {
    fn from(entry: HeaderEntry) -> Self {
        let header = entry.header;
        Self {
            hash: header.block_hash().to_string(),
            height: entry.height.to_u32(),
            chain_work: encode_work(entry.chain_work),
            has_block: entry.has_block,
            version: header.version.to_consensus(),
            prev_blockhash: header.prev_blockhash.to_string(),
            merkle_root: header.merkle_root.to_string(),
            time: header.time.to_u32(),
            bits: format!("{:08x}", header.bits.to_consensus_u32()),
            nonce: header.nonce,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetBlockResult {
    pub hash: String,
    pub version: i32,
    pub prev_blockhash: String,
    pub merkle_root: String,
    pub time: u32,
    pub bits: String,
    pub nonce: u32,
    pub tx_count: usize,
    pub txids: Vec<String>,
    pub hex: String,
}

impl From<Block> for GetBlockResult {
    fn from(block: Block) -> Self {
        let hex = encode_hex(&encode_to_vec(&block));
        let (header, transactions) = block.as_parts();
        let txids = transactions
            .iter()
            .map(|tx| tx.compute_txid().to_string())
            .collect();
        Self {
            hash: header.block_hash().to_string(),
            version: header.version.to_consensus(),
            prev_blockhash: header.prev_blockhash.to_string(),
            merkle_root: header.merkle_root.to_string(),
            time: header.time.to_u32(),
            bits: format!("{:08x}", header.bits.to_consensus_u32()),
            nonce: header.nonce,
            tx_count: transactions.len(),
            txids,
            hex,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetCoinResult {
    pub value_sat: u64,
    pub script_pubkey_hex: String,
    pub height: u32,
    pub is_coinbase: bool,
}

impl From<Coin> for GetCoinResult {
    fn from(coin: Coin) -> Self {
        Self {
            value_sat: coin.output.amount.to_sat(),
            script_pubkey_hex: encode_hex(coin.output.script_pubkey.as_bytes()),
            height: coin.height.to_u32(),
            is_coinbase: coin.is_coinbase,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerStateInfo {
    Known,
    Connecting,
    Connected,
}

impl From<PeerState> for PeerStateInfo {
    fn from(state: PeerState) -> Self {
        match state {
            PeerState::Known => Self::Known,
            PeerState::Connecting => Self::Connecting,
            PeerState::Connected => Self::Connected,
        }
    }
}

impl From<PeerStateInfo> for PeerState {
    fn from(state: PeerStateInfo) -> Self {
        match state {
            PeerStateInfo::Known => Self::Known,
            PeerStateInfo::Connecting => Self::Connecting,
            PeerStateInfo::Connected => Self::Connected,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFeaturesInfo {
    pub services: u64,
    pub version: u32,
    pub user_agent: String,
}

impl From<PeerFeatures> for PeerFeaturesInfo {
    fn from(features: PeerFeatures) -> Self {
        Self {
            services: features.services.to_u64(),
            version: features.version,
            user_agent: features.user_agent,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetPeerResult {
    pub id: String,
    pub address: SocketAddr,
    pub keep_connected: bool,
    pub state: PeerStateInfo,
    pub features: Option<PeerFeaturesInfo>,
}

pub type GetPeersResult = Vec<GetPeerResult>;

impl From<Peer> for GetPeerResult {
    fn from(peer: Peer) -> Self {
        Self {
            id: peer.id.to_string(),
            address: peer.address,
            keep_connected: peer.keep_connected,
            state: peer.state.into(),
            features: peer.features.map(PeerFeaturesInfo::from),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetHeaderParams {
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetHeaderAtParams {
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetBlockParams {
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetCoinParams {
    pub txid: String,
    pub vout: u32,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetPeersParams {
    #[serde(default)]
    pub state: Option<PeerStateInfo>,
    #[serde(default)]
    pub required_features: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerIdParams {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddPeerParams {
    pub address: SocketAddr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddPeerResult {
    pub id: String,
}

fn encode_work(work: Work) -> String {
    encode_hex(&work.to_be_bytes())
}

/// Runs on the async thread, for blocks of up to 4 MB: a table is about 10 times faster than
/// `write!`.
fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
        hex.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    hex
}
