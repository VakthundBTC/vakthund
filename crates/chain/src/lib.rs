//! `chain` (`docs/modules/chain/README.md`).

mod config;
// `expect` is reported unfulfilled on these although it suppresses the warnings, so `allow`.
#[allow(dead_code, reason = "used once the workers exist")]
mod index;
#[allow(dead_code, reason = "used once the workers exist")]
mod state;
#[allow(dead_code, reason = "used once the workers exist")]
mod tables;

pub use config::ChainConfig;
