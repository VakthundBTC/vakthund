//! The standard machine (`docs/modules/block-sync/state-machines.md`, "Standard machine").

use std::mem;

use bitcoin::block::Header;
use bitcoin::encoding::decode_from_slice;
use bitcoin::{BlockHash, BlockHeight};
use bitcoin_p2p_messages::message::HeadersMessage;
use interfaces::chain::{Chain, ChainError};
use interfaces::net::{Net, PeerId};
use interfaces::queue::RoutedMessage;

use crate::context::{Context, ContextHolder};
use crate::error::Error;
use crate::locator_heights;
use crate::machine::{Fork, Input, Mode, Outcome, StateMachine, Until};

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
    ctx: Context<N, C>,
    /// The peer of the announcement being followed; set by Idle.
    peer: Option<PeerId>,
    /// CheckingHeader's announced headers.
    announced: Option<Vec<Header>>,
    /// H: the last announced header, and the candidate once its headers are stored.
    target: Option<BlockHash>,
    /// DownloadHeaders' headers collected.
    collected: Vec<Header>,
    download: Option<Download>,

    /// State machine state
    state: State,
}

impl<N: Net, C: Chain> StandardMachine<N, C> {
    /// Starts in Idle.
    pub fn new(ctx: Context<N, C>) -> Self {
        Self {
            ctx,
            state: State::Idle,
            peer: None,
            announced: None,
            target: None,
            collected: Vec::new(),
            download: None,
        }
    }

    async fn idle(&mut self) -> Result<Outcome<Event>, Error> {
        self.peer = None;
        self.announced = None;
        self.target = None;
        self.collected.clear();
        self.download = None;
        match self.ctx.input.take() {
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
        if self.ctx.chain.header(first.prev_blockhash).await?.is_none() {
            return Ok(Outcome::Event(Event::ParentUnknown));
        }
        self.store_candidate(headers).await
    }

    /// LocateHeaders: asks for the headers up to H after a full locator of the active chain
    /// (`docs/flows/mode-standard.md`, "Block locator").
    async fn locate_headers(&mut self) -> Result<Outcome<Event>, Error> {
        self.collected.clear();
        let tip = self.ctx.chain.tip().await?;
        let locator_heights = locator_heights(tip.height.to_u32());
        let mut locator = Vec::with_capacity(locator_heights.len());

        for height in locator_heights {
            let entry = self
                .ctx
                .chain
                .header_at(BlockHeight::from_u32(height))
                .await?
                .ok_or(ChainError::UnknownHeader)?;

            locator.push(entry.header.block_hash());
        }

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
            let fork = self.fork(target).await?;
            if fork
                .blocks
                .iter()
                .any(|hash| self.ctx.invalid_blocks.contains(hash))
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
        while batch.len() < self.ctx.settings.blocks_per_request
            && let Some(&hash) = download.fork.blocks.get(download.next)
        {
            download.next += 1;
            let entry = self
                .ctx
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
            let Some(blocks) = self.ctx.get_blocks(peer, batch).await else {
                return Ok(Outcome::Event(Event::CandidateDropped));
            };
            for block in blocks {
                let hash = block.block_hash();
                match self.ctx.chain.store_block(block).await {
                    Ok(()) => {}
                    Err(ChainError::Mutated { .. }) => {
                        return Ok(Outcome::Event(Event::CandidateDropped));
                    }
                    Err(ChainError::Consensus { .. }) => {
                        self.ctx.invalid_blocks.insert(hash);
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
        let Some(headers) = self.ctx.get_headers(peer, locator, target).await else {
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

        let tip = self.ctx.chain.tip().await?;

        if let Err(error) = self
            .ctx
            .chain
            .store_headers(headers.clone(), Some(tip.chain_work))
            .await
        {
            return match error {
                ChainError::InvalidHeader { .. }
                | ChainError::NotConnected
                | ChainError::NotEnoughWork(..) => Ok(Outcome::Event(Event::CandidateDropped)),
                _ => Err(error.into()),
            };
        }

        Ok(Outcome::Event(Event::CandidateFound))
    }

    fn contains_invalid(&self, headers: &[Header]) -> bool {
        headers
            .iter()
            .any(|header| self.ctx.invalid_blocks.contains(&header.block_hash()))
    }

    /// Walks back from the candidate with `chain.header` to the first header of the active chain:
    /// the LCA. A header above the tip is not on the active chain.
    async fn fork(&self, candidate: BlockHash) -> Result<Fork, Error> {
        let mut blocks = Vec::new();

        let mut entry = self
            .ctx
            .chain
            .header(candidate)
            .await?
            .ok_or(ChainError::UnknownHeader)?;

        loop {
            let active = self.ctx.chain.header_at(entry.height).await?;
            if active.is_some_and(|active| active.header == entry.header) {
                break;
            }
            blocks.push(entry.header.block_hash());
            entry = self
                .ctx
                .chain
                .header(entry.header.prev_blockhash)
                .await?
                .ok_or(ChainError::UnknownHeader)?;
        }

        blocks.reverse();
        Ok(Fork {
            lca: entry.header.block_hash(),
            blocks,
        })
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

impl<N: Net, C: Chain> ContextHolder<N, C> for StandardMachine<N, C> {
    fn context_mut(&mut self) -> &mut Context<N, C> {
        &mut self.ctx
    }

    fn into_context(self) -> Context<N, C> {
        self.ctx
    }
}
