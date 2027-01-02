//! JSON-RPC 2.0 client supporting both local Unix domain sockets (newline-delimited JSON) and
//! HTTP/1.1 TCP endpoints.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpStream, UnixStream};
use tokio::time;

use crate::error::RpcError;
use crate::types::{
    AddPeerParams, AddPeerResult, GetBlockParams, GetBlockResult, GetCoinParams, GetCoinResult,
    GetHeaderAtParams, GetHeaderAtResult, GetHeaderParams, GetHeaderResult, GetPeerResult,
    GetPeersParams, GetPeersResult, GetStatusResult, GetTipResult, JSONRPC_VERSION, JsonRpcRequest,
    JsonRpcResponse, PeerIdParams, methods,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("cannot connect to unix rpc socket at {}: {source}", path.display())]
    ConnectUnix { path: PathBuf, source: io::Error },
    #[error("cannot connect to rpc server at {address}: {source}")]
    ConnectHttp {
        address: SocketAddr,
        source: io::Error,
    },
    #[error("rpc request timed out after {REQUEST_TIMEOUT:?}")]
    Timeout,
    #[error("unix rpc io error: {0}")]
    Io(#[from] io::Error),
    #[error("http error: {0}")]
    Http(String),
    #[error("invalid json response: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Rpc(#[from] RpcError),
}

enum Transport {
    Unix(PathBuf),
    Http(SocketAddr),
}

/// Typed JSON-RPC 2.0 client talking to `vakthund` over either a local Unix socket or HTTP/1.1.
pub struct RpcClient {
    transport: Transport,
    next_id: AtomicU64,
}

impl RpcClient {
    /// Connects to `vakthund`'s local Unix socket (`<datadir>/<network>/vakthund.sock`).
    pub fn unix(path: impl Into<PathBuf>) -> Self {
        Self {
            transport: Transport::Unix(path.into()),
            next_id: AtomicU64::new(1),
        }
    }

    /// Connects to `vakthund`'s optional HTTP JSON-RPC server.
    pub fn http(address: SocketAddr) -> Self {
        Self {
            transport: Transport::Http(address),
            next_id: AtomicU64::new(1),
        }
    }

    pub async fn get_status(&self) -> Result<GetStatusResult, ClientError> {
        self.call(methods::GET_STATUS, Value::Null).await
    }

    pub async fn stop(&self) -> Result<(), ClientError> {
        let _: Value = self.call(methods::STOP, Value::Null).await?;
        Ok(())
    }

    pub async fn get_tip(&self) -> Result<GetTipResult, ClientError> {
        self.call(methods::GET_TIP, Value::Null).await
    }

    pub async fn get_header(
        &self,
        params: GetHeaderParams,
    ) -> Result<Option<GetHeaderResult>, ClientError> {
        self.call(methods::GET_HEADER, params).await
    }

    pub async fn get_header_at(
        &self,
        params: GetHeaderAtParams,
    ) -> Result<Option<GetHeaderAtResult>, ClientError> {
        self.call(methods::GET_HEADER_AT, params).await
    }

    pub async fn get_block(
        &self,
        params: GetBlockParams,
    ) -> Result<Option<GetBlockResult>, ClientError> {
        self.call(methods::GET_BLOCK, params).await
    }

    pub async fn get_coin(
        &self,
        params: GetCoinParams,
    ) -> Result<Option<GetCoinResult>, ClientError> {
        self.call(methods::GET_COIN, params).await
    }

    pub async fn get_peers(&self, params: GetPeersParams) -> Result<GetPeersResult, ClientError> {
        self.call(methods::GET_PEERS, params).await
    }

    pub async fn get_peer(
        &self,
        params: PeerIdParams,
    ) -> Result<Option<GetPeerResult>, ClientError> {
        self.call(methods::GET_PEER, params).await
    }

    pub async fn add_peer(&self, params: AddPeerParams) -> Result<AddPeerResult, ClientError> {
        self.call(methods::ADD_PEER, params).await
    }

    pub async fn remove_peer(&self, params: PeerIdParams) -> Result<(), ClientError> {
        let _: Value = self.call(methods::REMOVE_PEER, params).await?;
        Ok(())
    }

    pub async fn connect_peer(&self, params: PeerIdParams) -> Result<(), ClientError> {
        let _: Value = self.call(methods::CONNECT_PEER, params).await?;
        Ok(())
    }

    pub async fn disconnect_peer(&self, params: PeerIdParams) -> Result<(), ClientError> {
        let _: Value = self.call(methods::DISCONNECT_PEER, params).await?;
        Ok(())
    }

    /// Sends one JSON-RPC 2.0 request and deserializes its `result`.
    pub async fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
    ) -> Result<R, ClientError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Value::from(id),
            method: method.to_owned(),
            params: serde_json::to_value(params)?,
        };
        let body = serde_json::to_vec(&request)?;
        let raw = time::timeout(REQUEST_TIMEOUT, self.send(body))
            .await
            .map_err(|_| ClientError::Timeout)??;
        let response: JsonRpcResponse = serde_json::from_slice(&raw)?;
        if let Some(error) = response.error {
            return Err(ClientError::Rpc(error));
        }
        // In serde, JSON `"result": null` deserializes into `Option::None`.
        let result = response.result.unwrap_or(Value::Null);
        Ok(serde_json::from_value(result)?)
    }

    async fn send(&self, body: Vec<u8>) -> Result<Vec<u8>, ClientError> {
        match &self.transport {
            Transport::Unix(path) => send_unix(path, body).await,
            Transport::Http(address) => send_http(*address, body).await,
        }
    }
}

async fn send_unix(path: &Path, mut body: Vec<u8>) -> Result<Vec<u8>, ClientError> {
    let stream = UnixStream::connect(path)
        .await
        .map_err(|source| ClientError::ConnectUnix {
            path: path.to_owned(),
            source,
        })?;
    let (reader, mut writer) = stream.into_split();
    body.push(b'\n');
    writer.write_all(&body).await?;
    writer.flush().await?;

    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let n = reader.read_until(b'\n', &mut line).await?;
    if n == 0 {
        return Err(ClientError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "unix rpc server closed connection without a response",
        )));
    }
    Ok(line)
}

async fn send_http(address: SocketAddr, body: Vec<u8>) -> Result<Vec<u8>, ClientError> {
    let stream = TcpStream::connect(address)
        .await
        .map_err(|source| ClientError::ConnectHttp { address, source })?;
    let (mut sender, conn) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| ClientError::Http(error.to_string()))?;
    let driver = tokio::spawn(conn);

    let request = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::HOST, address.to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONNECTION, "close")
        .body(Full::new(Bytes::from(body)))
        .map_err(|error| ClientError::Http(error.to_string()))?;

    let response = sender
        .send_request(request)
        .await
        .map_err(|error| ClientError::Http(error.to_string()))?;
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|error| ClientError::Http(error.to_string()))?
        .to_bytes();
    // Wait for the HTTP/1.1 connection driver to finish cleanly.
    let _ = driver.await;

    if status != StatusCode::OK {
        return Err(ClientError::Http(format!("unexpected status {status}")));
    }
    Ok(bytes.to_vec())
}
