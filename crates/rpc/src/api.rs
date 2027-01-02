//! Every RPC call: the [`Api`] trait, from which `jsonrpsee` generates the server's dispatch and
//! the client, and its implementation by the node ([`RpcService`]).

use std::net::SocketAddr;
use std::str::FromStr;

use bitcoin::{BlockHash, BlockHeight, Network, OutPoint, Txid};
use bitcoin_p2p_messages::ServiceFlags;
use interfaces::block_sync::BlockSync;
use interfaces::chain::Chain;
use interfaces::net::{Net, PeerId};
use jsonrpsee::core::async_trait;
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::server::Methods;
use tokio_util::sync::CancellationToken;

use crate::error::RpcError;
use crate::types::{
    AddPeerResult, GetBlockResult, GetCoinResult, GetHeaderResult, GetPeerResult, GetStatusResult,
    GetTipResult, PeerStateInfo,
};

#[rpc(server, client)]
pub trait Api {
    #[method(name = "get_status")]
    async fn get_status(&self) -> Result<GetStatusResult, RpcError>;

    #[method(name = "stop")]
    async fn stop(&self) -> Result<(), RpcError>;

    #[method(name = "get_tip")]
    async fn get_tip(&self) -> Result<GetTipResult, RpcError>;

    #[method(name = "get_header", param_kind = map)]
    async fn get_header(&self, hash: String) -> Result<Option<GetHeaderResult>, RpcError>;

    #[method(name = "get_header_at", param_kind = map)]
    async fn get_header_at(&self, height: u32) -> Result<Option<GetHeaderResult>, RpcError>;

    #[method(name = "get_block", param_kind = map)]
    async fn get_block(&self, hash: String) -> Result<Option<GetBlockResult>, RpcError>;

    #[method(name = "get_coin", param_kind = map)]
    async fn get_coin(&self, txid: String, vout: u32) -> Result<Option<GetCoinResult>, RpcError>;

    #[method(name = "get_peers", param_kind = map)]
    async fn get_peers(
        &self,
        state: Option<PeerStateInfo>,
        required_features: Option<u64>,
    ) -> Result<Vec<GetPeerResult>, RpcError>;

    #[method(name = "get_peer", param_kind = map)]
    async fn get_peer(&self, id: String) -> Result<Option<GetPeerResult>, RpcError>;

    #[method(name = "add_peer", param_kind = map)]
    async fn add_peer(&self, address: SocketAddr) -> Result<AddPeerResult, RpcError>;

    #[method(name = "remove_peer", param_kind = map)]
    async fn remove_peer(&self, id: String) -> Result<(), RpcError>;

    #[method(name = "connect_peer", param_kind = map)]
    async fn connect_peer(&self, id: String) -> Result<(), RpcError>;

    #[method(name = "disconnect_peer", param_kind = map)]
    async fn disconnect_peer(&self, id: String) -> Result<(), RpcError>;
}

/// Implements every RPC call against the running `net`, `chain`, and `block-sync` modules.
pub struct RpcService<N, C, B> {
    network: Network,
    net: N,
    chain: C,
    block_sync: B,
    node_shutdown: CancellationToken,
}

impl<N, C, B> RpcService<N, C, B> {
    pub fn new(
        network: Network,
        net: N,
        chain: C,
        block_sync: B,
        node_shutdown: CancellationToken,
    ) -> Self {
        Self {
            network,
            net,
            chain,
            block_sync,
            node_shutdown,
        }
    }
}

impl<N: Net + 'static, C: Chain + 'static, B: BlockSync + 'static> RpcService<N, C, B> {
    /// The calls by method name, for the servers.
    pub fn into_methods(self) -> Methods {
        self.into_rpc().into()
    }
}

#[async_trait]
impl<N, C, B> ApiServer for RpcService<N, C, B>
where
    N: Net + 'static,
    C: Chain + 'static,
    B: BlockSync + 'static,
{
    async fn get_status(&self) -> Result<GetStatusResult, RpcError> {
        Ok(GetStatusResult::new(self.network, self.block_sync.status()))
    }

    async fn stop(&self) -> Result<(), RpcError> {
        self.node_shutdown.cancel();
        Ok(())
    }

    async fn get_tip(&self) -> Result<GetTipResult, RpcError> {
        Ok(self.chain.tip().await?.into())
    }

    async fn get_header(&self, hash: String) -> Result<Option<GetHeaderResult>, RpcError> {
        let entry = self.chain.header(parse_block_hash(&hash)?).await?;
        Ok(entry.map(GetHeaderResult::from))
    }

    async fn get_header_at(&self, height: u32) -> Result<Option<GetHeaderResult>, RpcError> {
        let entry = self.chain.header_at(BlockHeight::from_u32(height)).await?;
        Ok(entry.map(GetHeaderResult::from))
    }

    async fn get_block(&self, hash: String) -> Result<Option<GetBlockResult>, RpcError> {
        let block = self.chain.block(parse_block_hash(&hash)?).await?;
        Ok(block.map(GetBlockResult::from))
    }

    async fn get_coin(&self, txid: String, vout: u32) -> Result<Option<GetCoinResult>, RpcError> {
        let txid = parse_txid(&txid)?;
        let coin = self.chain.coin(OutPoint { txid, vout }).await?;
        Ok(coin.map(GetCoinResult::from))
    }

    async fn get_peers(
        &self,
        state: Option<PeerStateInfo>,
        required_features: Option<u64>,
    ) -> Result<Vec<GetPeerResult>, RpcError> {
        let features = required_features.map(ServiceFlags::from);
        let peers = self.net.get_peers(state.map(Into::into), features).await?;
        Ok(peers.into_iter().map(GetPeerResult::from).collect())
    }

    async fn get_peer(&self, id: String) -> Result<Option<GetPeerResult>, RpcError> {
        let peer = self.net.get_peer(parse_peer_id(&id)?).await?;
        Ok(peer.map(GetPeerResult::from))
    }

    async fn add_peer(&self, address: SocketAddr) -> Result<AddPeerResult, RpcError> {
        let id = self.net.add_peer(address).await?.to_string();
        Ok(AddPeerResult { id })
    }

    async fn remove_peer(&self, id: String) -> Result<(), RpcError> {
        Ok(self.net.remove_peer(parse_peer_id(&id)?).await?)
    }

    async fn connect_peer(&self, id: String) -> Result<(), RpcError> {
        Ok(self.net.connect(parse_peer_id(&id)?).await?)
    }

    async fn disconnect_peer(&self, id: String) -> Result<(), RpcError> {
        Ok(self.net.disconnect(parse_peer_id(&id)?).await?)
    }
}

fn parse_block_hash(text: &str) -> Result<BlockHash, RpcError> {
    BlockHash::from_str(text).map_err(|error| RpcError::invalid_params(error.to_string()))
}

fn parse_txid(text: &str) -> Result<Txid, RpcError> {
    Txid::from_str(text).map_err(|error| RpcError::invalid_params(error.to_string()))
}

fn parse_peer_id(text: &str) -> Result<PeerId, RpcError> {
    PeerId::from_str(text).map_err(|error| RpcError::invalid_params(error.to_string()))
}
