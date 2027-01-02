use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use bitcoin::{BlockHash, Network, TestnetVersion, Txid};
use clap::{Parser, Subcommand, ValueEnum};
use rpc::types::PeerStateInfo;
use rpc::{ApiClient as _, ClientError, RpcClient};
use serde::de::{Error as _, Unexpected};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Parser)]
#[command(name = "vakthund-cli", about = "JSON-RPC client for Vakthund")]
struct Cli {
    /// Path to `vakthund`'s Unix domain socket.
    #[arg(short, long, global = true, conflicts_with_all = ["rpc", "config", "datadir"])]
    socket: Option<PathBuf>,

    /// Path to a `vakthund` TOML config file (connects to `<datadir>/<network>/vakthund.sock`).
    #[arg(short, long, global = true, conflicts_with_all = ["rpc", "datadir"])]
    config: Option<PathBuf>,

    /// Data directory (connects to `<datadir>/<network>/vakthund.sock`).
    #[arg(short, long, global = true, conflicts_with = "rpc")]
    datadir: Option<PathBuf>,

    /// Network used with `--datadir` (`main`, `testnet4`, or `regtest`).
    #[arg(
        short,
        long,
        value_parser = parse_network,
        default_value = "main",
        global = true
    )]
    network: Network,

    /// Connect to the optional TCP server (`ip:port`) instead of the Unix socket.
    #[arg(long, global = true)]
    rpc: Option<SocketAddr>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliPeerState {
    Known,
    Connecting,
    Connected,
}

impl From<CliPeerState> for PeerStateInfo {
    fn from(state: CliPeerState) -> Self {
        match state {
            CliPeerState::Known => Self::Known,
            CliPeerState::Connecting => Self::Connecting,
            CliPeerState::Connected => Self::Connected,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show node network and sync mode/state.
    Status,
    /// Gracefully stop the running node.
    Stop,
    /// Show the active chain tip.
    Tip,
    /// Fetch a stored header by block hash.
    Header { hash: BlockHash },
    /// Fetch the active-chain header at a height.
    HeaderAt { height: u32 },
    /// Fetch a stored block by hash.
    Block { hash: BlockHash },
    /// Fetch an unspent output by outpoint.
    Coin { txid: Txid, vout: u32 },
    /// List known peers.
    Peers {
        #[arg(long, value_enum)]
        state: Option<CliPeerState>,
        #[arg(long)]
        required_features: Option<u64>,
    },
    /// Fetch a single peer by its 16-hex-digit id.
    Peer { id: String },
    /// Add a peer (`ip:port`) to `peer-list` without connecting.
    AddPeer { address: SocketAddr },
    /// Remove a disconnected peer from `peer-list`.
    RemovePeer { id: String },
    /// Connect to a known peer and mark `keep_connected`.
    ConnectPeer { id: String },
    /// Disconnect a peer and clear `keep_connected`.
    DisconnectPeer { id: String },
}

/// Subset of `vakthund`'s TOML config needed to locate the Unix socket.
#[derive(Debug, Deserialize)]
struct PartialNodeConfig {
    #[serde(default = "default_network", deserialize_with = "deserialize_network")]
    network: Network,
    datadir: PathBuf,
}

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error("specify --config <file>, --socket <path>, --datadir <dir>, or --rpc <ip:port>")]
    MissingTarget,
    #[error("cannot read {}: {source}", path.display())]
    ReadConfig {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid configuration: {0}")]
    ParseConfig(#[from] toml::de::Error),
    #[error("{}", describe(.0))]
    Client(#[from] ClientError),
    #[error("failed to format output: {0}")]
    Format(#[from] serde_json::Error),
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), CliError> {
    let client = build_client(
        cli.socket,
        cli.rpc,
        cli.config.as_deref(),
        cli.datadir,
        cli.network,
    )?;

    match cli.command {
        Command::Status => print_json(&client.get_status().await?)?,
        Command::Stop => client.stop().await?,
        Command::Tip => print_json(&client.get_tip().await?)?,
        Command::Header { hash } => {
            print_json(&client.get_header(hash).await?)?;
        }
        Command::HeaderAt { height } => {
            print_json(&client.get_header_at(height).await?)?;
        }
        Command::Block { hash } => print_json(&client.get_block(hash).await?)?,
        Command::Coin { txid, vout } => {
            print_json(&client.get_coin(txid, vout).await?)?;
        }
        Command::Peers {
            state,
            required_features,
        } => {
            let state = state.map(Into::into);
            print_json(&client.get_peers(state, required_features).await?)?;
        }
        Command::Peer { id } => print_json(&client.get_peer(id).await?)?,
        Command::AddPeer { address } => {
            print_json(&client.add_peer(address).await?)?;
        }
        Command::RemovePeer { id } => client.remove_peer(id).await?,
        Command::ConnectPeer { id } => client.connect_peer(id).await?,
        Command::DisconnectPeer { id } => client.disconnect_peer(id).await?,
    }
    Ok(())
}

fn build_client(
    socket: Option<PathBuf>,
    tcp: Option<SocketAddr>,
    config_path: Option<&Path>,
    datadir: Option<PathBuf>,
    network: Network,
) -> Result<RpcClient, CliError> {
    if let Some(path) = socket {
        return Ok(RpcClient::unix(path));
    }
    if let Some(address) = tcp {
        return Ok(RpcClient::tcp(address));
    }
    if let Some(path) = config_path {
        let text = fs::read_to_string(path).map_err(|source| CliError::ReadConfig {
            path: path.to_owned(),
            source,
        })?;
        let config: PartialNodeConfig = toml::from_str(&text)?;
        let dir = config.datadir.join(config.network.to_core_arg());
        return Ok(RpcClient::unix(rpc::socket_path(&dir)));
    }
    if let Some(datadir) = datadir {
        let dir = datadir.join(network.to_core_arg());
        return Ok(RpcClient::unix(rpc::socket_path(&dir)));
    }
    Err(CliError::MissingTarget)
}

/// `jsonrpsee` prints the error of a call as a Rust struct.
fn describe(error: &ClientError) -> String {
    let ClientError::Call(error) = error else {
        return error.to_string();
    };
    let data = error.data().map(|data| format!(": {data}"));
    format!(
        "rpc error {}: {}{}",
        error.code(),
        error.message(),
        data.unwrap_or_default()
    )
}

fn print_json<T: Serialize>(value: &T) -> Result<(), CliError> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn default_network() -> Network {
    Network::Bitcoin
}

fn parse_network(name: &str) -> Result<Network, &'static str> {
    match Network::from_core_arg(name) {
        Ok(Network::Testnet(TestnetVersion::V3) | Network::Signet) | Err(_) => {
            Err("expected main, testnet4 or regtest")
        }
        Ok(network) => Ok(network),
    }
}

fn deserialize_network<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Network, D::Error> {
    let name = String::deserialize(deserializer)?;
    parse_network(&name)
        .map_err(|_| D::Error::invalid_value(Unexpected::Str(&name), &"main, testnet4 or regtest"))
}
