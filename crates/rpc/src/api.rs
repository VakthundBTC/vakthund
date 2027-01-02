//! Node-side implementation of every RPC call ([`RpcService`]) and JSON-RPC 2.0 dispatch.

use std::str::FromStr;

use bitcoin::{BlockHash, BlockHeight, Network, OutPoint, Txid};
use bitcoin_p2p_messages::ServiceFlags;
use interfaces::block_sync::BlockSync;
use interfaces::chain::Chain;
use interfaces::net::{Net, PeerId};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::RpcError;
use crate::types::{
    AddPeerParams, AddPeerResult, GetBlockParams, GetBlockResult, GetCoinParams, GetCoinResult,
    GetHeaderAtParams, GetHeaderAtResult, GetHeaderParams, GetHeaderResult, GetPeerResult,
    GetPeersParams, GetPeersResult, GetStatusResult, GetTipResult, JSONRPC_VERSION, JsonRpcRequest,
    JsonRpcResponse, PeerIdParams, methods,
};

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

impl<N: Net, C: Chain, B: BlockSync> RpcService<N, C, B> {
    /// Parses a JSON-RPC 2.0 payload and dispatches it to the matching RPC method. `None` for a
    /// notification, a request without an `id`: it is executed, but MUST NOT be answered.
    pub async fn handle_command(&self, body: &[u8]) -> Option<JsonRpcResponse> {
        let value: Value = match serde_json::from_slice(body) {
            Ok(value) => value,
            Err(error) => {
                return Some(JsonRpcResponse::error(
                    Value::Null,
                    RpcError::parse_error(error.to_string()),
                ));
            }
        };
        // Serde would also read a request from an array of its fields.
        if !value.is_object() {
            return Some(JsonRpcResponse::error(
                Value::Null,
                RpcError::invalid_request(
                    "a request must be a JSON object; batches are not supported",
                ),
            ));
        }
        let id = value.get("id").cloned();
        let request: JsonRpcRequest = match serde_json::from_value(value) {
            Ok(request) => request,
            Err(error) => {
                return Some(JsonRpcResponse::error(
                    id.unwrap_or(Value::Null),
                    RpcError::invalid_request(error.to_string()),
                ));
            }
        };
        let reply = self.dispatch(request).await;
        id.is_some().then_some(reply)
    }

    /// Dispatches a parsed JSON-RPC 2.0 request to the matching RPC method.
    pub async fn dispatch(&self, request: JsonRpcRequest) -> JsonRpcResponse {
        let id = request.id;
        if request.jsonrpc != JSONRPC_VERSION {
            return JsonRpcResponse::error(
                id,
                RpcError::invalid_request("jsonrpc must be \"2.0\"".to_owned()),
            );
        }
        match self.call(&request.method, request.params).await {
            Ok(value) => JsonRpcResponse::success(id, value),
            Err(error) => JsonRpcResponse::error(id, error),
        }
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            methods::GET_STATUS => {
                expect_no_params(params)?;
                to_value(self.get_status().await?)
            }
            methods::STOP => {
                expect_no_params(params)?;
                self.stop().await?;
                Ok(Value::Null)
            }
            methods::GET_TIP => {
                expect_no_params(params)?;
                to_value(self.get_tip().await?)
            }
            methods::GET_HEADER => to_value(self.get_header(parse_params(params)?).await?),
            methods::GET_HEADER_AT => to_value(self.get_header_at(parse_params(params)?).await?),
            methods::GET_BLOCK => to_value(self.get_block(parse_params(params)?).await?),
            methods::GET_COIN => to_value(self.get_coin(parse_params(params)?).await?),
            methods::GET_PEERS => to_value(self.get_peers(parse_optional_params(params)?).await?),
            methods::GET_PEER => to_value(self.get_peer(parse_params(params)?).await?),
            methods::ADD_PEER => to_value(self.add_peer(parse_params(params)?).await?),
            methods::REMOVE_PEER => {
                self.remove_peer(parse_params(params)?).await?;
                Ok(Value::Null)
            }
            methods::CONNECT_PEER => {
                self.connect_peer(parse_params(params)?).await?;
                Ok(Value::Null)
            }
            methods::DISCONNECT_PEER => {
                self.disconnect_peer(parse_params(params)?).await?;
                Ok(Value::Null)
            }
            _ => Err(RpcError::method_not_found(method)),
        }
    }

    pub async fn get_status(&self) -> Result<GetStatusResult, RpcError> {
        let sync = self.block_sync.status();
        Ok(GetStatusResult::new(self.network, sync))
    }

    pub async fn stop(&self) -> Result<(), RpcError> {
        self.node_shutdown.cancel();
        Ok(())
    }

    pub async fn get_tip(&self) -> Result<GetTipResult, RpcError> {
        let tip = self.chain.tip().await?;
        Ok(tip.into())
    }

    pub async fn get_header(
        &self,
        params: GetHeaderParams,
    ) -> Result<Option<GetHeaderResult>, RpcError> {
        let hash = parse_block_hash(&params.hash)?;
        let entry = self.chain.header(hash).await?;
        Ok(entry.map(GetHeaderResult::from))
    }

    pub async fn get_header_at(
        &self,
        params: GetHeaderAtParams,
    ) -> Result<Option<GetHeaderAtResult>, RpcError> {
        let entry = self
            .chain
            .header_at(BlockHeight::from_u32(params.height))
            .await?;
        Ok(entry.map(GetHeaderResult::from))
    }

    pub async fn get_block(
        &self,
        params: GetBlockParams,
    ) -> Result<Option<GetBlockResult>, RpcError> {
        let hash = parse_block_hash(&params.hash)?;
        let block = self.chain.block(hash).await?;
        Ok(block.map(GetBlockResult::from))
    }

    pub async fn get_coin(&self, params: GetCoinParams) -> Result<Option<GetCoinResult>, RpcError> {
        let txid = parse_txid(&params.txid)?;
        let coin = self
            .chain
            .coin(OutPoint {
                txid,
                vout: params.vout,
            })
            .await?;
        Ok(coin.map(GetCoinResult::from))
    }

    pub async fn get_peers(&self, params: GetPeersParams) -> Result<GetPeersResult, RpcError> {
        let state = params.state.map(Into::into);
        let required_features = params.required_features.map(ServiceFlags::from);
        let peers = self.net.get_peers(state, required_features).await?;
        Ok(peers.into_iter().map(GetPeerResult::from).collect())
    }

    pub async fn get_peer(&self, params: PeerIdParams) -> Result<Option<GetPeerResult>, RpcError> {
        let id = parse_peer_id(&params.id)?;
        let peer = self.net.get_peer(id).await?;
        Ok(peer.map(GetPeerResult::from))
    }

    pub async fn add_peer(&self, params: AddPeerParams) -> Result<AddPeerResult, RpcError> {
        let id = self.net.add_peer(params.address).await?;
        Ok(AddPeerResult { id: id.to_string() })
    }

    pub async fn remove_peer(&self, params: PeerIdParams) -> Result<(), RpcError> {
        let id = parse_peer_id(&params.id)?;
        self.net.remove_peer(id).await?;
        Ok(())
    }

    pub async fn connect_peer(&self, params: PeerIdParams) -> Result<(), RpcError> {
        let id = parse_peer_id(&params.id)?;
        self.net.connect(id).await?;
        Ok(())
    }

    pub async fn disconnect_peer(&self, params: PeerIdParams) -> Result<(), RpcError> {
        let id = parse_peer_id(&params.id)?;
        self.net.disconnect(id).await?;
        Ok(())
    }
}

fn expect_no_params(params: Value) -> Result<(), RpcError> {
    match params {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Array(items) if items.is_empty() => Ok(()),
        _ => Err(RpcError::invalid_params("this method takes no parameters")),
    }
}

fn parse_optional_params<T: DeserializeOwned + Default>(params: Value) -> Result<T, RpcError> {
    match params {
        Value::Null => Ok(T::default()),
        other => parse_params(other),
    }
}

fn parse_params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params).map_err(|error| RpcError::invalid_params(error.to_string()))
}

fn to_value<T: Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|error| RpcError::internal(error.to_string()))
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
