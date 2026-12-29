use std::env;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;

use interfaces::net::{Net, NetError};
use interfaces::queue::{MessageQueue, QueueError, RoutedMessage};
use net::NetManager;
use node::config::Config;
use rayon::{ThreadPoolBuildError, ThreadPoolBuilder};
use tokio::runtime::{Builder, Runtime};
use tokio::signal::unix::{SignalKind, signal};

/// Threads for `spawn_blocking`, shared by the whole node
const MAX_BLOCKING_THREADS: usize = 10;

#[derive(Debug, thiserror::Error)]
enum NodeError {
    #[error("net: {0}")]
    Net(#[from] net::Error),
    #[error("net: {0}")]
    NetCall(#[from] NetError),
    #[error("signal handler: {0}")]
    Signal(io::Error),
    #[error("runtime: {0}")]
    Runtime(io::Error),
    #[error("script check threads: {0}")]
    ScriptThreads(ThreadPoolBuildError),
}

/// Stands in for the block-sync queue until `block-sync` exists: prints the messages and drops
/// them.
struct PrintQueue;

impl MessageQueue for PrintQueue {
    fn push(&self, message: RoutedMessage) -> Result<(), QueueError> {
        println!(
            "{:?}: {} ({} bytes)",
            message.peer,
            message.command,
            message.payload.len()
        );
        Ok(())
    }
}

fn main() -> ExitCode {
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

    let result = build_script_threads()
        .and_then(|()| build_runtime())
        .and_then(|runtime| runtime.block_on(run(config)));

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// One async thread runs every task of the node.
fn build_runtime() -> Result<Runtime, NodeError> {
    Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(MAX_BLOCKING_THREADS)
        .build()
        .map_err(NodeError::Runtime)
}

/// Rayon's global pool, on which `chain` checks the scripts of a block: one thread per core, except
/// one core left for the network and RocksDB.
fn build_script_threads() -> Result<(), NodeError> {
    let cores = thread::available_parallelism().map_or(1, usize::from);
    ThreadPoolBuilder::new()
        .num_threads(cores.saturating_sub(1).max(1))
        .thread_name(|index| format!("script-{index}"))
        .build_global()
        .map_err(NodeError::ScriptThreads)
}

/// Runs until SIGINT or SIGTERM, or a node failure.
async fn run(config: Config) -> Result<(), NodeError> {
    let dir = config.datadir.join(config.network.to_core_arg());
    let net = NetManager::open(&config.net, config.network, &dir, Arc::new(PrintQueue))?;
    let mut terminate = signal(SignalKind::terminate()).map_err(NodeError::Signal)?;
    let result = tokio::select! {
        result = net.run() => result.map_err(NodeError::from),
        result = tokio::signal::ctrl_c() => result.map_err(NodeError::Signal),
        _ = terminate.recv() => Ok(()),
    };
    // Also on a node failure: the connections are closed before the process exits.
    let stopped = net.stop().await.map_err(NodeError::from);
    result.and(stopped)
}
