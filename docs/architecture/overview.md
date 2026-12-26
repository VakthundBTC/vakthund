# Architecture overview

## Process and modules

v0.1 runs as one process containing three modules: `net`, `chain`, `block-sync`.

```mermaid
flowchart LR
    peers(["Bitcoin peers"])
    subgraph node["Vakthund process"]
        net["net"]
        bs["block-sync"]
        chain["chain"]
        q[["block-sync queue"]]
    end
    peers <-- " TCP " --> net
    net -- " header announcements " --> q
    q --> bs
    bs == " peers CRUD, requests " ==> net
    bs == " headers / blocks / tip CRUD,<br/>validation " ==> chain
```

| Interaction                                                | Kind            | Direction              |
|------------------------------------------------------------|-----------------|------------------------|
| Header announcements                                       | in-memory queue | `net` → `block-sync`   |
| Peers CRUD, requests to a peer that return its answer      | direct call     | `block-sync` → `net`   |
| Header and block validation, CRUD for tip, headers, blocks | direct call     | `block-sync` → `chain` |

`chain` calls no other module. `net` calls no other module; it only pushes header announcements into the `block-sync`
queue.

Queues between modules are bounded. Messages are never dropped from a queue: a full queue is a node failure, and the
node stops. The node connects only to peers the operator chose and trusts, so a queue that fills up means something is
wrong with them ([queue](../modules/block-sync/state-machines.md#queue)). Queues inside a module are its own choice
([chain](../modules/chain/README.md#execution)).

## Module boundaries

Modules are kept separable so that each interaction can later be carried by a message bus instead of a call or a queue:

- A module accesses another module only through that module's
  interface ([net](../modules/net/README.md#interface), [chain](../modules/chain/README.md#interface))
  or by pushing to its queue.
- No module holds references into another module's state or storage. Every call argument, return value and queue item is
  owned data.
- Each module owns its stores exclusively ([storage.md](storage.md)).

## Modes

The node is in one of three modes, owned by `block-sync`:

| Mode     | Flow                                          | Other processes                              |
|----------|-----------------------------------------------|----------------------------------------------|
| IBD      | [mode-ibd.md](../flows/mode-ibd.md)           | Paused, except maintaining peer connections. |
| Standard | [mode-standard.md](../flows/mode-standard.md) | —                                            |
| Reorg    | [mode-reorg.md](../flows/mode-reorg.md)       | Paused, except maintaining peer connections. |

## Lifecycle

Start-up: open `chain`, open `net` with the push side of the `block-sync` announcement queue, and start `chain`
workers, `net`, and `block-sync` concurrently.

Graceful shutdown (on `SIGINT`, `SIGTERM`, or any module returning a node failure), in reverse dependency order:

1. Stop `block-sync` (`sync_handle.stop()`) and `net` (`net.stop()`) concurrently: `net` closes peer connections
   within its stop timeout (unblocking any in-flight P2P request while keeping `keep_connected`), and `block-sync`
   finishes its current step and exits cleanly.
2. Stop `chain` (`chain_handle.stop()`) and await its workers: each pool processes any request queued before `Stop` and
   exits cleanly before the store closes. A fatal failure in any `chain` pool fails `Workers::run` immediately.

## Configuration

One TOML file. Top-level keys apply to every module; each module reads its own
table ([net](../modules/net/README.md#configuration), [chain](../modules/chain/README.md#configuration), [block-sync](../modules/block-sync/README.md#configuration)).

```toml
network = "main"               # main | testnet4 | regtest; signet is not supported in v0.1
datadir = "/path/to/datadir"   # required, an absolute path; stores live under <datadir>/<network>/
```

## Dependencies

Bitcoin data structures and consensus encoding come from rust-bitcoin. P2P message types and framing come from
`bitcoin-p2p-messages`. Script verification: C-bindings from bitcoin-core.
