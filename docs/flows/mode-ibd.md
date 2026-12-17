# Mode: Initial Block Download

The node is in IBD when, at start-up, the tip is the genesis block or its chain work is below `minimum_chain_work`
([modes](../modules/block-sync/state-machines.md#modes)): on the first launch, and after a restart that left the node
far behind. During IBD `block-sync` follows one peer, the sync peer, and does not read its queue of announcements. The
states and their failure handling are specified in the
[IBD machine](../modules/block-sync/state-machines.md#ibd-machine).

## Choosing the sync peer

`block-sync` calls `net.get_peers(connected, NODE_NETWORK and NODE_WITNESS)`: the connected peers whose features
include both services. It takes those that have not failed permanently. It prefers a peer that has not failed.
Otherwise it takes the one whose temporary failure is the oldest. If there is none, it waits a second and looks again.

A peer fails permanently when it sends invalid headers, a mutated block or a block invalid by consensus, and is never
chosen again during this IBD. Every other failure is temporary: a request failed `sync_peer_attempts` times, or the peer
disconnected ([failed requests](../modules/block-sync/state-machines.md#failed-requests)), or its chain is behind: no
more chain work than `minimum_chain_work`. When the sync peer fails, `block-sync` chooses another one and continues
from what is stored.

## Downloading headers

1. `block-sync` calls `net.get_headers` for the sync peer with a full locator of the headers downloaded so far,
   continued on the active chain below them ([block locator](mode-standard.md#block-locator)). The parent of the first
   header in the answer is where the peer's chain meets them: the headers downloaded after it are dropped, and the
   answer continues from it.
2. It validates and stores each answer with `chain.store_headers`, without `min_chain_work`, then calls
   `net.get_headers` again with the last header received.
3. It continues until an answer has fewer than 2000 headers: the peer has no more.
4. If the chain work of the last header is above `minimum_chain_work`, the blocks are downloaded. Otherwise the sync
   peer is behind: `block-sync` chooses another one. The headers stay stored; the next sync peer may extend them.

```mermaid
sequenceDiagram
    autonumber
    participant BS as block-sync
    participant N as net
    participant P as sync peer
    participant C as chain
    BS ->> N: net.get_peers(connected, NODE_NETWORK and NODE_WITNESS)
    N -->> BS: connected peers with both services
    Note over BS: choose the sync peer
    loop until an answer has fewer than 2000 headers
        BS ->> N: net.get_headers(sync peer, locator)
        N -) P: getheaders
        P -) N: headers
        N -->> BS: headers
        BS ->> C: chain.store_headers(headers)
        C -->> BS: ok {last_chain_work}
    end
    Note over BS: chain work above minimum_chain_work — download the blocks,<br/>otherwise choose another sync peer
```

Invalid headers (`store_headers` rejected or `not_connected`) are a permanent failure of the sync peer; the headers
stored before them stay.

## Downloading blocks

Blocks are downloaded in the order of the headers
([BlocksDownload](../modules/block-sync/state-machines.md#blocksdownload)).

1. If the tip is on a fork that the downloaded headers leave, `block-sync` calls `chain.disconnect_tip` until the tip is
   the block where they leave the active chain. The tip is briefly lower; nothing else runs during IBD.
2. `block-sync` calls `net.get_blocks` for the sync peer with the next `blocks_per_request` blocks after the tip. Blocks
   which are already stored (`has_block`) are not requested.
3. `block-sync` calls `chain.store_block` with each received block. Mutated: a permanent failure of the sync
   peer. Invalid by consensus: the block is added to the
   [invalid blocks](../modules/block-sync/state-machines.md#invalid-blocks), the headers after it are dropped, and the
   sync peer fails permanently.
4. While the block after the tip is stored, `block-sync` calls `chain.connect_block` with its hash, and the tip moves to
   it. A rejection is handled as a block invalid by consensus.
5. `block-sync` requests the next `blocks_per_request` blocks, until the last block of the downloaded headers is
   connected. Then IBD is done and `block-sync` enters standard mode.

```mermaid
sequenceDiagram
    autonumber
    participant BS as block-sync
    participant N as net
    participant P as sync peer
    participant C as chain
    Note over BS: knows the stored headers after the tip<br/>skips the blocks with has_block
    BS ->> N: net.get_blocks(sync peer, next blocks_per_request hashes)
    N -) P: getdata
    P -) N: blocks
    N -->> BS: blocks
    Note over BS: timeout or notfound — request again.<br/>Failed sync_peer_attempts times — choose another sync peer
    BS ->> C: chain.store_block(block), for each block
    alt stored
        C -->> BS: stored
    else mutated or invalid
        C -->> BS: rejected {mutated | consensus, reason}
        Note over BS: the sync peer fails permanently
    end
    loop while the block after the tip is stored
        BS ->> C: chain.connect_block(hash of tip+1)
        C -->> BS: new tip, or rejected (invalid by consensus)
    end
    Note over BS: the next blocks_per_request blocks, until the last one is connected — standard mode
```
