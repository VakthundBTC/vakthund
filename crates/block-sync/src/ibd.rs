//! The IBD machine (`docs/modules/block-sync/state-machines.md`, "IBD machine").
#![expect(dead_code, reason = "the actions are not written yet")]

use std::collections::HashMap;
use std::time::Instant;

use bitcoin::BlockHash;
use bitcoin::pow::Work;
use interfaces::chain::Chain;
use interfaces::net::{Net, PeerId};

use crate::block_sync::BlockSync;
use crate::error::Error;
use crate::machine::{Outcome, StateMachine};

#[derive(Debug, Clone, Copy)]
pub enum State {
    ChoosePeer,
    LocateHeaders,
    HeadersDownload,
    BlocksDownload,
}

#[derive(Debug, Clone, Copy)]
pub enum Event {
    NoPeer,
    PeerChosen,
    MoreHeaders,
    HeadersDone,
    MoreBlocks,
    SyncPeerFailed,
}

enum Failure {
    Temporary(Instant),
    Permanent,
}

/// The header chain IBD syncs to. Kept when the sync peer changes.
struct Candidate {
    /// A block of the active chain.
    base: BlockHash,
    /// The stored headers after the base, in order.
    headers: Vec<BlockHash>,
    /// Of the last header.
    chain_work: Work,
}

pub struct IbdMachine<N, C> {
    cx: BlockSync<N, C>,
    state: State,
    /// Kept for the whole IBD.
    failures: HashMap<PeerId, Failure>,
    candidate: Option<Candidate>,
    sync_peer: Option<PeerId>,
}

impl<N: Net, C: Chain> IbdMachine<N, C> {
    pub fn new(cx: BlockSync<N, C>) -> Self {
        Self {
            cx,
            state: State::ChoosePeer,
            failures: HashMap::new(),
            candidate: None,
            sync_peer: None,
        }
    }

    pub fn context_mut(&mut self) -> &mut BlockSync<N, C> {
        &mut self.cx
    }

    pub fn into_context(self) -> BlockSync<N, C> {
        self.cx
    }

    async fn choose_peer(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn locate_headers(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn headers_download(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn blocks_download(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }
}

impl<N: Net, C: Chain> StateMachine for IbdMachine<N, C> {
    const NAME: &'static str = "IBD";
    type State = State;
    type Event = Event;

    fn state(&self) -> State {
        self.state
    }

    fn set_state(&mut self, state: State) {
        self.state = state;
    }

    async fn act(&mut self) -> Result<Outcome<Event>, Error> {
        match self.state {
            State::ChoosePeer => self.choose_peer().await,
            State::LocateHeaders => self.locate_headers().await,
            State::HeadersDownload => self.headers_download().await,
            State::BlocksDownload => self.blocks_download().await,
        }
    }

    fn next(state: State, event: Event) -> Option<State> {
        use {Event::*, State::*};
        Some(match (state, event) {
            (ChoosePeer, NoPeer) => ChoosePeer,
            (ChoosePeer, PeerChosen) => LocateHeaders,
            (LocateHeaders | HeadersDownload, MoreHeaders) => HeadersDownload,
            (LocateHeaders | HeadersDownload, HeadersDone) => BlocksDownload,
            (BlocksDownload, MoreBlocks) => BlocksDownload,
            (LocateHeaders | HeadersDownload | BlocksDownload, SyncPeerFailed) => ChoosePeer,
            _ => return None,
        })
    }
}
