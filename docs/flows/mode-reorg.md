# Mode: Reorg

Reorg mode covers the disconnection of the node's blocks and the connection of the alternative chain's blocks. It
starts only when every block of the alternative chain is stored, so it sends no requests. It runs as the
[reorg machine](../modules/block-sync/state-machines.md#reorg-machine), from state to state until its `ModeChange`:
`block-sync` does not read its [queue](../modules/block-sync/state-machines.md#queue) meanwhile, so announcements wait.

Reorg happens if in the standard mode, we found a valid chain of headers A..B, where A belongs to the node's current
chain, every header (A+1)..B does not belong to the node's chain and the chain work of B is greater than the chain work
of the tip ([chain work](../modules/chain/README.md#chain-work)). It means that we found a chain with more work than
ours — so we have to reorganize our node. The chain of A..B usually appears when the node receives a header
with unknown parent, so it starts searching LCA as described
in [processing-headers](mode-standard.md#processing-headers).

Note: If the chain work of B is at most the chain work of the tip, it is not a reorg: `chain.store_headers` returns
`not_enough_work` and the headers (A+1)..B are not stored. On equal chain work the node keeps its current chain.

A reorg proceeds as follows, with k = tip − height(A):

1. `block-sync` stores the headers (A+1)..B with `chain.store_headers`, with the tip's chain work as `min_chain_work`.
2. `block-sync` downloads the blocks (A+1)..B, still in standard mode
   ([DownloadBlocks](../modules/block-sync/state-machines.md#downloadblocks)): blocks that are already stored are not
   requested; the others are requested from the peer that announced B with `net.get_blocks`, `blocks_per_request` at a
   time, and each received block is stored with `chain.store_block`. A mutated or invalid block, or a request that
   failed `sync_peer_attempts` times ([failed requests](../modules/block-sync/state-machines.md#failed-requests)), drops
   the reorg: the headers and the blocks stored so far stay, nothing else changes.
3. When every block of (A+1)..B is stored, `block-sync` enters reorg mode with A and the blocks (A+1)..B. The tip has
   not moved since A was found: only a reorg moves it, and none runs while the standard machine works on a candidate.
4. `block-sync` records the blocks of the active chain after A and calls `chain.disconnect_tip` k times. The tip block
   is then A.
5. `block-sync` calls `chain.connect_block` for (A+1)..B in height order. If a block is rejected by consensus, it is
   added to the [invalid blocks](../modules/block-sync/state-machines.md#invalid-blocks) and the reorg is rolled back:
   `chain.disconnect_tip` until the tip is A, then `chain.connect_block` for the recorded blocks. Any other rejection
   is a node failure, and so is a rejection while reconnecting them: they were connected before.
6. `block-sync` enters standard mode, whose machine starts in Idle and waits for the next announcement.

```mermaid
sequenceDiagram
    autonumber
    participant N as net
    participant BS as block-sync
    participant C as chain
    participant P as announcing peer
    Note over BS: knows alternative chain of headers tip-k ... tip+1, where tip-k is A (the LCA)
    BS ->> C: chain.store_headers(tip-k+1 ... tip+1, min_chain_work = tip's chain work)
    C -->> BS: ok {last_chain_work}
    Note over BS: standard mode: download the blocks of the alternative chain
    loop blocks_per_request blocks at a time in tip-k+1 ... tip+1, skipping the blocks with has_block
        BS ->> N: net.get_blocks(peer, hashes)
        N -) P: getdata
        P -) N: blocks
        N -->> BS: blocks
        Note over BS: timeout or notfound — request again.<br/>Failed sync_peer_attempts times — drop the reorg
        BS ->> C: chain.store_block(block), for each block
        C -->> BS: stored, or rejected {mutated | consensus, reason}
    end
    Note over BS: every block of the alternative chain is stored: reorg mode
    loop k times
        BS ->> C: chain.disconnect_tip()
        C -->> BS: new tip
    end
    Note over BS: tip block at height tip-k
    loop block in tip-k+1 ... tip+1, in height order
        BS ->> C: chain.connect_block(block hash)
        C -->> BS: new tip, or rejected
    end
    Note over BS: rejected — disconnect back to tip-k,<br/>connect the old blocks again
    Note over BS: standard mode
```

If the node crashes during reorg mode, it relaunches in standard mode. The tip is then at some block between A and B,
and every block of (A+1)..B is in `blocks`. The next announcement on the alternative chain finds its parent stored and
the LCA equal to the tip; the remaining blocks are connected from the store without being downloaded
([append new header](mode-standard.md#append-new-header)). A crash while rolling back leaves the tip on one of the two
chains, between A and the rejected block or between A and the old tip; the set of invalid blocks is lost with it, so an
announcement of the alternative chain leads to the rejected block once more, and the rollback runs again.
