//! The requests other modules make through `net`, and the responses that answer them
//! (`docs/modules/net/README.md`, "Requests"). A connection keeps the requests it wrote in one
//! list per kind; each response type is offered to the list of the requests it may answer.

use std::collections::HashMap;

use bitcoin::block::Header;
use bitcoin::encoding::encode_to_vec;
use bitcoin::{Block, BlockHash};
use bitcoin_p2p_messages::message::{HeadersMessage, InventoryPayload};
use bitcoin_p2p_messages::message_blockdata::{GetHeadersMessage, Inventory};
use interfaces::net::{Blocks, NetError};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::connection::{PROTOCOL_VERSION, decode};
use crate::error::Error;
use crate::routing::Command;

pub struct HeadersResponse(Vec<Header>);

impl HeadersResponse {
    pub fn decode(payload: &[u8]) -> Result<Self, Error> {
        let message: HeadersMessage = decode(Command::Headers, payload)?;
        Ok(Self(message.into_headers().collect()))
    }
}

pub struct BlockResponse(Block);

impl BlockResponse {
    pub fn decode(payload: &[u8]) -> Result<Self, Error> {
        decode(Command::Block, payload).map(Self)
    }
}

/// The block hashes a `notfound` names.
pub struct NotFoundResponse(Vec<BlockHash>);

impl NotFoundResponse {
    pub fn decode(payload: &[u8]) -> Result<Self, Error> {
        let inventory: InventoryPayload = decode(Command::NotFound, payload)?;
        let hashes = inventory
            .0
            .into_iter()
            .filter_map(|item| match item {
                Inventory::Block(hash) | Inventory::WitnessBlock(hash) => Some(hash),
                _ => None,
            })
            .collect();
        Ok(Self(hashes))
    }
}

/// A request to the peer: its message, and how it tells its caller when it leaves its list.
pub trait PeerRequest {
    fn command(&self) -> Command;
    fn payload(&self) -> Vec<u8>;

    /// Sends the answer; called once it is complete. The caller is gone only when it no longer
    /// waits, so a failed send is ignored.
    fn finish(self);

    fn fail(self, error: NetError);
}

/// What the connection receives: one variant per kind of request.
pub enum Request {
    Headers(HeadersRequest),
    Blocks(BlocksRequest),
}

impl Request {
    pub fn command(&self) -> Command {
        match self {
            Self::Headers(request) => request.command(),
            Self::Blocks(request) => request.command(),
        }
    }

    pub fn payload(&self) -> Vec<u8> {
        match self {
            Self::Headers(request) => request.payload(),
            Self::Blocks(request) => request.payload(),
        }
    }
}

/// A request that a response of type `R` may answer.
pub trait Answered<R> {
    /// Takes the response if it answers this request; gives it back otherwise.
    fn offer_response(&mut self, response: R) -> Result<Progress, R>;
}

pub enum Progress {
    /// Taken; the request waits for more (a `getdata` for several blocks).
    Partial,
    /// Taken; the request has its whole answer.
    Complete,
}

pub struct HeadersRequest {
    locator: Vec<BlockHash>,
    stop: BlockHash,
    headers: Vec<Header>,
    reply: oneshot::Sender<Result<Vec<Header>, NetError>>,
}

impl HeadersRequest {
    pub fn new(
        locator: Vec<BlockHash>,
        stop: BlockHash,
        reply: oneshot::Sender<Result<Vec<Header>, NetError>>,
    ) -> Self {
        Self {
            locator,
            stop,
            headers: Vec::new(),
            reply,
        }
    }
}

impl PeerRequest for HeadersRequest {
    fn command(&self) -> Command {
        Command::GetHeaders
    }

    fn payload(&self) -> Vec<u8> {
        encode_to_vec(&GetHeadersMessage {
            version: PROTOCOL_VERSION,
            locator_hashes: self.locator.clone().into(),
            stop_hash: self.stop,
        })
    }

    fn finish(self) {
        let _ = self.reply.send(Ok(self.headers));
    }

    fn fail(self, error: NetError) {
        let _ = self.reply.send(Err(error));
    }
}

impl Answered<HeadersResponse> for HeadersRequest {
    /// Empty, or the first header's parent is in the locator: the peer found that block.
    fn offer_response(&mut self, response: HeadersResponse) -> Result<Progress, HeadersResponse> {
        let answers = response
            .0
            .first()
            .is_none_or(|first| self.locator.contains(&first.prev_blockhash));
        if !answers {
            return Err(response);
        }
        self.headers = response.0;
        Ok(Progress::Complete)
    }
}

pub struct BlocksRequest {
    hashes: Vec<BlockHash>,
    /// A block, or `None` for a `notfound`.
    received: HashMap<BlockHash, Option<Block>>,
    reply: oneshot::Sender<Result<Blocks, NetError>>,
}

impl BlocksRequest {
    pub fn new(hashes: Vec<BlockHash>, reply: oneshot::Sender<Result<Blocks, NetError>>) -> Self {
        Self {
            hashes,
            received: HashMap::new(),
            reply,
        }
    }

    /// Asked for, and not answered yet.
    fn asked(&self, hash: BlockHash) -> bool {
        self.hashes.contains(&hash) && !self.received.contains_key(&hash)
    }

    fn progress(&self) -> Progress {
        if self
            .hashes
            .iter()
            .all(|hash| self.received.contains_key(hash))
        {
            Progress::Complete
        } else {
            Progress::Partial
        }
    }
}

impl PeerRequest for BlocksRequest {
    fn command(&self) -> Command {
        Command::GetData
    }

    /// `MSG_WITNESS_BLOCK` (BIP144): the blocks with their witness data.
    fn payload(&self) -> Vec<u8> {
        let items = self
            .hashes
            .iter()
            .copied()
            .map(Inventory::WitnessBlock)
            .collect();
        encode_to_vec(&InventoryPayload(items))
    }

    /// The answers in the order the hashes were asked for.
    fn finish(mut self) {
        let blocks = self
            .hashes
            .iter()
            .map(|hash| (*hash, self.received.remove(hash).flatten()))
            .collect();
        let _ = self.reply.send(Ok(blocks));
    }

    fn fail(self, error: NetError) {
        let _ = self.reply.send(Err(error));
    }
}

impl Answered<BlockResponse> for BlocksRequest {
    fn offer_response(&mut self, response: BlockResponse) -> Result<Progress, BlockResponse> {
        let hash = response.0.block_hash();
        if !self.asked(hash) {
            return Err(response);
        }
        self.received.insert(hash, Some(response.0));
        Ok(self.progress())
    }
}

impl Answered<NotFoundResponse> for BlocksRequest {
    fn offer_response(&mut self, response: NotFoundResponse) -> Result<Progress, NotFoundResponse> {
        if !response.0.iter().any(|hash| self.asked(*hash)) {
            return Err(response);
        }
        for hash in response.0 {
            if self.hashes.contains(&hash) {
                self.received.entry(hash).or_insert(None);
            }
        }
        Ok(self.progress())
    }
}

/// The requests a connection wrote to its peer, one list per kind. Dropping it drops every
/// reply channel: the callers see the connection ended.
#[derive(Default)]
pub struct RegisteredRequests {
    pub headers: RequestList<HeadersRequest>,
    pub blocks: RequestList<BlocksRequest>,
}

impl RegisteredRequests {
    pub fn register(&mut self, request: Request, deadline: Instant) {
        match request {
            Request::Headers(request) => self.headers.push(request, deadline),
            Request::Blocks(request) => self.blocks.push(request, deadline),
        }
    }

    pub fn expire(&mut self, now: Instant) {
        self.headers.expire(now);
        self.blocks.expire(now);
    }
}

pub struct RequestList<Q> {
    entries: Vec<(Q, Instant)>,
}

impl<Q> Default for RequestList<Q> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<Q: PeerRequest> RequestList<Q> {
    fn push(&mut self, request: Q, deadline: Instant) {
        self.entries.push((request, deadline));
    }

    /// Offers the response to each request in turn; returns it if none takes it.
    pub fn offer_response<R>(&mut self, mut response: R) -> Option<R>
    where
        Q: Answered<R>,
    {
        for index in 0..self.entries.len() {
            match self.entries[index].0.offer_response(response) {
                Ok(Progress::Partial) => return None,
                Ok(Progress::Complete) => {
                    self.entries.remove(index).0.finish();
                    return None;
                }
                Err(back) => response = back,
            }
        }
        Some(response)
    }

    fn expire(&mut self, now: Instant) {
        for (request, _) in self
            .entries
            .extract_if(.., |(_, deadline)| *deadline <= now)
        {
            request.fail(NetError::Timeout);
        }
    }
}
