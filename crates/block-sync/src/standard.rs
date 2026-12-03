//! The standard machine (`docs/modules/block-sync/state-machines.md`, "Standard machine").
#![expect(dead_code, reason = "the actions are not written yet")]

use bitcoin::BlockHash;
use bitcoin::block::Header;
use interfaces::chain::Chain;
use interfaces::net::{Net, PeerId};

use crate::block_sync::BlockSync;
use crate::error::Error;
use crate::machine::{Outcome, StateMachine};

#[derive(Debug, Clone, Copy)]
pub enum State {
    Idle,
    CheckingHeader,
    LocateHeaders,
    DownloadHeaders,
    DownloadBlocks,
}

#[derive(Debug, Clone, Copy)]
pub enum Event {
    AnnouncementDropped,
    HeadersAnnounced,
    ParentUnknown,
    MoreHeaders,
    CandidateFound,
    MoreBlocks,
    CandidateDropped,
}

/// The data of DownloadBlocks, found on its first entry.
struct Download {
    lca: BlockHash,
    /// The candidate's blocks after the LCA, in height order.
    blocks: Vec<BlockHash>,
}

pub struct StandardMachine<N, C> {
    cx: BlockSync<N, C>,
    state: State,
    /// The peer of the announcement being followed.
    peer: Option<PeerId>,
    /// CheckingHeader's announced headers.
    announced: Option<Vec<Header>>,
    /// H: the last announced header, and the candidate once its headers are stored.
    target: Option<BlockHash>,
    /// DownloadHeaders' headers collected.
    collected: Vec<Header>,
    download: Option<Download>,
}

impl<N: Net, C: Chain> StandardMachine<N, C> {
    pub fn new(cx: BlockSync<N, C>) -> Self {
        Self {
            cx,
            state: State::Idle,
            peer: None,
            announced: None,
            target: None,
            collected: Vec::new(),
            download: None,
        }
    }

    pub fn into_context(self) -> BlockSync<N, C> {
        self.cx
    }

    async fn idle(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn checking_header(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn locate_headers(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn download_headers(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }

    async fn download_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        todo!()
    }
}

impl<N: Net, C: Chain> StateMachine for StandardMachine<N, C> {
    const NAME: &'static str = "standard";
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
            State::Idle => self.idle().await,
            State::CheckingHeader => self.checking_header().await,
            State::LocateHeaders => self.locate_headers().await,
            State::DownloadHeaders => self.download_headers().await,
            State::DownloadBlocks => self.download_blocks().await,
        }
    }

    fn next(state: State, event: Event) -> Option<State> {
        use {Event::*, State::*};
        Some(match (state, event) {
            (Idle, AnnouncementDropped) => Idle,
            (Idle, HeadersAnnounced) => CheckingHeader,
            (Idle, _) => return None,
            (_, CandidateDropped) => Idle,
            (CheckingHeader, ParentUnknown) => LocateHeaders,
            (LocateHeaders | DownloadHeaders, MoreHeaders) => DownloadHeaders,
            (CheckingHeader | LocateHeaders | DownloadHeaders, CandidateFound) => DownloadBlocks,
            (DownloadBlocks, MoreBlocks) => DownloadBlocks,
            _ => return None,
        })
    }
}
