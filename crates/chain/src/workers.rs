//! The worker of each pool (`docs/modules/chain/README.md`, "Execution"). The answer to a caller
//! that stopped waiting is dropped.

use std::sync::Arc;

use interfaces::chain::ChainError;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task;

use crate::error::Error;
use crate::handlers;
use crate::requests::{CriticalRequest, OrdinaryRequest, Reply, Request};
use crate::state::State;

pub struct Workers {
    pub(crate) state: Arc<State>,
    pub(crate) ordinary: UnboundedReceiver<OrdinaryRequest>,
    pub(crate) critical: UnboundedReceiver<CriticalRequest>,
}

impl Workers {
    /// Runs until every pool receives `Stop`, every [`crate::ChainHandle`] is dropped, or any pool
    /// fails (in which case `run` fails immediately).
    pub async fn run(self) -> Result<(), Error> {
        let Self {
            state,
            ordinary,
            critical,
        } = self;
        tokio::try_join!(
            serve(
                Arc::clone(&state),
                ordinary,
                |request| matches!(request, OrdinaryRequest::Stop),
                handle_ordinary,
            ),
            serve(
                state,
                critical,
                |request| matches!(request, CriticalRequest::Stop),
                handle_critical,
            ),
        )?;
        Ok(())
    }
}

/// Takes the next request only after the handler of the previous one finishes.
async fn serve<R: Send + 'static>(
    state: Arc<State>,
    mut requests: UnboundedReceiver<R>,
    is_stop: fn(&R) -> bool,
    handle: fn(&State, R) -> Result<(), ChainError>,
) -> Result<(), Error> {
    while let Some(request) = requests.recv().await {
        if is_stop(&request) {
            return Ok(());
        }
        let state = Arc::clone(&state);
        task::spawn_blocking(move || handle(&state, request)).await??;
    }
    Ok(())
}

fn handle_ordinary(state: &State, request: OrdinaryRequest) -> Result<(), ChainError> {
    match request {
        OrdinaryRequest::StoreHeaders(Request { call, reply }) => {
            finish(reply, handlers::store_headers(state, call))
        }
        OrdinaryRequest::Header(Request { call, reply }) => {
            finish(reply, handlers::header(state, call))
        }
        OrdinaryRequest::HeaderAt(Request { call, reply }) => {
            finish(reply, handlers::header_at(state, call))
        }
        OrdinaryRequest::StoreBlock(Request { call, reply }) => {
            finish(reply, handlers::store_block(state, call))
        }
        OrdinaryRequest::Block(Request { call, reply }) => {
            finish(reply, handlers::block(state, call))
        }
        OrdinaryRequest::Tip(Request { call, reply }) => finish(reply, handlers::tip(state, call)),
        OrdinaryRequest::Coin(Request { call, reply }) => {
            finish(reply, handlers::coin(state, call))
        }
        OrdinaryRequest::Stop => unreachable!("stop is handled by serve"),
    }
}

fn handle_critical(state: &State, request: CriticalRequest) -> Result<(), ChainError> {
    match request {
        CriticalRequest::ConnectBlock(Request { call, reply }) => {
            finish(reply, handlers::connect_block(state, call))
        }
        CriticalRequest::DisconnectTip(Request { call, reply }) => {
            finish(reply, handlers::disconnect_tip(state, call))
        }
        CriticalRequest::Stop => unreachable!("stop is handled by serve"),
    }
}

/// Replies to the caller and propagates fatal node failures to stop the workers even if the
/// caller stopped waiting (`docs/modules/chain/README.md`, "Execution").
fn finish<T>(reply: Reply<T>, result: Result<T, ChainError>) -> Result<(), ChainError> {
    let fatal = result
        .as_ref()
        .err()
        .filter(|error| error.is_fatal())
        .cloned();
    let _ = reply.send(result);
    match fatal {
        Some(error) => Err(error),
        None => Ok(()),
    }
}
