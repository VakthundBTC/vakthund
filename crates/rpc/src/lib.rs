//! JSON-RPC 2.0 server, [`RpcService`], and shared wire types for Vakthund.

pub mod api;
pub mod config;
pub mod error;
pub mod server;
pub mod types;

pub use api::RpcService;
pub use config::RpcConfig;
pub use error::{Error, RpcError};
pub use server::RpcServer;
