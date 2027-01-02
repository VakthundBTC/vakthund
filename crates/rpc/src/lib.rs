//! Vakthund's JSON-RPC 2.0 API on `jsonrpsee`: the servers, the client and the shared wire types.

pub mod api;
pub mod client;
pub mod config;
pub mod error;
pub mod server;
pub mod types;
pub mod unix;

pub use api::{ApiClient, RpcService};
pub use client::RpcClient;
pub use config::RpcConfig;
pub use error::{Error, RpcError};
pub use jsonrpsee::core::client::Error as ClientError;
pub use server::RpcServer;
pub use unix::{SOCKET_NAME, UnixRpcServer, socket_path};
