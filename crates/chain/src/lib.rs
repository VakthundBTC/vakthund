//! `chain` (`docs/modules/chain/README.md`).

mod config;
// `expect` is reported unfulfilled here although it suppresses the warnings, so `allow`.
#[allow(dead_code, reason = "used once chain opens its store")]
mod tables;

pub use config::ChainConfig;
