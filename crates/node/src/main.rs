use std::env;
use std::future;
use std::io;
use std::path::PathBuf;
use std::process::{self, ExitCode};
use std::sync::Arc;

use block_sync::BlockSync;
use interfaces::chain::{Chain as _, ChainError};
use interfaces::net::{Net, NetError};
use net::NetManager;
use node::config::Config;
use rpc::{RpcServer, RpcService, UnixRpcServer};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::task::{JoinError, JoinHandle};
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
enum NodeError {
    #[error("net: {0}")]
    Net(#[from] net::Error),
    #[error("net: {0}")]
    NetCall(#[from] NetError),
    #[error("net task failed: {0}")]
    NetTask(JoinError),
    #[error("chain: {0}")]
    Chain(#[from] chain::Error),
    #[error("block-sync: {0}")]
    BlockSync(#[from] block_sync::Error),
    #[error("block-sync task failed: {0}")]
    BlockSyncTask(JoinError),
    #[error("rpc: {0}")]
    Rpc(#[from] rpc::Error),
    #[error("rpc task failed: {0}")]
    RpcTask(JoinError),
    #[error("signal handler: {0}")]
    Signal(io::Error),
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Some(path) = env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: vakthund <config.toml>");
        return ExitCode::FAILURE;
    };
    let config = match Config::load(&path) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    match run(config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// Runs `net`, `chain`, `block-sync`, and optionally `rpc` until SIGINT, SIGTERM, an RPC `stop`,
/// or a node failure.
async fn run(config: Config) -> Result<(), NodeError> {
    // Register signal handlers before opening stores so early signals are captured and a second
    // signal during graceful shutdown can force an immediate exit.
    let mut signals = ShutdownSignals::install().map_err(NodeError::Signal)?;

    let dir = config.datadir.join(config.network.to_core_arg());
    let (announcements_tx, announcements_rx) = block_sync::queue();
    let (chain_handle, chain_workers) = chain::open(&config.chain, config.network, &dir)?;
    let net = Arc::new(NetManager::open(
        &config.net,
        config.network,
        &dir,
        Arc::new(announcements_tx),
    )?);
    let block_sync = BlockSync::new(
        Arc::clone(&net),
        chain_handle.clone(),
        &config.block_sync,
        config.network,
        announcements_rx,
    );

    let node_stop = CancellationToken::new();
    let rpc_stop = CancellationToken::new();
    let sync_stop = CancellationToken::new();
    let rpc_service = Arc::new(RpcService::new(
        config.network,
        Arc::clone(&net),
        chain_handle.clone(),
        block_sync.handle(),
        node_stop.clone(),
    ));
    let unix_rpc = UnixRpcServer::bind(rpc::socket_path(&dir), Arc::clone(&rpc_service)).await?;
    let http_rpc = if config.rpc.enabled {
        Some(RpcServer::bind(&config.rpc, config.network, rpc_service).await?)
    } else {
        None
    };

    let mut chain_task = tokio::spawn(chain_workers.run());
    let mut sync_task = tokio::spawn(block_sync.run(sync_stop.clone()));
    let net_for_task = Arc::clone(&net);
    let mut net_task = tokio::spawn(async move { net_for_task.run().await });
    let mut unix_rpc_task = tokio::spawn(unix_rpc.run(rpc_stop.clone()));
    let mut http_rpc_task = http_rpc.map(|server| tokio::spawn(server.run(rpc_stop.clone())));

    let (trigger, net_done, sync_done, chain_done, unix_rpc_done, http_rpc_done) = tokio::select! {
        result = &mut net_task => (flatten_net(result), true, false, false, false, false),
        result = &mut sync_task => (flatten_sync(result), false, true, false, false, false),
        result = &mut chain_task => (flatten_chain(result), false, false, true, false, false),
        result = &mut unix_rpc_task => (flatten_rpc(result), false, false, false, true, false),
        result = join_optional(http_rpc_task.as_mut()) => {
            (flatten_rpc(result), false, false, false, false, true)
        }
        () = signals.recv() => (Ok(()), false, false, false, false, false),
        () = node_stop.cancelled() => (Ok(()), false, false, false, false, false),
    };

    // Reverse-dependency shutdown: stop RPC servers first so in-flight responses (including
    // `stop`) flush cleanly, then stop `block-sync` and `net` together, then stop `chain`.
    let shutdown = async {
        rpc_stop.cancel();
        let (unix_rpc_res, http_rpc_res) = tokio::join!(
            async {
                if unix_rpc_done {
                    Ok(())
                } else {
                    flatten_rpc(unix_rpc_task.await)
                }
            },
            async {
                match (http_rpc_done, http_rpc_task) {
                    (false, Some(task)) => flatten_rpc(task.await),
                    _ => Ok(()),
                }
            }
        );
        sync_stop.cancel();
        // Also ends a request `block-sync` is can be waiting for
        let net_stop = net.stop().await.map_err(NodeError::from);
        let net_res = if net_done {
            Ok(())
        } else {
            flatten_net(net_task.await)
        };
        let sync_res = if sync_done {
            Ok(())
        } else {
            flatten_sync(sync_task.await)
        };
        chain_handle.stop();
        let chain_res = if chain_done {
            Ok(())
        } else {
            flatten_chain(chain_task.await)
        };
        (
            unix_rpc_res,
            http_rpc_res,
            net_stop,
            net_res,
            sync_res,
            chain_res,
        )
    };

    let (unix_rpc_res, http_rpc_res, net_stop, net_res, sync_res, chain_res) = tokio::select! {
        outcomes = shutdown => outcomes,
        () = signals.recv() => {
            eprintln!("shutdown interrupted by signal, forcing exit");
            // Safe: every store mutation is a single atomic batch. Returning would still block on
            // running `spawn_blocking` handlers when dropping the runtime.
            process::exit(1);
        }
    };

    let mut errors: Vec<NodeError> = [
        trigger,
        chain_res,
        net_res,
        sync_res,
        net_stop,
        unix_rpc_res,
        http_rpc_res,
    ]
    .into_iter()
    .filter_map(Result::err)
    .collect();
    if errors.is_empty() {
        return Ok(());
    }
    // Prefer a root-cause error over a consequential `ChainError::Stopped` observed by
    // `block-sync` when a `chain` handler failed or panicked.
    let primary_index = errors
        .iter()
        .position(|error| !is_consequential_stop(error))
        .unwrap_or(0);
    let primary = errors.remove(primary_index);
    for error in errors {
        eprintln!("{error}");
    }
    Err(primary)
}

async fn join_optional<T>(task: Option<&mut JoinHandle<T>>) -> Result<T, JoinError> {
    match task {
        Some(task) => task.await,
        None => future::pending().await,
    }
}

/// Persistent Unix `SIGINT` / `SIGTERM` listeners shared between normal execution and shutdown.
struct ShutdownSignals {
    interrupt: Signal,
    terminate: Signal,
}

impl ShutdownSignals {
    fn install() -> Result<Self, io::Error> {
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn recv(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
    }
}

fn is_consequential_stop(error: &NodeError) -> bool {
    matches!(
        error,
        NodeError::BlockSync(block_sync::Error::Chain(ChainError::Stopped))
    )
}

fn flatten_net(result: Result<Result<(), net::Error>, JoinError>) -> Result<(), NodeError> {
    match result {
        Ok(inner) => inner.map_err(NodeError::from),
        Err(error) => Err(NodeError::NetTask(error)),
    }
}

fn flatten_sync(result: Result<Result<(), block_sync::Error>, JoinError>) -> Result<(), NodeError> {
    match result {
        Ok(inner) => inner.map_err(NodeError::from),
        Err(error) => Err(NodeError::BlockSyncTask(error)),
    }
}

fn flatten_chain(result: Result<Result<(), chain::Error>, JoinError>) -> Result<(), NodeError> {
    match result {
        Ok(inner) => inner.map_err(NodeError::from),
        Err(error) => Err(NodeError::Chain(chain::Error::Handler(error))),
    }
}

fn flatten_rpc(result: Result<Result<(), rpc::Error>, JoinError>) -> Result<(), NodeError> {
    match result {
        Ok(inner) => inner.map_err(NodeError::from),
        Err(error) => Err(NodeError::RpcTask(error)),
    }
}
