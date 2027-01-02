//! The JSON-RPC client's transport: HTTP over the node's Unix socket or over TCP. The calls are
//! generated from the API: [`crate::ApiClient`].

use std::fmt::Debug;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{Request, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use jsonrpsee::core::client::{BatchResponse, ClientT, Error};
use jsonrpsee::core::params::BatchRequestBuilder;
use jsonrpsee::core::traits::ToRpcParams;
use jsonrpsee::types::{Id, Request as Call, Response, ResponseSuccess};
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};
use tokio::time;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The source of an [`Error::Transport`].
#[derive(Debug, thiserror::Error)]
enum TransportError {
    #[error("cannot connect to unix rpc socket at {}: {source}", path.display())]
    ConnectUnix { path: PathBuf, source: io::Error },
    #[error("cannot connect to rpc server at {address}: {source}")]
    ConnectTcp {
        address: SocketAddr,
        source: io::Error,
    },
    #[error("unexpected http status {0}")]
    Status(StatusCode),
}

enum Transport {
    Unix(PathBuf),
    Tcp(SocketAddr),
}

pub struct RpcClient {
    transport: Transport,
    next_id: AtomicU64,
}

impl RpcClient {
    /// Connects to `vakthund`'s local Unix socket (`<datadir>/<network>/vakthund.sock`).
    pub fn unix(path: impl Into<PathBuf>) -> Self {
        Self::new(Transport::Unix(path.into()))
    }

    /// Connects to `vakthund`'s optional TCP server.
    pub fn tcp(address: SocketAddr) -> Self {
        Self::new(Transport::Tcp(address))
    }

    fn new(transport: Transport) -> Self {
        Self {
            transport,
            next_id: AtomicU64::new(1),
        }
    }

    async fn send(&self, body: Vec<u8>) -> Result<Bytes, Error> {
        let sending = async {
            match &self.transport {
                Transport::Unix(path) => {
                    let stream = UnixStream::connect(path).await.map_err(|source| {
                        transport(TransportError::ConnectUnix {
                            path: path.clone(),
                            source,
                        })
                    })?;
                    post(stream, body).await
                }
                Transport::Tcp(address) => {
                    let stream = TcpStream::connect(address).await.map_err(|source| {
                        transport(TransportError::ConnectTcp {
                            address: *address,
                            source,
                        })
                    })?;
                    post(stream, body).await
                }
            }
        };
        time::timeout(REQUEST_TIMEOUT, sending)
            .await
            .map_err(|_| Error::RequestTimeout)?
    }
}

impl ClientT for RpcClient {
    async fn notification<P: ToRpcParams + Send>(&self, _: &str, _: P) -> Result<(), Error> {
        Err(Error::HttpNotImplemented)
    }

    async fn request<R: DeserializeOwned, P: ToRpcParams + Send>(
        &self,
        method: &str,
        params: P,
    ) -> Result<R, Error> {
        let id = Id::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let params = params.to_rpc_params()?;
        let call = Call::borrowed(method, params.as_deref(), id);
        let answer = self.send(serde_json::to_vec(&call)?).await?;
        let answer: Response<Box<RawValue>> = serde_json::from_slice(&answer)?;
        let success =
            ResponseSuccess::try_from(answer).map_err(|error| Error::Call(error.into_owned()))?;
        Ok(serde_json::from_str(success.result.get())?)
    }

    async fn batch_request<'a, R: DeserializeOwned + Debug + 'a>(
        &self,
        _: BatchRequestBuilder<'a>,
    ) -> Result<BatchResponse<'a, R>, Error> {
        Err(Error::HttpNotImplemented)
    }
}

fn transport(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Transport(Box::new(error))
}

async fn post<S>(stream: S, body: Vec<u8>) -> Result<Bytes, Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(transport)?;

    tokio::spawn(connection);

    let request = Request::post("/")
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .map_err(transport)?;

    let response = sender.send_request(request).await.map_err(transport)?;

    let status = response.status();
    let answer = response
        .into_body()
        .collect()
        .await
        .map_err(transport)?
        .to_bytes();

    if status != StatusCode::OK {
        return Err(transport(TransportError::Status(status)));
    }

    Ok(answer)
}
