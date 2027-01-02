//! HTTP server serving JSON-RPC 2.0 on `POST /`, with bounded graceful shutdown.

use std::future::IntoFuture as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use bitcoin::Network;
use interfaces::block_sync::BlockSync;
use interfaces::chain::Chain;
use interfaces::net::Net;
use tokio::net::TcpListener;
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::api::RpcService;
use crate::config::RpcConfig;
use crate::error::Error;

/// Maximum time graceful RPC shutdown waits for keep-alive clients to close.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub struct RpcServer {
    listener: TcpListener,
    router: Router,
}

impl RpcServer {
    /// Binds the TCP listener immediately so port conflicts fail during node start-up.
    pub async fn bind<N: Net + 'static, C: Chain + 'static, B: BlockSync + 'static>(
        config: &RpcConfig,
        network: Network,
        service: Arc<RpcService<N, C, B>>,
    ) -> Result<Self, Error> {
        let address = config.bind_addr(network);
        let listener = TcpListener::bind(address)
            .await
            .map_err(|source| Error::Bind { address, source })?;
        let router = Router::new()
            .route("/", post(handle_rpc::<N, C, B>))
            .with_state(service);
        Ok(Self { listener, router })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, Error> {
        self.listener.local_addr().map_err(Error::Serve)
    }

    /// Runs until `shutdown` is cancelled or the server fails.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), Error> {
        let graceful = shutdown.clone();
        let server = axum::serve(self.listener, self.router)
            .with_graceful_shutdown(async move {
                graceful.cancelled().await;
            })
            .into_future();
        tokio::pin!(server);
        tokio::select! {
            result = &mut server => result.map_err(Error::Serve),
            () = shutdown.cancelled() => {
                // Let in-flight responses (including `stop` itself) flush, while preventing an
                // idle keep-alive client from hanging node shutdown indefinitely.
                match time::timeout(STOP_TIMEOUT, &mut server).await {
                    Ok(result) => result.map_err(Error::Serve),
                    Err(_) => Ok(()),
                }
            }
        }
    }
}

async fn handle_rpc<N: Net, C: Chain, B: BlockSync>(
    State(service): State<Arc<RpcService<N, C, B>>>,
    body: Bytes,
) -> Response {
    let Some(reply) = service.handle_command(&body).await else {
        return StatusCode::NO_CONTENT.into_response();
    };
    let payload = serde_json::to_vec(&reply).unwrap_or_else(|_| {
        br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"serialization failed"}}"#
            .to_vec()
    });
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        payload,
    )
        .into_response()
}
