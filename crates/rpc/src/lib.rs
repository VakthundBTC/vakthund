//! JSON-RPC 2.0 server, [`RpcService`], and shared wire types for Vakthund.

pub mod api;
pub mod client;
pub mod config;
pub mod error;
pub mod server;
pub mod types;
pub mod unix;

pub use api::RpcService;
pub use client::{ClientError, RpcClient};
pub use config::RpcConfig;
pub use error::{Error, RpcError};
pub use server::RpcServer;
pub use unix::{SOCKET_NAME, UnixRpcServer, socket_path};
