//! The IBD machine (`docs/modules/block-sync/state-machines.md`, "IBD machine").

use std::cmp::min;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use bitcoin::block::Header;
use bitcoin::pow::Work;
use bitcoin::{BlockHash, BlockHeight};
use bitcoin_p2p_messages::ServiceFlags;
use interfaces::chain::{Chain, ChainError, Tip};
use interfaces::net::{Net, PeerId, PeerState};

use crate::block_sync::BlockSync;
use crate::error::Error;
use crate::machine::{Mode, Outcome, StateMachine, Until};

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

/// The header chain IBD syncs to. Kept when the sync peer changes.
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
        Candidate {
            base: tip.hash,
            base_height: tip.height,
            headers: Vec::new(),
            chain_work: tip.chain_work,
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

    /// A peer without a failure first, then the one whose temporary failure is the oldest.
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

        // Find the first peer with latest failure time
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

    async fn locate_headers(&mut self) -> Result<Outcome<Event>, Error> {
        let mut locator: Vec<BlockHash> =
            self.candidate.headers.last().copied().into_iter().collect();
        locator.extend(self.cx.full_locator().await?);

        let Some(headers) = self.cx.get_headers(self.peer()?, locator, ZERO_HASH).await else {
            return Ok(self.fail(Failure::Temporary(Instant::now())));
        };

        if let Some(first) = headers.first() {
            self.leave_at(first.prev_blockhash).await?;
        }

        self.add_headers(headers).await
    }

    async fn headers_download(&mut self) -> Result<Outcome<Event>, Error> {
        let last = self
            .candidate
            .headers
            .last()
            .copied()
            .unwrap_or(self.candidate.base);

        let Some(headers) = self
            .cx
            .get_headers(self.peer()?, vec![last], ZERO_HASH)
            .await
        else {
            return Ok(self.fail(Failure::Temporary(Instant::now())));
        };

        self.add_headers(headers).await
    }

    async fn blocks_download(&mut self) -> Result<Outcome<Event>, Error> {
        // where the tip is compared to our candidate headers
        let begin = self.rewind_to_candidate().await?;
        let mut end = begin;

        // Form batch: go through the candidate headers and check which we should download.
        // Collect up to `blocks_per_request`. `end` indicates where we stopped.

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

    /// The parent of the first header of an answer is where the peer's chain leaves ours: on
    /// the active chain it becomes the base, among the candidate's headers the candidate is cut
    /// after it. A parent that is not stored is left to `validate_headers`.
    async fn leave_at(&mut self, parent: BlockHash) -> Result<(), Error> {
        let Some(entry) = self.cx.chain.header(parent).await? else {
            return Ok(());
        };

        // Does parent belong to our active chain?
        if self.cx.is_active(&entry).await? {
            // Yes, then – change candidate
            self.candidate = Candidate {
                base: parent,
                base_height: entry.height,
                headers: Vec::new(),
                chain_work: entry.chain_work,
            };

            return Ok(());
        }

        // Is parent in candidate headers?
        if let Some(index) = self
            .candidate
            .headers
            .iter()
            .position(|hash| *hash == parent)
        {
            // Yes, then – keep only headers up to and including the parent
            self.candidate.headers.truncate(index + 1);
            self.candidate.chain_work = entry.chain_work;
            return Ok(());
        }

        // On a side chain that is neither: the candidate is the parent's own fork.
        let fork = self.cx.fork(parent).await?;

        // Get LCA header by block hash
        let base = self
            .cx
            .chain
            .header(fork.lca)
            .await?
            .ok_or(ChainError::UnknownHeader)?;

        // This LCA becomes candidate's best, and its headers are lca+1 … parent.
        self.candidate = Candidate {
            base: fork.lca,
            base_height: base.height,
            headers: fork.blocks,
            chain_work: entry.chain_work,
        };

        Ok(())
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

            self.candidate.headers.extend(hashes);
            self.candidate.chain_work = validated.last_chain_work;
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

    /// Returns how many of the candidate's headers are connected. A tip that is not one of them is
    /// disconnected down to the base first.
    async fn rewind_to_candidate(&self) -> Result<usize, Error> {
        let mut tip = self.cx.chain.tip().await?;

        if tip.hash == self.candidate.base {
            return Ok(0);
        }

        // The base MUST belong to active chain, so any other tip is above it.
        if tip.height.to_u32() <= self.candidate.base_height.to_u32() {
            return Err(Error::Inconsistent {
                machine: Self::NAME,
                what: "base on the active chain",
            });
        }

        let offset = (tip.height.to_u32() - self.candidate.base_height.to_u32()) as usize;

        // Is tip in our candidate headers?
        if self.candidate.headers.get(offset - 1) == Some(&tip.hash) {
            return Ok(offset);
        }

        // Candidate creates a fork. Disconnect tip until it meets candidate base
        while tip.hash != self.candidate.base {
            tip = self.cx.chain.disconnect_tip().await?;
        }

        Ok(0)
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
