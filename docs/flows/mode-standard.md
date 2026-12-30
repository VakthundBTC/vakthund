# Mode: Standard

In standard mode the node receives block announcements from connected peers. `net` sends `sendheaders` in the
connection flow to express a preference for `headers`. It queues both unsolicited `headers` and block inventory
(`inv`) ([routing table](../modules/net/README.md#routing-table)). For each announcement `block-sync` decides
whether the candidate follows the tip or whether the chain has to be reorganized.

The [standard machine](../modules/block-sync/state-machines.md#standard-machine) works on one announcement at a time,
taken from the queue when it is in Idle, with the peer that sent it; the other announcements wait in the queue.

## Processing headers

### Problem statement

A header carries no height. Its height is the parent's height plus one, so it is known only when the parent is stored in
`chain`. For the headers with unknown parent we have to search the last common ancestor to understand the header
height and if the reorg is needed.

### Block locator

Before defining the flow, let's first examine what a block locator is. The `getheaders` is a main request we leverage to
fetch new blocks from chain. But its structure is more tricky than its name assumes:

| Field                | Content                                                                                            |
|----------------------|----------------------------------------------------------------------------------------------------|
| version              | Our protocol version. Core sends it but ignores it on receipt.                                     |
| hash count           | Number of locator hashes. At most 101 (`MAX_LOCATOR_SZ`); Core disconnects a peer that sends more. |
| block locator hashes | Hashes from our chain, newest first (the block locator).                                           |
| hash_stop            | Last header we want. All zeros means "as many as allowed".                                         |

The `getheaders` message asks a peer for the headers of its chain that follow some block. The node does
not know where the peer's chain and ours diverge, so the request can not name one starting block. Instead, the message
carries a **block locator**: a list of block hashes from our active chain, newest first. The peer matches the list
against its own chain to find a block both chains have, and answers from there.

The other peer (assuming it is Bitcoin Core) handles this request as follows:

1. It goes through the locator in order and takes the first hash that is on its own active chain. That block is on both
   chains.
2. It answers with the headers of its active chain that follow that block: at most 2000, ending with the stop hash if it
   reaches it. A zero stop hash means no limit other than 2000.
3. If no locator hash is on its active chain, it answers from the block after genesis.

The parent of the first header in the answer is the block found in step 1, so node then knows that block's height and
can count the heights of all headers in the answer.

A **full locator** finds a common block in one round trip, however far back the chains diverge. As in Core's
`GetLocator`, it is dense near the tip and sparse further back: the tip, the 10 blocks before it, then steps that double
at every entry, always ending with genesis. For a tip at height 1000 the heights are:

```
1000, 999, ..., 990, 988, 984, 976, 960, 928, 864, 736, 480, 0
```

About 20 hashes cover any chain length; the protocol allows at most 101. Because the locator is sparse further back, the
block found by the peer can be below the actual fork point. The headers between them are already on our active chain:
the LCA is found by walking back from H once the headers are stored
([standard machine](../modules/block-sync/state-machines.md#standard-machine)).

### Flow

A peer can announce blocks by sending their headers (`headers`) or their hashes (`inv`). In either case,
`block-sync` uses the announcement to select a target block hash H and decide whether to request headers
from the peer.

- **`headers`** carries a sequence of block headers. H is the hash of the last header. The machine looks up the
  parent of the first header with `chain.header`. If the parent is stored, `chain` can derive the heights of the
  announced headers from the parent's height. After `chain` validates and stores the headers, the machine walks
  back from H to find the last common ancestor (LCA) with the active chain. If the parent is missing, the machine
  emits `HeadersRequired`.
- **`inv`** contains only block hashes after filtering by `net`. The diagram shows the common case of a single
  new block. If the announcement contains several hashes, the machine checks them from last to first. It skips
  known invalid blocks and uses `chain.header` to find the first hash whose header is missing or whose stored
  chain work exceeds the tip's. That hash becomes H and the machine emits `HeadersRequired`. If no hash qualifies,
  the machine drops the announcement.

On `HeadersRequired`, the machine searches for the LCA by sending `net.get_headers` requests to the peer that
announced H. The first request carries a full locator of the active chain. Each subsequent request uses only the
hash of the last header received as its locator. Every request carries `hash_stop = H`. After each `headers` answer:

- if the answer has 2000 headers and does not end with H, the search continues with the next request;
- if the answer ends with H, the search is complete: the collected headers are `LCA + 1 ... H`;
- otherwise (fewer than 2000 headers without H, including an empty answer) H is no longer on the peer's active chain:
  the collected headers are discarded and H is dropped.

An empty `headers` message is an answer too. A request that fails is tried again up to `sync_peer_attempts` times; then
the search ends as a dropped H ([failed requests](../modules/block-sync/state-machines.md#failed-requests)).

```mermaid
sequenceDiagram
    autonumber
    participant P as peer
    participant N as net
    participant BS as block-sync
    participant C as chain
    alt Block announced by hash H
        P -) N: inv
        N -) BS: queue block inventory
        BS ->> C: chain.header(H)
        C -->> BS: not found
    else Headers ending at H with an unknown parent
        P -) N: headers
        N -) BS: queue headers
        BS ->> C: chain.header(first header's parent)
        C -->> BS: not found
    end
    loop until an answer has fewer than 2000 headers or ends with H
        Note over BS: build locator
        BS ->> N: net.get_headers(peer, locator, stop = H)
        N -) P: getheaders
        P -) N: headers (LCA + 1 ... H)
        N -->> BS: headers
    end
    alt the last answer ends with H
        Note over BS: collected headers = LCA + 1 ... H
    else fewer than 2000 headers without H, or the request failed
        Note over BS: discard collected headers, drop H
    end
    BS ->> C: chain.store_headers(LCA + 1 ... H, min_chain_work = tip's chain work)
    C -->> BS: ok {last_chain_work}
    Note over BS: H.height = LCA.height + number of headers<br/> H.chain_work = last_chain_work
```

In `chain.store_headers` the headers LCA + 1 ... H are stored only if the chain work of H is greater than the chain work
of the tip ([chain work](../modules/chain/README.md#chain-work)). If it is at most the chain work of the tip,
`chain.store_headers` returns `not_enough_work` and the headers are not stored. Once they are stored: if the LCA is the
current tip we continue in the [standard flow](#append-new-header); otherwise we fall
into [reorg mode](./mode-reorg.md).

### Append new header

If the LCA is the current tip, we can just update it sequentially: this is a [reorg](mode-reorg.md) with k = 0. The
blocks of the stored headers `tip + 1 ... H` are downloaded
([DownloadBlocks](../modules/block-sync/state-machines.md#downloadblocks)): blocks that are already stored are not
requested; the others are requested from the peer that announced H with `net.get_blocks`, `blocks_per_request` at a
time. Each received block is stored with `chain.store_block`. When a request has failed `sync_peer_attempts` times, the
download is dropped: the headers and the blocks stored so far stay, and the next announcement leads to the remaining
blocks. When every block is stored, `block-sync` enters reorg mode, and the
[reorg machine](../modules/block-sync/state-machines.md#reorg-machine) connects them with `chain.connect_block` in
height order.

```mermaid
sequenceDiagram
    autonumber
    participant P1 as announcing peer
    participant N as net
    participant BS as block-sync
    participant C as chain
    Note over BS: headers tip + 1 ... H are stored

    loop blocks_per_request blocks at a time, skipping the blocks with has_block
        BS ->> N: net.get_blocks(announcing peer, hashes)
        N -) P1: getdata
        P1 -) N: blocks
        N -->> BS: blocks
        Note over BS: timeout or notfound — request again.<br/>Failed sync_peer_attempts times —<br/>drop the download, wait for the next announcement
        BS ->> C: chain.store_block(block), for each block
        C -->> BS: stored, or rejected {reason}
    end
    Note over BS: every block stored — reorg mode

    loop for B in tip + 1 ... H
        BS ->> C: chain.connect_block(B)
        alt Block valid and follows the tip
            Note over C: updates tip
            C -->> BS: ok
        else rejected
            C -->> BS: rejected {reason}
            Note over BS: invalid block: disconnect the blocks connected so far,<br/>the tip returns to the old tip
        end
    end
```

A rejected `store_block` is handled in [DownloadBlocks](../modules/block-sync/state-machines.md#downloadblocks), a
rejected `connect_block` by the [reorg machine](../modules/block-sync/state-machines.md#reorg-machine).
