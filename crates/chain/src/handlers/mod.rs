//! A handler per call. Handlers run on the blocking thread pool and never send requests to a
//! queue: they call internal functions directly. A poisoned index lock means a handler panicked
//! while writing, so it is answered with `Stopped`.

mod connect_block;
mod disconnect_tip;
mod read;
mod store_block;
mod store_headers;
mod validate_headers;

pub use connect_block::connect_block;
pub use disconnect_tip::disconnect_tip;
pub use read::{block, coin, header, header_at, tip};
pub use store_block::store_block;
pub use store_headers::store_headers;
pub use validate_headers::validate_headers;
