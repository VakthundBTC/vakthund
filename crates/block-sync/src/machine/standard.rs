//! The standard machine (`docs/modules/block-sync/state-machines.md`, "Standard machine").

use std::cmp::min;
use std::mem;
use std::time::Duration;

use bitcoin::block::Header;
use bitcoin::encoding::decode_from_slice;
use bitcoin::{BlockHash, BlockHeight};
use bitcoin_p2p_messages::message::{HeadersMessage, InventoryPayload};
use bitcoin_p2p_messages::message_blockdata::Inventory;
use interfaces::chain::{Chain, ChainError};
use interfaces::net::{Command, Net, PeerId};
use interfaces::queue::RoutedMessage;
use tokio::time::timeout;

use crate::context::{Context, ContextHolder};
use crate::error::Error;
use crate::machine::{Fork, Mode, Outcome, StateMachine};
use crate::{MAX_HEADERS, locator_heights};

/// How long Idle waits for an announcement before the loop gets control.
const ANNOUNCEMENT_WAIT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
pub enum State {
    Idle,
    LocateHeaders,
    DownloadHeaders,
    DownloadBlocks,
}

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
pub enum Event {
    NoAnnouncement,
    AnnouncementDropped,
    HeadersRequired,
    MoreHeaders,
    CandidateFound,
    MoreBlocks,
    CandidateDropped,
}

pub struct StandardMachine<N, C> {
    ctx: Context<N, C>,
    /// The peer of the announcement being followed.
    peer: Option<PeerId>,
    /// The announced block hash, and the candidate once its headers are stored.
    target: Option<BlockHash>,
    /// DownloadHeaders' headers collected.
    collected: Vec<Header>,
    /// The candidate's LCA, from `fork`.
    fork_lca: Option<BlockHash>,
    /// The candidate's blocks after the LCA, in height order.
    blocks_to_download: Vec<BlockHash>,
    /// How many of `blocks_to_download` are stored: DownloadBlocks continues from there.
    downloaded: usize,
    /// State machine state
    state: State,
}

impl<N: Net, C: Chain> StandardMachine<N, C> {
    /// Starts in Idle.
    pub fn new(ctx: Context<N, C>) -> Self {
        Self {
            ctx,
            peer: None,
            target: None,
            collected: Vec::new(),
            fork_lca: None,
            blocks_to_download: Vec::new(),
            downloaded: 0,
            state: State::Idle,
        }
    }

    fn peer(&self) -> Result<PeerId, Error> {
        self.peer.ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "peer",
        })
    }

    fn target(&self) -> Result<BlockHash, Error> {
        self.target.ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "target",
        })
    }

    fn lca(&self) -> Result<BlockHash, Error> {
        self.fork_lca.ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "lca",
        })
    }

    async fn idle(&mut self) -> Result<Outcome<Event>, Error> {
        self.peer = None;
        self.target = None;
        self.collected.clear();
        self.fork_lca = None;
        self.blocks_to_download.clear();
        self.downloaded = 0;

        let Ok(message) = timeout(ANNOUNCEMENT_WAIT, self.ctx.announcements.recv()).await else {
            return Ok(Outcome::Event(Event::NoAnnouncement));
        };

        self.announced(message.ok_or(Error::QueueClosed)?).await
    }

    async fn announced(&mut self, message: RoutedMessage) -> Result<Outcome<Event>, Error> {
        match message.command {
            Command::Headers => self.announced_headers(message).await,
            Command::Inv => self.announced_block_hash(message).await,
            _ => Ok(Outcome::Event(Event::AnnouncementDropped)),
        }
    }

    async fn announced_headers(&mut self, message: RoutedMessage) -> Result<Outcome<Event>, Error> {
        // `net` decoded the payload before it pushed it, so this does not fail in practice.
        let Ok(headers) = decode_from_slice::<HeadersMessage>(&message.payload) else {
            return Ok(Outcome::Event(Event::AnnouncementDropped));
        };

        let headers: Vec<Header> = headers.into_headers().collect();
        if headers.is_empty() || self.contains_invalid(headers.iter().map(Header::block_hash)) {
            return Ok(Outcome::Event(Event::AnnouncementDropped));
        }

        let Some(first) = headers.first() else {
            return Ok(Outcome::Event(Event::AnnouncementDropped));
        };

        let Some(last) = headers.last() else {
            return Ok(Outcome::Event(Event::AnnouncementDropped));
        };

        self.peer = Some(message.peer);
        self.target = Some(last.block_hash());

        if self.ctx.chain.header(first.prev_blockhash).await?.is_none() {
            return Ok(Outcome::Event(Event::HeadersRequired));
        }

        self.store_candidate(headers).await
    }

    /// Follow the last relevant MSG_BLOCK with one locator for the batch.
    async fn announced_block_hash(
        &mut self,
        message: RoutedMessage,
    ) -> Result<Outcome<Event>, Error> {
        let Ok(inventory) = decode_from_slice::<InventoryPayload>(&message.payload) else {
            return Ok(Outcome::Event(Event::AnnouncementDropped));
        };

        let tip = self.ctx.chain.tip().await?;
        for item in inventory.0.into_iter().rev() {
            let Inventory::Block(hash) = item else {
                continue;
            };
            if self.ctx.invalid_blocks.contains(&hash) {
                continue;
            }
            // Skip stale announcements queued during IBD. A higher-work header may
            // still need its block downloaded after a failed attempt.
            if let Some(entry) = self.ctx.chain.header(hash).await?
                && entry.chain_work <= tip.chain_work
            {
                continue;
            }

            self.peer = Some(message.peer);
            self.target = Some(hash);
            return Ok(Outcome::Event(Event::HeadersRequired));
        }
        Ok(Outcome::Event(Event::AnnouncementDropped))
    }

    /// LocateHeaders: asks for the headers up to `target` after a full locator of the active chain
    /// (`docs/flows/mode-standard.md`, "Block locator").
    async fn locate_headers(&mut self) -> Result<Outcome<Event>, Error> {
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

    /// Downloads and stores the candidate's blocks after the LCA, one batch per call.
    ///
    /// Up to `blocks_per_request` missing blocks after the cursor are requested from the peer and
    /// stored; blocks already stored are skipped. `ModeChange` to reorg mode once every block is
    /// stored.
    ///
    /// Assumes every candidate header is stored.
    async fn download_blocks(&mut self) -> Result<Outcome<Event>, Error> {
        // Form batch: go through the blocks after the cursor and check which we should download.
        // Collect up to `blocks_per_request`. `end` indicates where we stopped.
        let begin = self.downloaded;
        let mut end = begin;

        let batch_size = min(
            self.ctx.config.blocks_per_request.get(),
            self.blocks_to_download.len() - begin,
        );

        let mut batch = Vec::with_capacity(batch_size);

        while let Some(&hash) = self.blocks_to_download.get(end) {
            let entry = self
                .ctx
                .chain
                .header(hash)
                .await?
                .ok_or(ChainError::UnknownHeader)?;

            if !entry.has_block {
                if batch.len() >= batch_size {
                    break; // Can not download more, stop iterating
                }
                batch.push(hash);
            }

            end += 1;
        }

        if !batch.is_empty() {
            let Some(blocks) = self.ctx.get_blocks(self.peer()?, batch).await else {
                return Ok(Outcome::Event(Event::CandidateDropped));
            };

            for block in blocks {
                match self.ctx.chain.store_block(block).await {
                    Ok(()) => {}
                    Err(ChainError::InvalidBlock { .. }) => {
                        return Ok(Outcome::Event(Event::CandidateDropped));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }

        self.downloaded = end;

        if end < self.blocks_to_download.len() {
            return Ok(Outcome::Event(Event::MoreBlocks));
        }

        Ok(Outcome::ModeChange(Mode::Reorg(Fork {
            lca: self.lca()?,
            blocks: mem::take(&mut self.blocks_to_download),
        })))
    }

    /// LocateHeaders and DownloadHeaders: asks for the headers up to `target` after the locator.
    async fn receive_headers(&mut self, locator: Vec<BlockHash>) -> Result<Outcome<Event>, Error> {
        let target = self.target()?;

        let Some(headers) = self.ctx.get_headers(self.peer()?, locator, target).await else {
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
            // `target` is no longer on the peer's chain.
            Ok(Outcome::Event(Event::CandidateDropped))
        }
    }

    /// Stores the headers up to `target` when they are valid and have more chain work than the tip.
    async fn store_candidate(&mut self, headers: Vec<Header>) -> Result<Outcome<Event>, Error> {
        if self.contains_invalid(headers.iter().map(Header::block_hash)) {
            return Ok(Outcome::Event(Event::CandidateDropped));
        }

        let tip = self.ctx.chain.tip().await?;

        if let Err(error) = self
            .ctx
            .chain
            .store_headers(headers, Some(tip.chain_work))
            .await
        {
            return match error {
                ChainError::InvalidHeader { .. }
                | ChainError::NotConnected
                | ChainError::NotEnoughWork(..) => Ok(Outcome::Event(Event::CandidateDropped)),
                _ => Err(error.into()),
            };
        }

        self.fork(self.target()?).await?;

        // Blocks below the headers may have been found invalid after they were stored.
        if self.contains_invalid(self.blocks_to_download.iter().copied()) {
            return Ok(Outcome::Event(Event::CandidateDropped));
        }

        Ok(Outcome::Event(Event::CandidateFound))
    }

    fn contains_invalid(&self, hashes: impl IntoIterator<Item = BlockHash>) -> bool {
        hashes
            .into_iter()
            .any(|hash| self.ctx.invalid_blocks.contains(&hash))
    }

    /// Walks back from the candidate with `chain.header` to the first header of the active chain:
    /// the LCA. A header above the tip is not on the active chain.
    async fn fork(&mut self, candidate: BlockHash) -> Result<(), Error> {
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
            self.blocks_to_download.push(entry.header.block_hash());
            entry = self
                .ctx
                .chain
                .header(entry.header.prev_blockhash)
                .await?
                .ok_or(ChainError::UnknownHeader)?;
        }

        self.blocks_to_download.reverse();

        self.fork_lca = Some(entry.header.block_hash());
        Ok(())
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
            State::LocateHeaders => self.locate_headers().await,
            State::DownloadHeaders => self.download_headers().await,
            State::DownloadBlocks => self.download_blocks().await,
        }
    }

    fn next(state: State, event: Event) -> Option<State> {
        use {Event::*, State::*};
        Some(match (state, event) {
            (Idle, NoAnnouncement | AnnouncementDropped) => Idle,
            (_, CandidateDropped) => Idle,
            (Idle, HeadersRequired) => LocateHeaders,
            (LocateHeaders | DownloadHeaders, MoreHeaders) => DownloadHeaders,
            (Idle | LocateHeaders | DownloadHeaders, CandidateFound) => DownloadBlocks,
            (DownloadBlocks, MoreBlocks) => DownloadBlocks,
            _ => return None,
        })
    }
}

impl<N: Net, C: Chain> ContextHolder<N, C> for StandardMachine<N, C> {
    fn into_context(self) -> Context<N, C> {
        self.ctx
    }
}
