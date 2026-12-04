//! The IBD machine (`docs/modules/block-sync/state-machines.md`, "IBD machine").

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bitcoin::block::Header;
use bitcoin::pow::Work;
use bitcoin::{BlockHash, BlockHeight};
use bitcoin_p2p_messages::ServiceFlags;
use interfaces::chain::{Chain, ChainError};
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

    /// A peer without a failure first, then the one whose temporary failure is the oldest.
    async fn choose_peer(&mut self) -> Result<Outcome<Event>, Error> {
        let peers = self.cx.net.get_peers(Some(PeerState::Connected)).await?;
        let chosen = peers
            .iter()
            .filter(|peer| {
                peer.features.as_ref().is_some_and(|features| {
                    features.services.has(ServiceFlags::NETWORK)
                        && features.services.has(ServiceFlags::WITNESS)
                })
            })
            .filter_map(|peer| match self.failures.get(&peer.id) {
                None => Some((None, peer.id)),
                Some(Failure::Temporary(time)) => Some((Some(*time), peer.id)),
                Some(Failure::Permanent) => None,
            })
            .min_by_key(|(failed, _)| *failed)
            .map(|(_, id)| id);
        match chosen {
            Some(id) => {
                self.sync_peer = Some(id);
                Ok(Outcome::Event(Event::PeerChosen))
            }
            None => Ok(Outcome::Wait(Until::Delay(PEER_WAIT))),
        }
    }

    async fn locate_headers(&mut self) -> Result<Outcome<Event>, Error> {
        let peer = self.sync_peer.ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "sync peer",
        })?;
        if self.candidate.is_none() {
            let tip = self.cx.chain.tip().await?;
            self.candidate = Some(Candidate {
                base: tip.hash,
                base_height: tip.height,
                headers: Vec::new(),
                chain_work: tip.chain_work,
            });
        }
        let candidate = self.candidate.as_ref().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "candidate",
        })?;
        let mut locator: Vec<BlockHash> = candidate.headers.last().copied().into_iter().collect();
        locator.extend(self.cx.full_locator().await?);

        let Some(headers) = self.cx.get_headers(peer, locator, ZERO_HASH).await else {
            return Ok(self.fail(Failure::Temporary(Instant::now())));
        };
        if let Some(first) = headers.first() {
            self.leave_at(first.prev_blockhash).await?;
        }
        self.add_headers(headers).await
    }

    async fn headers_download(&mut self) -> Result<Outcome<Event>, Error> {
        let peer = self.sync_peer.ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "sync peer",
        })?;
        let candidate = self.candidate.as_ref().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "candidate",
        })?;
        let last = candidate.headers.last().copied().unwrap_or(candidate.base);
        let Some(headers) = self.cx.get_headers(peer, vec![last], ZERO_HASH).await else {
            return Ok(self.fail(Failure::Temporary(Instant::now())));
        };
        self.add_headers(headers).await
    }

    async fn blocks_download(&mut self) -> Result<Outcome<Event>, Error> {
        let peer = self.sync_peer.ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "sync peer",
        })?;
        let connected = self.connected().await?;
        let candidate = self.candidate.as_ref().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "candidate",
        })?;

        // The next blocks after the tip, up to `blocks_per_request` of them missing.
        let mut batch = Vec::new();
        let mut end = connected;
        while batch.len() < self.cx.settings.blocks_per_request
            && let Some(&hash) = candidate.headers.get(end)
        {
            end += 1;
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

        if !batch.is_empty() {
            let Some(blocks) = self.cx.get_blocks(peer, batch).await else {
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

        let candidate = self.candidate.as_ref().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "candidate",
        })?;
        for &hash in candidate
            .headers
            .iter()
            .skip(connected)
            .take(end - connected)
        {
            match self.cx.chain.connect_block(hash).await {
                Ok(_) => {}
                Err(ChainError::Consensus { .. }) => return self.invalid_block(hash).await,
                Err(error) => return Err(error.into()),
            }
        }
        if end < candidate.headers.len() {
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
        let active = self.cx.is_active(&entry).await?;
        let candidate = self.candidate.as_mut().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "candidate",
        })?;
        if active {
            *candidate = Candidate {
                base: parent,
                base_height: entry.height,
                headers: Vec::new(),
                chain_work: entry.chain_work,
            };
        } else if let Some(index) = candidate.headers.iter().position(|hash| *hash == parent) {
            candidate.headers.truncate(index + 1);
            candidate.chain_work = entry.chain_work;
        } else {
            // On a side chain that is neither: the candidate is the parent's own fork.
            let fork = self.cx.fork(parent).await?;
            let base = self
                .cx
                .chain
                .header(fork.lca)
                .await?
                .ok_or(ChainError::UnknownHeader)?;
            *candidate = Candidate {
                base: fork.lca,
                base_height: base.height,
                headers: fork.blocks,
                chain_work: entry.chain_work,
            };
        }
        Ok(())
    }

    /// Validates and stores an answer, and adds it to the candidate.
    async fn add_headers(&mut self, headers: Vec<Header>) -> Result<Outcome<Event>, Error> {
        let full = headers.len() == MAX_HEADERS;
        if !headers.is_empty() {
            let hashes: Vec<BlockHash> = headers.iter().map(Header::block_hash).collect();
            let validated = match self.cx.chain.validate_headers(headers.clone()).await {
                Ok(validated) => validated,
                Err(ChainError::InvalidHeader { .. } | ChainError::NotConnected) => {
                    return Ok(self.fail(Failure::Permanent));
                }
                Err(error) => return Err(error.into()),
            };
            self.cx.chain.store_headers(headers).await?;
            let candidate = self.candidate.as_mut().ok_or(Error::MissingData {
                machine: Self::NAME,
                data: "candidate",
            })?;
            candidate.headers.extend(hashes);
            candidate.chain_work = validated.last_chain_work;
        }
        if full {
            return Ok(Outcome::Event(Event::MoreHeaders));
        }
        let candidate = self.candidate.as_ref().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "candidate",
        })?;
        if candidate.chain_work > self.cx.settings.minimum_chain_work {
            Ok(Outcome::Event(Event::HeadersDone))
        } else {
            // The sync peer is behind.
            Ok(self.fail(Failure::Temporary(Instant::now())))
        }
    }

    /// How many of the candidate's headers are connected. A tip on a fork the candidate leaves
    /// is disconnected down to the base first.
    async fn connected(&mut self) -> Result<usize, Error> {
        let candidate = self.candidate.as_ref().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "candidate",
        })?;
        let mut tip = self.cx.chain.tip().await?;
        let offset = tip
            .height
            .to_u32()
            .checked_sub(candidate.base_height.to_u32())
            .and_then(|offset| usize::try_from(offset).ok());
        match offset {
            Some(0) if tip.hash == candidate.base => return Ok(0),
            Some(offset) if offset > 0 && candidate.headers.get(offset - 1) == Some(&tip.hash) => {
                return Ok(offset);
            }
            _ => {}
        }
        while tip.hash != candidate.base {
            tip = self.cx.chain.disconnect_tip().await?;
        }
        Ok(0)
    }

    /// A block invalid by consensus: the candidate is cut before it, and the sync peer fails
    /// permanently.
    async fn invalid_block(&mut self, hash: BlockHash) -> Result<Outcome<Event>, Error> {
        self.cx.invalid_blocks.insert(hash);
        let candidate = self.candidate.as_mut().ok_or(Error::MissingData {
            machine: Self::NAME,
            data: "candidate",
        })?;
        if let Some(index) = candidate.headers.iter().position(|header| *header == hash) {
            candidate.headers.truncate(index);
            let last = candidate.headers.last().copied().unwrap_or(candidate.base);
            let entry = self
                .cx
                .chain
                .header(last)
                .await?
                .ok_or(ChainError::UnknownHeader)?;
            candidate.chain_work = entry.chain_work;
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
