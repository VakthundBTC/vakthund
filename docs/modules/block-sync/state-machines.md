# block-sync state machines

`block-sync` is a loop around one state machine at a time, the machine of the current mode: the IBD machine, the
standard machine, or the reorg machine. This file specifies how a machine runs, the loop, what each machine can see and
call (its context), and, for each machine, its events and, for each state, what it holds and what it does. The flows
([IBD](../../flows/mode-ibd.md), [standard mode](../../flows/mode-standard.md), [reorg](../../flows/mode-reorg.md))
describe the same behaviour as sequences.

The machines are not meant to be as fast or as exact as possible, but simple, and to converge on the best chain over
time: a candidate that is dropped is found again from a later announcement.

## Calls

In v0.1 every call a machine makes is synchronous: an action makes it and has its result before it goes on. This holds
for the calls to `chain` and for the calls to `net`, requests to peers included: `net.get_headers` and `net.get_blocks`
return the peer's answer, or fail ([requests](../net/README.md#requests)). An action never waits for a block
announcement: the loop takes them from the [queue](#queue) ([the loop](#the-loop)).

## Actions and transitions

Every machine works the same way. A machine is a state, a plain tag, and the data of the machine. Its behaviour is two
functions:

- The action of the current state, `act() -> Event | Wait(until)`. It may call `chain` and `net`, and change the
  machine's data, but never the state. It runs when its state is entered, does its whole work, waiting for whatever it
  calls, and returns an event, or `Wait` when it has nothing to do until an input from outside the machine arrives or
  a delay passes; `until` says which. The loop then runs the same action again, an input put in the context first
  ([the loop](#the-loop)). In v0.1 the only input is a block announcement, which the standard machine's Idle waits
  for, and the only delay is the IBD machine's ChoosePeer [peer wait](#constants).
- The transition, `next(state, event) -> state`. It is pure: the new state depends only on the state and the event.

An event returned by an action is pushed to the internal queue. When the loop takes it, `next` gives the new state and
the new state is entered: its action runs. An event that leads back to the same state enters it again. Since one
machine runs at a time and each action returns one event, the internal queue holds at most one event; it keeps every
transition passing through the loop.

An action that would run long does a part of its work and returns an event that leads back to its state, as
`MoreHeaders` and `MoreBlocks` do: the loop gets control between the parts.

The data a state holds is in the machine, not in the state tag. Each state's action sets up the data it needs, and
each state's data is kept together, so that it is either all there or not at all. An action that finds its data missing
returns an error: a node failure.

A machine ends in a terminal state, whose action returns `ModeChange` with the mode to change to; in the diagrams it
leads to `[*]`. The loop takes `ModeChange` instead of the machine's `next`: it ends the machine and creates the
machine of the new mode in its first state.

| Machine          | Ends in                                             | `ModeChange` to                                    |
|------------------|-----------------------------------------------------|----------------------------------------------------|
| IBD machine      | BlocksDownload                                      | standard mode                                      |
| Standard machine | DownloadBlocks                                      | reorg mode, with the LCA and the blocks to connect |
| Reorg machine    | ConnectNewBlocks, RevertNewBlocks, ConnectOldBlocks | standard mode                                      |

## The loop

`block-sync` runs one loop in one task. It takes the event from the internal queue: `ModeChange` it handles itself;
any other event goes to the machine's `next`, the new state is entered, its action runs, and the action's event is
pushed to the internal queue. Creating a machine enters its first state the same way.

When the action returns `Wait`, the internal queue is empty, and the loop waits for what the action waits for:

- an input: the loop waits for the next one, puts it in the context ([context](#context)) and runs the action of the
  current state again, which takes the input. In v0.1 the only input is the next block announcement from the
  [queue](#queue), taken when the standard machine is in Idle;
- a delay: the loop sleeps for it and runs the action of the current state again.

The action's event is then pushed to the internal queue. The internal queue always goes first, so inputs are taken
only while an action waits for one.

The answers of `net` are not inputs: they are waited for inside the actions ([calls](#calls)). So the machine of the
current mode runs from state to state until its `ModeChange`, and the loop gets control after every action.

### Modes

At start-up `block-sync` calls `chain.tip()`. It starts in IBD if the tip is the genesis block or its chain work is
below `minimum_chain_work` ([configuration](README.md#configuration)), and in standard mode otherwise. Each mode ends
with its machine's `ModeChange`: IBD to standard mode, standard mode to reorg mode when a candidate's blocks are all
stored, and reorg mode back to standard mode, whose machine starts again in Idle. `block-sync` never returns to IBD.

### Queue

`net` pushes block announcements to the queue ([routing table](../net/README.md#routing-table)); the loop takes them
in order, while an action waits ([the loop](#the-loop)). The queue holds at most 256 MiB of payloads. A push that
would exceed that is a node failure, and the node stops: the node connects only to peers the operator chose and
trusts, so a full queue means they flood it ([overview](../../architecture/overview.md)).

During IBD and reorg mode the queue is not read. IBD can last days, so the 256 MiB limit leaves ample room for
announcements to accumulate. Each honest peer typically announces one header (`headers`) or block hash (`inv`)
per new block, keeping the expected volume well below that limit.

Many announcements are stale by the time standard mode starts. Idle skips inventory for stored headers whose
chain work is at most the tip's, avoiding a network request for each old block.

### Invalid blocks

`block-sync` keeps a set of the blocks found invalid by consensus when connecting them (`connect_block` rejected
`{consensus}`). A candidate chain that contains one of them is dropped. The set is in memory and is lost on a
restart: after a restart an invalid chain may be downloaded once more, and is found invalid again.

### Constants

| Constant      | Value   | Meaning                                                    |
|---------------|---------|------------------------------------------------------------|
| queue size    | 256 MiB | payloads in the queue                                      |
| `MAX_HEADERS` | 2000    | headers in one `headers` message                           |
| peer wait     | 1 s     | how long ChoosePeer waits before it looks for a peer again |

## Context

An action reads and calls only what its context gives it. The machines share one context, which passes from machine
to machine on a mode change:

| Field          | What it is                                                                                                     |
|----------------|----------------------------------------------------------------------------------------------------------------|
| `net`          | the [net](../net/README.md#interface) calls                                                                    |
| `chain`        | the [chain](../chain/README.md#interface) calls                                                                |
| config         | `sync_peer_attempts`, `blocks_per_request` and `minimum_chain_work` ([configuration](README.md#configuration)) |
| invalid blocks | the [invalid blocks](#invalid-blocks)                                                                          |
| input          | the input the loop gave ([the loop](#the-loop)), taken by the action that waited                               |

What each machine uses of it:

| Machine          | Uses                                                                                             |
|------------------|--------------------------------------------------------------------------------------------------|
| IBD machine      | `sync_peer_attempts`, `blocks_per_request`, `minimum_chain_work`; adds to the invalid blocks     |
| Standard machine | `sync_peer_attempts`, `blocks_per_request`, the input; reads the invalid blocks and adds to them |
| Reorg machine    | adds to the invalid blocks                                                                       |

The IBD machine calls `net.get_peers`, `net.get_headers` and `net.get_blocks`; the standard machine `net.get_headers`
and `net.get_blocks`; the reorg machine only `chain`.

## Failed requests

A request to a peer fails when `net` returns an error (`timeout`, `disconnected`, `not connected`), and a block of
`net.get_blocks` fails when the peer answered `notfound` for it. An action retries a request that timed out, or the
blocks that were not found, until it has tried `sync_peer_attempts` times; `disconnected` and `not connected` are not
retried. When the last attempt fails, the peer has failed: the IBD machine records a temporary failure and returns
`SyncPeerFailed`, the standard machine returns `CandidateDropped`.

---

## IBD machine

The IBD machine downloads the header chain of one peer, the sync peer, then its blocks. It starts in ChoosePeer.

```mermaid
stateDiagram-v2
    [*] --> ChoosePeer
    ChoosePeer --> LocateHeaders: PeerChosen
    LocateHeaders --> HeadersDownload: MoreHeaders
    HeadersDownload --> HeadersDownload: MoreHeaders
    LocateHeaders --> BlocksDownload: HeadersDone
    HeadersDownload --> BlocksDownload: HeadersDone
    BlocksDownload --> BlocksDownload: MoreBlocks
    LocateHeaders --> ChoosePeer: SyncPeerFailed
    HeadersDownload --> ChoosePeer: SyncPeerFailed
    BlocksDownload --> ChoosePeer: SyncPeerFailed
    BlocksDownload --> [*]: ModeChange
```

| Event            | Emitted by                                     | When                                                                                    |
|------------------|------------------------------------------------|-----------------------------------------------------------------------------------------|
| `PeerChosen`     | ChoosePeer                                     | a sync peer is chosen                                                                   |
| `MoreHeaders`    | LocateHeaders, HeadersDownload                 | an answer of 2000 headers is stored                                                     |
| `HeadersDone`    | LocateHeaders, HeadersDownload                 | the last answer is stored, and the candidate's chain work is above `minimum_chain_work` |
| `MoreBlocks`     | BlocksDownload                                 | a batch of blocks is stored and connected, and blocks remain                            |
| `SyncPeerFailed` | LocateHeaders, HeadersDownload, BlocksDownload | the sync peer failed; the action has recorded the failure                               |
| `ModeChange`     | BlocksDownload                                 | the candidate's last block is connected: to standard mode                               |

The machine keeps, in every state:

| Data      | What it is                                                                                                                                       |
|-----------|--------------------------------------------------------------------------------------------------------------------------------------------------|
| failures  | per peer: a temporary failure with its time, or a permanent failure. Kept for the whole IBD.                                                     |
| candidate | the header chain IBD syncs to: its base, a block of the active chain, and the stored headers after it in order. Kept when the sync peer changes. |
| sync peer | the peer chosen in ChoosePeer                                                                                                                    |

A peer has a permanent failure when it sent invalid headers (`store_headers` rejected or `not_connected`), an invalid
block (`store_block` rejected) or a block invalid by consensus (`connect_block` rejected). Every other failure is
temporary: its requests [failed](#failed-requests), or its chain has no more work than `minimum_chain_work`. The IBD
machine never chooses a peer with a permanent failure again.

### ChoosePeer

| Holds       | —                                                                                                                                                                                                                                                                                                                                        |
|-------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| On entering | Calls `net.get_peers(connected, NODE_NETWORK and NODE_WITNESS)` and takes the peers that have no permanent failure. It chooses a peer without a failure, or, if every one has failed, the one whose temporary failure is the oldest. With no peer to choose, it returns `Wait` for the [peer wait](#constants), and runs again after it. |
| Emits       | `PeerChosen`, with the chosen peer as the sync peer. Nothing while there is no peer to choose: at start-up, while `net` is still connecting, or when every peer has failed permanently, which waits for the operator to connect new peers.                                                                                               |

### LocateHeaders

| Holds       | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
|-------------|----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| On entering | Calls `net.get_headers` with a full locator of the candidate's chain ([block locator](../../flows/mode-standard.md#block-locator)), and no stop hash: the heights of a full locator counted down from the candidate's last header, each hash taken from the candidate's headers above the base and from the active chain at and below the base. An empty answer: the peer has no headers after the locator. Otherwise the parent of the first header is one of the locator hashes: if it is the base or one of the candidate's headers, the candidate is cut after it; if it is a block of the active chain below the base, it becomes the candidate's base and the candidate's headers are dropped. The headers are then handled as in HeadersDownload. |
| Emits       | as HeadersDownload; an empty answer is the last answer                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |

### HeadersDownload

| Holds       | —                                                                                                                                                                                                                                                                                                                                                                           |
|-------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| On entering | Calls `net.get_headers` with the last header of the candidate as the locator, and no stop hash. The answer is validated and stored with `chain.store_headers`, without `min_chain_work`, and added to the candidate.                                                                                                                                                        |
| Emits       | `MoreHeaders` for a full answer (2000 headers). For a shorter one, the last: `HeadersDone` if the candidate's chain work is above `minimum_chain_work`; otherwise the sync peer is behind, a temporary failure, `SyncPeerFailed`. Rejected or `not_connected`: a permanent failure, `SyncPeerFailed`; the headers stored before stay. The request failed: `SyncPeerFailed`. |

The headers of a peer that is behind stay stored and in the candidate: another peer may extend them.

### BlocksDownload

| Holds       | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
|-------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| On entering | If the tip is neither the candidate's base nor one of its headers, the tip is on a fork the candidate leaves: `chain.disconnect_tip` until the tip is the base or one of the candidate's headers. Then it takes up to the next `blocks_per_request` blocks of the candidate after the tip, requests the ones whose `chain.header` does not have `has_block` via `net.get_blocks` and stores each with `chain.store_block`, and connects the batch in height order with `chain.connect_block`. |
| Emits       | `MoreBlocks` when blocks of the candidate remain. `ModeChange` to standard mode when the candidate's last block is connected: IBD is done. `store_block` rejected: a permanent failure, `SyncPeerFailed` (the block hash is not added to `invalid_blocks`). `connect_block` rejected by consensus: the block is added to the [invalid blocks](#invalid-blocks), the candidate is cut before it, a permanent failure, `SyncPeerFailed`. The request failed: `SyncPeerFailed`.                  |

---

## Standard machine

The standard machine follows block announcements: it takes one, finds where the announced chain leaves ours,
downloads its headers and blocks from the peer that announced it, and changes to reorg mode when the chain has more work
than ours ([processing headers](../../flows/mode-standard.md#processing-headers)). It starts in Idle. Every state can
also emit `CandidateDropped`, back to Idle; those edges are left out of the diagram.

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Idle: AnnouncementDropped
    Idle --> LocateHeaders: HeadersRequired
    Idle --> DownloadBlocks: CandidateFound
    LocateHeaders --> DownloadHeaders: MoreHeaders
    DownloadHeaders --> DownloadHeaders: MoreHeaders
    LocateHeaders --> DownloadBlocks: CandidateFound
    DownloadHeaders --> DownloadBlocks: CandidateFound
    DownloadBlocks --> DownloadBlocks: MoreBlocks
    DownloadBlocks --> [*]: ModeChange
```

| Event                       | Emitted by                           | When                                                                                                                                     |
|-----------------------------|--------------------------------------|------------------------------------------------------------------------------------------------------------------------------------------|
| `AnnouncementDropped`       | Idle                                 | empty `headers`, a known invalid block in `headers`, or an `inv` with no eligible hash                                                   |
| `HeadersRequired`           | Idle                                 | an eligible block hash from `inv`, or `headers` whose first parent is unknown                                                            |
| `MoreHeaders`               | LocateHeaders, DownloadHeaders       | an answer of 2000 headers without H                                                                                                      |
| `CandidateFound`            | Idle, LocateHeaders, DownloadHeaders | the headers up to H are valid, have more chain work than the tip, and are stored, and no block of the candidate after its LCA is invalid |
| `MoreBlocks`                | DownloadBlocks                       | a batch of blocks is stored, and blocks remain                                                                                           |
| `ModeChange`                | DownloadBlocks                       | every block of the candidate is stored: to reorg mode, with the LCA and the blocks to connect                                            |
| `CandidateDropped`          | every state                          | invalid headers or blocks, no more chain work than the tip, H gone from the peer's chain, or the peer failed                             |

The candidate is the stored header chain the machine downloads, given by its last header. Its LCA is found by walking
back from that header with `chain.header` until a header of the active chain (`chain.header_at` of its height returns
it). Only the reorg moves the tip, and it runs after the standard machine has ended, so the tip does not move while the
machine works on a candidate.

### Idle

| Holds       | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
|-------------|----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| On entering | Drops the data of the previous candidate. With no input, returns `Wait` for an input: the loop waits for the next block announcement from the queue, puts it in the context and runs Idle again, which takes it. For a nonempty `headers` message with no known invalid block, its peer becomes the machine's peer and H is its last header's hash. Idle looks up the first header's parent with `chain.header`. If it is stored, the announced headers are complete, handled as below.      |
| Emits       | `AnnouncementDropped` for empty `headers`, a known invalid block in `headers` or an `inv` with no eligible hash. `HeadersRequired` with H when the parent is not stored or H came from `inv`. When the parent is the tip, the LCA is the tip: the reorg appends ([append new header](../../flows/mode-standard.md#append-new-header)).                                                                                                                                                       |

For `inv`, Idle scans backwards for the last `MSG_BLOCK` it can follow, skipping known invalid blocks and stored
headers with no more chain work than the tip. The announcing peer becomes the machine's peer and the selected
hash becomes H. A single `inv` triggers at most one search. A stored header with more work than the tip remains
eligible so a later announcement can resume an incomplete download.

### LocateHeaders

| Holds       | H                                                                                                                                                                                                                                              |
|-------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| On entering | Calls `net.get_headers` with a full locator of the active chain and the stop hash H.                                                                                                                                                           |
| Emits       | An answer that ends with H: the headers are complete, handled as below. `MoreHeaders` for 2000 headers without H. `CandidateDropped` for fewer without H, or an empty answer: H is no longer on the peer's chain; and when the request failed. |

### DownloadHeaders

| Holds       | H, the headers collected                                                                   |
|-------------|--------------------------------------------------------------------------------------------|
| On entering | Calls `net.get_headers` with the last header collected as the locator and the stop hash H. |
| Emits       | as LocateHeaders                                                                           |

When the headers are complete (the announced headers in Idle, or the last answer ends with H):

1. If one of them is an [invalid block](#invalid-blocks), the candidate is dropped: `CandidateDropped`.
2. Otherwise the headers are passed to `chain.store_headers` with the tip's chain work as `min_chain_work`, so they are
   stored only if H has more chain work than the tip.
3. If `chain` refuses them (`rejected`, `not_connected` or `not_enough_work`), nothing is stored: `CandidateDropped`.
   If they are stored, H becomes the candidate, and its LCA and its blocks after the LCA are found.
4. If one of those blocks is an [invalid block](#invalid-blocks), the candidate is dropped: `CandidateDropped`.
   Otherwise `CandidateFound`.

### DownloadBlocks

| Holds       | the candidate's LCA, its blocks after the LCA, and how many of them, in order, are known to be stored                                                                                                                                                                |
|-------------|----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| On entering | After the blocks known to be stored, takes the next `blocks_per_request` blocks of the candidate whose `chain.header` does not have `has_block`, skipping the others, calls `net.get_blocks` for them, and stores each with `chain.store_block`.                     |
| Emits       | `MoreBlocks` when blocks remain. `ModeChange` to reorg mode, with the LCA and the candidate's blocks after it, when every block is stored. `CandidateDropped` when `store_block` rejects a block (without adding it to `invalid_blocks`) or when the request failed. |

---

## Reorg machine

The reorg machine moves the tip from the active chain to a candidate whose blocks are all stored. It sends no requests,
and no announcement is read while it runs. It starts in Start, which decides the path. Appending is a reorg with
k = 0, where k = tip − height(LCA). Each block-mutating state disconnects or connects one block per step and emits
`MoreBlocks` while blocks remain, so the loop gets control between blocks.

```mermaid
stateDiagram-v2
    [*] --> Start
    Start --> RevertOldBlocks: Fork
    Start --> ConnectNewBlocks: Append
    RevertOldBlocks --> RevertOldBlocks: MoreBlocks
    RevertOldBlocks --> ConnectNewBlocks: OldBlocksReverted
    ConnectNewBlocks --> ConnectNewBlocks: MoreBlocks
    ConnectNewBlocks --> RevertNewBlocks: BlockRejected
    RevertNewBlocks --> RevertNewBlocks: MoreBlocks
    RevertNewBlocks --> ConnectOldBlocks: NewBlocksReverted
    ConnectOldBlocks --> ConnectOldBlocks: MoreBlocks
    ConnectNewBlocks --> [*]: ModeChange
    RevertNewBlocks --> [*]: ModeChange
    ConnectOldBlocks --> [*]: ModeChange
```

| Event               | Emitted by                                                           | When                                                                                                   |
|---------------------|----------------------------------------------------------------------|--------------------------------------------------------------------------------------------------------|
| `Fork`              | Start                                                                | k > 0: the tip is not the LCA; the old blocks are recorded                                             |
| `Append`            | Start                                                                | k = 0: the tip is the LCA                                                                              |
| `MoreBlocks`        | RevertOldBlocks, ConnectNewBlocks, RevertNewBlocks, ConnectOldBlocks | one block was connected or disconnected, and blocks remain for this state                              |
| `OldBlocksReverted` | RevertOldBlocks                                                      | the tip is the LCA                                                                                     |
| `BlockRejected`     | ConnectNewBlocks                                                     | `connect_block` rejected a block by consensus, which is added to the [invalid blocks](#invalid-blocks) |
| `NewBlocksReverted` | RevertNewBlocks, when k > 0                                          | the tip is the LCA again                                                                               |
| `ModeChange`        | ConnectNewBlocks, RevertNewBlocks (k = 0), ConnectOldBlocks          | the reorg has ended, connected or rolled back: to standard mode                                        |

The machine keeps, in every state:

| Data       | What it is                                                                                             |
|------------|--------------------------------------------------------------------------------------------------------|
| LCA        | the block of the active chain where the candidate leaves it; given by `ModeChange`                     |
| new blocks | the candidate's blocks after the LCA still to connect, in height order; given by `ModeChange`          |
| k          | tip − height(LCA), computed in Start                                                                   |
| old blocks | the active chain's blocks after the LCA, in height order; recorded in Start when k > 0, for a rollback |

### Start

| Holds       | —                                                                                                          |
|-------------|------------------------------------------------------------------------------------------------------------|
| On entering | Computes k from the tip's height and the LCA's. When k > 0, records the old blocks with `chain.header_at`. |
| Emits       | `Fork` when k > 0, `Append` when k = 0                                                                     |

### RevertOldBlocks

| Holds       | —                                                                              |
|-------------|--------------------------------------------------------------------------------|
| On entering | Calls `chain.disconnect_tip` once.                                             |
| Emits       | `OldBlocksReverted` when the resulting tip is the LCA; `MoreBlocks` otherwise. |

### ConnectNewBlocks

| Holds       | —                                                                                                                                                                  |
|-------------|--------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| On entering | Takes the next block from `new blocks` and calls `chain.connect_block` for it. If rejected by consensus, adds that block to the [invalid blocks](#invalid-blocks). |
| Emits       | `MoreBlocks` when more new blocks remain. `ModeChange` to standard mode when the last new block is connected. `BlockRejected` on consensus failure.                |

### RevertNewBlocks

| Holds       | —                                                                                                                                      |
|-------------|----------------------------------------------------------------------------------------------------------------------------------------|
| On entering | If the tip is not the LCA, calls `chain.disconnect_tip` once.                                                                          |
| Emits       | `MoreBlocks` when the tip is still not the LCA; otherwise `NewBlocksReverted` when k > 0, or `ModeChange` to standard mode when k = 0. |

### ConnectOldBlocks

| Holds       | —                                                                                                  |
|-------------|----------------------------------------------------------------------------------------------------|
| On entering | Takes the next block from `old blocks` and calls `chain.connect_block` for it.                     |
| Emits       | `MoreBlocks` when the block is connected; `ModeChange` to standard mode when no old block is left. |

Any other error from `chain`, a rejection that is not by consensus included, and any rejection in ConnectOldBlocks,
whose blocks were connected before, are an error of the action: a node failure.
