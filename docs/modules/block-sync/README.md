# block-sync

`block-sync` is the main initiator and processing center of the node:

- requests new headers and blocks;
- receives new headers and blocks;
- works with [chain](../chain/README.md) as the CRUD for headers and blocks;
- decides which blocks to download;
- decides which chain is active;
- decides whether the tip must be rolled back.

It selects peers using [net](../net/README.md) as the CRUD for peers.

### Modes

| Mode     | Flow                                             |
|----------|--------------------------------------------------|
| IBD      | [mode-ibd.md](../../flows/mode-ibd.md)           |
| Standard | [mode-standard.md](../../flows/mode-standard.md) |
| Reorg    | [mode-reorg.md](../../flows/mode-reorg.md)       |

`block-sync` is a loop around one state machine at a time, the machine of the current mode: the IBD machine, the
standard machine or the reorg machine ([state machines](state-machines.md)). It starts in IBD when the tip is the
genesis block or below `minimum_chain_work`, and in standard mode otherwise; IBD ends in standard mode, and standard and
reorg mode follow each other ([modes](state-machines.md#modes)).

### State

It only uses in-memory storage: the mode, the current machine's state and data (the candidate, the IBD machine's peer
failures) and the [invalid blocks](state-machines.md#invalid-blocks).

### Communication

The module takes block announcements from its [queue](state-machines.md#queue), filled by `net`. It calls both `net`
and `chain` directly; every call is synchronous, requests to peers included: `net` returns the peer's answer
([requests](../net/README.md#requests)).

| Module  | Calls                                                                                           |
|---------|-------------------------------------------------------------------------------------------------|
| `net`   | `get_peers`, `get_headers`, `get_blocks`                                                        |
| `chain` | `store_headers`, `header`, `header_at`, `tip`, `store_block`, `connect_block`, `disconnect_tip` |

Through `net`, the module asks peers for the following messages:

| Call          | Message sent | Content                                              | Used in                                      |
|---------------|--------------|------------------------------------------------------|----------------------------------------------|
| `get_headers` | `getheaders` | protocol version, block locator, stop hash           | header download, last common ancestor search |
| `get_blocks`  | `getdata`    | inventory items of type `MSG_WITNESS_BLOCK` (BIP144) | block download                               |

A request that timed out, or a block that was not found, is asked for again, up to `sync_peer_attempts` times, then –
the peer has failed. If the peer disconnects, the request is not repeated and the peer has failed
immediately. ([failed requests](state-machines.md#failed-requests)).

--- 

## Interface

`block-sync` exposes no calls to other modules. Its only input from other modules is its queue of block announcements,
which `net` reaches through a push-only interface: it can push a message, but cannot read the queue.

Via its handle instance, `block-sync` exposes status updates for the state machine. The`handle.status()` returns the
current mode (`ibd`,`standard` or `reorg`) and the name of the current machine's state, or
nothing until`block-sync` has started.

---

## Configuration

```toml
[block-sync]
sync_peer_attempts = 3     # attempts of a request before its peer has failed; at least 1
blocks_per_request = 16    # blocks asked for in one get_blocks request; at least 1
# minimum_chain_work = "0x..." # below it the node is in IBD; optional, the defaults per network are below
```

| Network    | Default `minimum_chain_work` (Bitcoin Core v32.1) |
|------------|---------------------------------------------------|
| `main`     | `0x145ec036acc5ba740052af1a0`                     |
| `testnet4` | `0xe346a558455ade8eca9`                           |
| `regtest`  | `0x0`                                             |
