//! The standard machine (`docs/modules/block-sync/state-machines.md`, "Standard machine").

use std::mem;

use bitcoin::BlockHash;
use bitcoin::block::Header;
use bitcoin::encoding::decode_from_slice;
use bitcoin_p2p_messages::message::HeadersMessage;
use interfaces::chain::{Chain, ChainError};
use interfaces::net::{Net, PeerId};
use interfaces::queue::RoutedMessage;

use crate::active_chain::Fork;
use crate::block_sync::BlockSync;
use crate::error::Error;
use crate::machine::{Input, Mode, Outcome, StateMachine, Until};

/// Headers in one `headers` message.
const MAX_HEADERS: usize = 2000;

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
pub enum State {
    Idle,
    CheckingHeader,
    LocateHeaders,
    DownloadHeaders,
    DownloadBlocks,
}

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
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
    fork: Fork,
    /// Index in `fork.blocks` of the first block not yet asked for or found stored.
    next: usize,
}

pub struct StandardMachine<N, C> {
    cx: BlockSync<N, C>,
    state: State,
    /// The peer of the announcement being followed; set by Idle.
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

    pub fn context_mut(&mut self) -> &mut BlockSync<N, C> {
        &mut self.cx
    }

    pub fn into_context(self) -> BlockSync<N, C> {
        self.cx
    }

    async fn idle(&mut self) -> Result<Outcome<Event>, Error> {
        self.peer = None;
        self.announced = None;
        self.target = None;
        self.collected.clear();
        self.download = None;
        match self.cx.input.take() {
            None => Ok(Outcome::Wait(Until::Input)),
            Some(Input::Announcement(message)) => Ok(Outcome::Event(self.announced(message))),
        }
    }

    fn announced(&mut self, message: RoutedMessage) -> Event {
        // `net` decoded the payload before it pushed it, so this does not fail in practice.
        let Ok(headers) = decode_from_slice::<HeadersMessage>(&message.payload) else {
            return Event::AnnouncementDropped;
        };
        let headers: Vec<Header> = headers.into_headers().collect();
        if headers.is_empty() || self.contains_invalid(&headers) {
            return Event::AnnouncementDropped;
        }
        self.peer = Some(message.peer);
        self.announced = Some(headers);
        Event::HeadersAnnounced
    }

    async fn checking_header(&mut self) -> Result<Outcome<Event>, Error> {
        let headers = self.announced.take().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "announced headers",
        })?;
        let (Some(first), Some(last)) = (headers.first(), headers.last()) else {
            return Err(Error::MissingData {
                machine: Self::NAME,
                data: "announced headers",
            });
        };
        self.target = Some(last.block_hash());
        if self.cx.chain.header(first.prev_blockhash).await?.is_none() {
            return Ok(Outcome::Event(Event::ParentUnknown));
        }
        self.store_candidate(headers).await
    }

    async fn locate_headers(&mut self) -> Result<Outcome<Event>, Error> {
        self.collected.clear();
        let locator = self.cx.full_locator().await?;
        self.receive_headers(locator).await
    }

    async fn download_headers(&mut self) -> Result<Outcome<Event>, Error> {
        let last = self.collected.last().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "headers collected",
        })?;
        self.receive_headers(vec![last.block_hash()]).await
    }

    async fn download_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        let peer = self.peer.ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "peer",
        })?;
        if self.download.is_none() {
            let target = self.target.ok_or(Error::MissingData {
                machine: Self::NAME,
                data: "candidate",
            })?;
            let fork = self.cx.fork(target).await?;
            if fork
                .blocks
                .iter()
                .any(|hash| self.cx.invalid_blocks.contains(hash))
            {
                return Ok(Outcome::Event(Event::CandidateDropped));
            }
            self.download = Some(Download { fork, next: 0 });
        }
        let download = self.download.as_mut().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "download",
        })?;

        let mut batch = Vec::new();
        while batch.len() < self.cx.settings.blocks_per_request
            && let Some(&hash) = download.fork.blocks.get(download.next)
        {
            download.next += 1;
            let entry = self
                .cx
                .chain
                .header(hash)
                .await?
                .ok_or(ChainError::UnknownHeader)?;
            if !entry.has_block {
                batch.push(hash);
            }
        }
        let done = download.next == download.fork.blocks.len();

        if !batch.is_empty() {
            let Some(blocks) = self.cx.get_blocks(peer, batch).await else {
                return Ok(Outcome::Event(Event::CandidateDropped));
            };
            for block in blocks {
                let hash = block.block_hash();
                match self.cx.chain.store_block(block).await {
                    Ok(()) => {}
                    Err(ChainError::Mutated { .. }) => {
                        return Ok(Outcome::Event(Event::CandidateDropped));
                    }
                    Err(ChainError::Consensus { .. }) => {
                        self.cx.invalid_blocks.insert(hash);
                        return Ok(Outcome::Event(Event::CandidateDropped));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }

        if !done {
            return Ok(Outcome::Event(Event::MoreBlocks));
        }
        let download = self.download.take().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "download",
        })?;
        Ok(Outcome::ModeChange(Mode::Reorg(download.fork)))
    }

    /// LocateHeaders and DownloadHeaders: asks for the headers up to H after the locator.
    async fn receive_headers(&mut self, locator: Vec<BlockHash>) -> Result<Outcome<Event>, Error> {
        let peer = self.peer.ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "peer",
        })?;
        let target = self.target.ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "H",
        })?;
        let Some(headers) = self.cx.get_headers(peer, locator, target).await else {
            return Ok(Outcome::Event(Event::CandidateDropped));
        };
        let complete = headers
            .last()
            .is_some_and(|last| last.block_hash() == target);
        let full = headers.len() == MAX_HEADERS;
        self.collected.extend(headers);
        if complete {
            let headers = mem::take(&mut self.collected);
            self.store_candidate(headers).await
        } else if full {
            Ok(Outcome::Event(Event::MoreHeaders))
        } else {
            // H is no longer on the peer's chain.
            Ok(Outcome::Event(Event::CandidateDropped))
        }
    }

    /// Stores the headers up to H when they are valid and have more chain work than the tip.
    async fn store_candidate(&mut self, headers: Vec<Header>) -> Result<Outcome<Event>, Error> {
        if self.contains_invalid(&headers) {
            return Ok(Outcome::Event(Event::CandidateDropped));
        }
        let validated = match self.cx.chain.validate_headers(headers.clone()).await {
            Ok(validated) => validated,
            Err(ChainError::InvalidHeader { .. } | ChainError::NotConnected) => {
                return Ok(Outcome::Event(Event::CandidateDropped));
            }
            Err(error) => return Err(error.into()),
        };
        let tip = self.cx.chain.tip().await?;
        if validated.last_chain_work <= tip.chain_work {
            return Ok(Outcome::Event(Event::CandidateDropped));
        }
        self.cx.chain.store_headers(headers).await?;
        Ok(Outcome::Event(Event::CandidateFound))
    }

    fn contains_invalid(&self, headers: &[Header]) -> bool {
        headers
            .iter()
            .any(|header| self.cx.invalid_blocks.contains(&header.block_hash()))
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
