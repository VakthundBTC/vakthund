//! Serves the JSON-RPC API on `POST /`, over TCP and over the Unix socket, with bounded graceful
//! shutdown.

use std::fmt::Debug;
use std::future::IntoFuture as _;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::error_handling::HandleError;
use axum::http::StatusCode;
use axum::serve::Listener;
use bitcoin::Network;
use jsonrpsee::core::BoxError;
use jsonrpsee::server::{BatchRequestConfig, Methods, Server, ServerConfig, stop_channel};
use tokio::net::TcpListener;
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::config::RpcConfig;
use crate::error::Error;

/// Maximum time graceful RPC shutdown waits for keep-alive clients to close.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_BYTES: u32 = 2 * 1024 * 1024;
/// More than `get_block` needs for a block of 4 MB: its hex and its txids.
const MAX_RESPONSE_BYTES: u32 = 16 * 1024 * 1024;
const MAX_BATCH_REQUESTS: u32 = 100;

/// The API on `POST /`. Each router has its own `max_requests`.
pub(crate) fn router(config: &RpcConfig, methods: Methods) -> Router {
    let server_config = ServerConfig::builder()
        .http_only()
        // `axum` owns the connections, so this counts requests.
        .max_connections(config.max_requests.get())
        .max_request_body_size(MAX_REQUEST_BYTES)
        .max_response_body_size(MAX_RESPONSE_BYTES)
        .set_batch_request_config(BatchRequestConfig::Limit(MAX_BATCH_REQUESTS))
        .build();

    // Only WebSocket connections use it.
    let (stop, _) = stop_channel();

    let api = Server::builder()
        .set_config(server_config)
        .to_service_builder()
        .build(methods, stop);

    let api = HandleError::new(api, |_: BoxError| async {
        StatusCode::INTERNAL_SERVER_ERROR
    });

    Router::new().route_service("/", api)
}

pub struct RpcServer {
    listener: TcpListener,
    router: Router,
}

impl RpcServer {
    /// Binds the TCP listener immediately so port conflicts fail during node start-up.
    pub async fn bind(
        config: &RpcConfig,
        network: Network,
        methods: Methods,
    ) -> Result<Self, Error> {
        let address: SocketAddr = config.bind_addr(network);
        let listener = TcpListener::bind(address)
            .await
            .map_err(|source| Error::Bind { address, source })?;
        Ok(Self {
            listener,
            router: router(config, methods),
        })
    }

    /// Runs until `shutdown` is cancelled or the server fails.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), Error> {
        serve(self.listener, self.router, shutdown).await
    }
}

/// Runs until `shutdown` is cancelled, then lets requests in progress finish for a bounded time.
pub(crate) async fn serve<L>(
    listener: L,
    router: Router,
    shutdown: CancellationToken,
) -> Result<(), Error>
where
    L: Listener,
    L::Addr: Debug,
{
    let server = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .into_future();
    tokio::pin!(server);

    tokio::select! {
        result = &mut server => result.map_err(Error::Serve),
        () = shutdown.cancelled() => match time::timeout(STOP_TIMEOUT, &mut server).await {
            Ok(result) => result.map_err(Error::Serve),
            Err(_) => Ok(()),
        },
    }
}
