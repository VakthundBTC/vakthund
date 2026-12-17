//! The worker of each pool (`docs/modules/chain/README.md`, "Execution"). The answer to a caller
//! that stopped waiting is dropped.

use std::sync::Arc;

use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task;

use crate::error::Error;
use crate::handlers;
use crate::requests::{CriticalRequest, OrdinaryRequest, Request};
use crate::state::State;

pub struct Workers {
    pub(crate) state: Arc<State>,
    pub(crate) ordinary: UnboundedReceiver<OrdinaryRequest>,
    pub(crate) critical: UnboundedReceiver<CriticalRequest>,
}

impl Workers {
    /// Runs until every [`crate::ChainHandle`] is dropped, or a handler fails.
    pub async fn run(self) -> Result<(), Error> {
        let Self {
            state,
            ordinary,
            critical,
        } = self;
        tokio::try_join!(
            serve(Arc::clone(&state), ordinary, handle_ordinary),
            serve(state, critical, handle_critical),
        )?;
        Ok(())
    }
}

/// Takes the next request only after the handler of the previous one finishes.
async fn serve<R: Send + 'static>(
    state: Arc<State>,
    mut requests: UnboundedReceiver<R>,
    handle: fn(&State, R),
) -> Result<(), Error> {
    while let Some(request) = requests.recv().await {
        let state = Arc::clone(&state);
        task::spawn_blocking(move || handle(&state, request)).await?;
    }
    Ok(())
}

fn handle_ordinary(state: &State, request: OrdinaryRequest) {
    match request {
        OrdinaryRequest::StoreHeaders(Request { call, reply }) => {
            let _ = reply.send(handlers::store_headers(state, call));
        }
        OrdinaryRequest::Header(Request { call, reply }) => {
            let _ = reply.send(handlers::header(state, call));
        }
        OrdinaryRequest::HeaderAt(Request { call, reply }) => {
            let _ = reply.send(handlers::header_at(state, call));
        }
        OrdinaryRequest::StoreBlock(Request { call, reply }) => {
            let _ = reply.send(handlers::store_block(state, call));
        }
        OrdinaryRequest::Block(Request { call, reply }) => {
            let _ = reply.send(handlers::block(state, call));
        }
        OrdinaryRequest::Tip(Request { call, reply }) => {
            let _ = reply.send(handlers::tip(state, call));
        }
        OrdinaryRequest::Coin(Request { call, reply }) => {
            let _ = reply.send(handlers::coin(state, call));
        }
    }
}

fn handle_critical(state: &State, request: CriticalRequest) {
    match request {
        CriticalRequest::ConnectBlock(Request { call, reply }) => {
            let _ = reply.send(handlers::connect_block(state, call));
        }
        CriticalRequest::DisconnectTip(Request { call, reply }) => {
            let _ = reply.send(handlers::disconnect_tip(state, call));
        }
    }
}
