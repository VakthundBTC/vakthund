//! The IBD machine (`docs/modules/block-sync/state-machines.md`, "IBD machine").

use std::cmp::min;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::active_chain::locator_heights;
use crate::block_sync::BlockSync;
use crate::error::Error;
use crate::machine::{Mode, Outcome, StateMachine, Until};
use bitcoin::block::Header;
use bitcoin::pow::Work;
use bitcoin::{BlockHash, BlockHeight};
use bitcoin_p2p_messages::ServiceFlags;
use interfaces::chain::{Chain, ChainError, Tip};
use interfaces::net::{Net, PeerId, PeerState};

/// Headers in one `headers` message.
const MAX_HEADERS: usize = 2000;
/// How long ChoosePeer waits before it looks for a peer again.
const PEER_WAIT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
pub enum State {
    ChoosePeer,
    LocateHeaders,
    HeadersDownload,
    BlocksDownload,
}

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
pub enum Event {
    PeerChosen,
    MoreHeaders,
    HeadersDone,
    MoreBlocks,
    SyncPeerFailed,
}

#[derive(Clone, Copy)]
enum Failure {
    Temporary(Instant),
    Permanent,
}

/// The header chain IBD syncs to.
///
/// The candidate starts at a block of the active chain, the base, and lists the stored headers
/// after it, so header `i` is at height `base_height + 1 + i`. It is kept when the sync peer
/// changes: LocateHeaders builds its locator over the candidate's chain, so a new sync peer
/// continues from where its chain meets the candidate. The candidate is cut after that block, or
/// restarts there when it is on the active chain below the base. BlocksDownload connects its
/// blocks in order, after disconnecting a tip that is on a fork the candidate leaves.
struct Candidate {
    /// A block of the active chain.
    base: BlockHash,
    base_height: BlockHeight,
    /// The stored headers after the base, in order.
    headers: Vec<BlockHash>,
    /// Of the last header, or of the base when there is none.
    chain_work: Work,
}

impl From<Tip> for Candidate {
    fn from(tip: Tip) -> Self {
        Candidate::new(tip.hash, tip.height, tip.chain_work)
    }
}

impl Candidate {
    /// A candidate with no headers, starting at a block of the active chain.
    fn new(base: BlockHash, base_height: BlockHeight, chain_work: Work) -> Self {
        Candidate {
            base,
            base_height,
            headers: Vec::new(),
            chain_work,
        }
    }

    /// Where the next headers attach: the last header, or the base when there is none.
    fn last(&self) -> BlockHash {
        self.headers.last().copied().unwrap_or(self.base)
    }

    /// How many of the headers are at or below the block, if the block is the base or one of the
    /// headers. For the tip, this is how many of the candidate's blocks are connected.
    ///
    /// `height` MUST be the block's own height: it picks the one header to compare. A wrong one
    /// makes the block look absent.
    fn position(&self, hash: BlockHash, height: BlockHeight) -> Option<usize> {
        if hash == self.base {
            return Some(0);
        }

        if height <= self.base_height {
            return None;
        }

        let offset = (height.to_u32() - self.base_height.to_u32()) as usize;
        (self.headers.get(offset - 1) == Some(&hash)).then_some(offset)
    }

    /// The block before one of the headers: the previous header, or the base for the first.
    fn parent(&self, hash: BlockHash) -> Option<BlockHash> {
        let index = self.headers.iter().position(|header| *header == hash)?;

        if index == 0 {
            return Some(self.base);
        }

        Some(self.headers[index - 1])
    }

    /// Appends stored headers that extend the last one. `chain_work` is of the new last header.
    fn extend(&mut self, hashes: impl IntoIterator<Item = BlockHash>, chain_work: Work) {
        self.headers.extend(hashes);
        self.chain_work = chain_work;
    }

    /// Drops the headers after the block, if the block is the base or one of the headers.
    /// `chain_work` is of that block, the new last one. Returns whether the candidate has it.
    fn cut_after(&mut self, hash: BlockHash, chain_work: Work) -> bool {
        if hash == self.base {
            self.headers.clear();
            self.chain_work = chain_work;
            return true;
        }

        let Some(index) = self.headers.iter().position(|h| h == &hash) else {
            return false;
        };

        self.headers.truncate(index + 1);
        self.chain_work = chain_work;
        true
    }

    fn height(&self) -> u32 {
        self.base_height.to_u32() + self.headers.len() as u32
    }

    fn header_by_height(&self, height: u32) -> Option<BlockHash> {
        let base = self.base_height.to_u32();
        match height.checked_sub(base)? {
            0 => Some(self.base),
            offset => self.headers.get(offset as usize - 1).copied(),
        }
    }
}

pub struct IbdMachine<N, C> {
    cx: BlockSync<N, C>,
    state: State,
    candidate: Candidate,
    /// Kept for the whole IBD.
    failures: HashMap<PeerId, Failure>,
    sync_peer: Option<PeerId>,
}

impl<N: Net, C: Chain> IbdMachine<N, C> {
    pub async fn new(cx: BlockSync<N, C>) -> Result<Self, Error> {
        let tip = cx.chain.tip().await?;

        Ok(Self {
            cx,
            state: State::ChoosePeer,
            failures: HashMap::new(),
            candidate: tip.into(),
            sync_peer: None,
        })
    }

    pub fn context_mut(&mut self) -> &mut BlockSync<N, C> {
        &mut self.cx
    }

    pub fn into_context(self) -> BlockSync<N, C> {
        self.cx
    }

    /// ChoosePeer: picks the sync peer among the connected peers with `NODE_NETWORK` and
    /// `NODE_WITNESS`. A peer without a failure first, then the one whose temporary failure is
    /// the oldest; a peer with a permanent failure is never chosen. With no peer to choose, waits
    /// `PEER_WAIT` and runs again.
    async fn choose_peer(&mut self) -> Result<Outcome<Event>, Error> {
        let peers = self
            .cx
            .net
            .get_peers(
                Some(PeerState::Connected),
                Some(ServiceFlags::NETWORK | ServiceFlags::WITNESS),
            )
            .await?;

        // Find the first peer with no known fails
        let chosen_active_index = peers
            .iter()
            .position(|peer| !self.failures.contains_key(&peer.id));

        if let Some(index) = chosen_active_index {
            self.sync_peer = Some(peers[index].id);
            return Ok(Outcome::Event(Event::PeerChosen));
        }

        // Find the first peer with the oldest failure time
        let chosen_temporary_failed = peers
            .iter()
            .filter_map(|peer| match self.failures.get(&peer.id) {
                Some(Failure::Temporary(time)) => Some((*time, peer.id)),
                _ => None,
            })
            .min_by_key(|(time, _)| *time);

        if let Some((_, peer_id)) = chosen_temporary_failed {
            self.sync_peer = Some(peer_id);
            return Ok(Outcome::Event(Event::PeerChosen));
        }

        Ok(Outcome::Wait(Until::Delay(PEER_WAIT)))
    }

    fn peer(&self) -> Result<PeerId, Error> {
        self.sync_peer.ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "sync peer",
        })
    }

    /// Finds where the new sync peer's chain meets the candidate, and continues the
    /// candidate from there with the peer's first answer.
    ///
    /// The locator runs over the candidate's chain: its headers, then the active chain at and
    /// below the base. The peer answers after the first locator hash on its best chain, and `net`
    /// accepts only an answer whose first parent is in the locator. So that parent is either
    /// - the base or one of the candidate's headers, and the candidate is cut after it;
    /// - or an active-chain block below the base, and the candidate restarts there.
    ///
    /// An empty answer changes nothing.
    ///
    /// Assumes the base is on the active chain, so every locator hash is stored.
    async fn locate_headers(&mut self) -> Result<Outcome<Event>, Error> {
        // Build locator based on our candidate headers
        let locator_heights = locator_heights(self.candidate.height());
        let mut locator: Vec<BlockHash> = Vec::with_capacity(locator_heights.len());

        for height in locator_heights {
            let header = if let Some(header) = self.candidate.header_by_height(height) {
                header
            } else {
                self.cx
                    .chain
                    .header_at(BlockHeight::from_u32(height))
                    .await?
                    .ok_or(ChainError::UnknownHeader)?
                    .header
                    .block_hash()
            };

            locator.push(header);
        }

        let Some(headers) = self.cx.get_headers(self.peer()?, locator, ZERO_HASH).await else {
            return Ok(self.fail(Failure::Temporary(Instant::now())));
        };

        // Check if we have to change the candidate
        if let Some(first) = headers.first() {
            // Must be stored as it either from active chain or candidate headers
            let entry = self
                .cx
                .chain
                .header(first.prev_blockhash)
                .await?
                .ok_or(ChainError::UnknownHeader)?;

            // Either cut candidate or update it with new base and empty headers
            if !self
                .candidate
                .cut_after(first.prev_blockhash, entry.chain_work)
            {
                // An active-chain block below the base.
                self.candidate =
                    Candidate::new(first.prev_blockhash, entry.height, entry.chain_work);
            }
        }

        self.add_headers(headers).await
    }

    /// Asks the sync peer for the headers after the candidate's last one and adds
    /// them, until an answer has fewer than 2000 headers.
    ///
    /// `net` accepts only an answer whose first parent is the candidate's last header, so every
    /// answer extends the candidate. A peer that no longer has that header on its best chain gives
    /// no such answer: the request times out, and the peer fails temporarily.
    ///
    /// Assumes LocateHeaders ran for this sync peer, so the peer knows the candidate's last header.
    async fn headers_download(&mut self) -> Result<Outcome<Event>, Error> {
        let last = self.candidate.last();

        let Some(headers) = self
            .cx
            .get_headers(self.peer()?, vec![last], ZERO_HASH)
            .await
        else {
            return Ok(self.fail(Failure::Temporary(Instant::now())));
        };

        self.add_headers(headers).await
    }

    /// Downloads and connects the candidate's blocks, one batch per call.
    ///
    /// A tip that is neither the base nor one of the candidate's headers is on a fork the candidate
    /// leaves: it is disconnected down to the base first. Then up to `blocks_per_request` missing
    /// blocks after the tip are requested and stored, and the stored blocks after the tip, up to
    /// the next missing one, are connected in order. `ModeChange` to standard mode once the
    /// candidate's last block is connected.
    ///
    /// Assumes the base is on the active chain and that every candidate header is stored.
    async fn blocks_download(&mut self) -> Result<Outcome<Event>, Error> {
        // where the tip is compared to our candidate headers
        let tip = self.cx.chain.tip().await?;

        if tip.height < self.candidate.base_height {
            // Should never happen
            return Err(Error::Inconsistent {
                machine: Self::NAME,
                what: "tip at or below the candidate's base",
            });
        }

        // check two cases: tip is among candidate headers or candidate base points to earlier fork
        let begin = if let Some(offset) = self.candidate.position(tip.hash, tip.height) {
            offset
        } else {
            // Candidate creates a fork. Disconnect tip until it meets candidate base
            while self.cx.chain.disconnect_tip().await?.hash != self.candidate.base {}
            0
        };

        // Form batch: go through the candidate headers and check which we should download.
        // Collect up to `blocks_per_request`. `end` indicates where we stopped.

        let mut end = begin;

        let batch_size = min(
            self.cx.settings.blocks_per_request,
            self.candidate.headers.len() - begin,
        );

        let mut batch = Vec::with_capacity(batch_size);

        while let Some(&header) = self.candidate.headers.get(end) {
            let entry = self
                .cx
                .chain
                .header(header)
                .await?
                .ok_or(ChainError::UnknownHeader)?;

            if !entry.has_block {
                if batch.len() >= batch_size {
                    break; // Can not download more, stop iterating
                }
                // otherwise - add to the batch
                batch.push(header);
            }

            end += 1;
        }

        // Download blocks
        if !batch.is_empty() {
            let Some(blocks) = self.cx.get_blocks(self.peer()?, batch).await else {
                return Ok(self.fail(Failure::Temporary(Instant::now())));
            };

            for block in blocks {
                let hash = block.block_hash();
                match self.cx.chain.store_block(block).await {
                    Ok(()) => {}
                    Err(ChainError::Mutated { .. }) => return Ok(self.fail(Failure::Permanent)),
                    Err(ChainError::Consensus { .. }) => return self.invalid_block(hash).await,
                    Err(error) => return Err(error.into()),
                }
            }
        }

        // Connect blocks we have stored data for
        for &header in &self.candidate.headers[begin..end] {
            match self.cx.chain.connect_block(header).await {
                Ok(_) => {}
                Err(ChainError::Consensus { .. }) => return self.invalid_block(header).await,
                Err(error) => return Err(error.into()),
            }
        }

        if end < self.candidate.headers.len() {
            Ok(Outcome::Event(Event::MoreBlocks))
        } else {
            Ok(Outcome::ModeChange(Mode::Standard))
        }
    }

    /// Validates and stores an answer, and adds it to the candidate.
    async fn add_headers(&mut self, headers: Vec<Header>) -> Result<Outcome<Event>, Error> {
        let full = headers.len() == MAX_HEADERS;

        if !headers.is_empty() {
            let hashes: Vec<BlockHash> = headers.iter().map(Header::block_hash).collect();

            let validated = match self.cx.chain.store_headers(headers.clone(), None).await {
                Ok(validated) => validated,
                Err(ChainError::InvalidHeader { .. } | ChainError::NotConnected) => {
                    return Ok(self.fail(Failure::Permanent));
                }
                Err(error) => return Err(error.into()),
            };

            self.candidate
                .extend(hashes.into_iter(), validated.last_chain_work);
        }

        if full {
            return Ok(Outcome::Event(Event::MoreHeaders));
        }

        if self.candidate.chain_work <= self.cx.settings.minimum_chain_work {
            // The sync peer is behind.
            return Ok(self.fail(Failure::Temporary(Instant::now())));
        }

        Ok(Outcome::Event(Event::HeadersDone))
    }

    /// A block invalid by consensus: the candidate is cut before it, and the sync peer fails
    /// permanently.
    async fn invalid_block(&mut self, hash: BlockHash) -> Result<Outcome<Event>, Error> {
        self.cx.invalid_blocks.insert(hash);
        if let Some(index) = self
            .candidate
            .headers
            .iter()
            .position(|header| *header == hash)
        {
            self.candidate.headers.truncate(index);
            let last = self
                .candidate
                .headers
                .last()
                .copied()
                .unwrap_or(self.candidate.base);
            let entry = self
                .cx
                .chain
                .header(last)
                .await?
                .ok_or(ChainError::UnknownHeader)?;
            self.candidate.chain_work = entry.chain_work;
        }
        Ok(self.fail(Failure::Permanent))
    }

    /// Records the sync peer's failure.
    fn fail(&mut self, failure: Failure) -> Outcome<Event> {
        if let Some(peer) = self.sync_peer.take() {
            self.failures.insert(peer, failure);
        }
        Outcome::Event(Event::SyncPeerFailed)
    }
}

/// The stop hash of a `getheaders` that asks for as many headers as allowed.
const ZERO_HASH: BlockHash = BlockHash::from_byte_array([0; 32]);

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
            (ChoosePeer, PeerChosen) => LocateHeaders,
            (LocateHeaders | HeadersDownload, MoreHeaders) => HeadersDownload,
            (LocateHeaders | HeadersDownload, HeadersDone) => BlocksDownload,
            (BlocksDownload, MoreBlocks) => BlocksDownload,
            (LocateHeaders | HeadersDownload | BlocksDownload, SyncPeerFailed) => ChoosePeer,
            _ => return None,
        })
    }
}
