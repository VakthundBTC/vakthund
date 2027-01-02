# Architecture overview

## Process and modules

v0.1 runs as one process containing four modules: `net`, `chain`, `block-sync`, `rpc`.

```mermaid
flowchart LR
    peers(["Bitcoin peers"])
    clients(["RPC clients"])
    subgraph node["Vakthund process"]
        net["net"]
        bs["block-sync"]
        chain["chain"]
        rpc["rpc"]
        q[["block-sync queue"]]
    end
    peers <-- " TCP " --> net
    net -- " block announcements " --> q
    q --> bs
    bs == " peers CRUD, requests " ==> net
    bs == " headers / blocks / tip CRUD,<br/>validation " ==> chain
    clients <-- " JSON-RPC " --> rpc
    rpc == " peers CRUD " ==> net
    rpc == " status " ==> bs
    rpc == " reads " ==> chain
```

| Interaction                                                | Kind            | Direction              |
|------------------------------------------------------------|-----------------|------------------------|
| Block announcements                                        | in-memory queue | `net` → `block-sync`   |
| Peers CRUD, requests to a peer that return its answer      | direct call     | `block-sync` → `net`   |
| Header and block validation, CRUD for tip, headers, blocks | direct call     | `block-sync` → `chain` |
| Peers CRUD                                                 | direct call     | `rpc` → `net`          |
| Reads of the tip, headers, blocks and coins                | direct call     | `rpc` → `chain`        |
| Mode and state                                             | direct call     | `rpc` → `block-sync`   |

`chain` calls no other module. `net` calls no other module; it only pushes block announcements into the `block-sync`
queue.

Queues between modules are bounded. Messages are never dropped from a queue: a full queue is a node failure, and the
node stops. The node connects only to peers the operator chose and trusts, so a queue that fills up means something is
wrong with them ([queue](../modules/block-sync/state-machines.md#queue)). Queues inside a module are its own choice
([chain](../modules/chain/README.md#execution)).

## Module boundaries

Modules are kept separable so that each interaction can later be carried by a message bus instead of a call or a queue:

- A module accesses another module only through that module's
  interface ([net](../modules/net/README.md#interface), [chain](../modules/chain/README.md#interface),
  [block-sync](../modules/block-sync/README.md#interface)) or by pushing to its queue.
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

Start-up: open `chain`, open `net` with the push side of the `block-sync` announcement queue, bind the
[rpc](../modules/rpc/README.md) servers, and start `block-sync`, `net` and the servers concurrently.

The node runs until it receives `SIGINT` or `SIGTERM`, a client calls the RPC method `stop`, or a module ends: with a
node failure, or a panic. The node gives every module its own stop signal. Shutdown, in reverse dependency order:

1. Stop the `rpc` servers. Requests in progress are answered first, for at most 5 seconds.
2. Stop `block-sync` and `net` concurrently: `net` [closes its connections](../modules/net/README.md#stopping), which
   also ends a request `block-sync` is waiting for, and `block-sync` finishes its current step.
3. `chain` has nothing to stop: it runs only inside the calls to it. A handler that is still running finishes before the
   process exits.

A second `SIGINT` or `SIGTERM` during the shutdown ends the process at once. The process exits with a failure code when
a module ended with an error, and prints the error.

## Configuration

One TOML file. Top-level keys apply to every module; each module reads its own
table ([net](../modules/net/README.md#configuration), [chain](../modules/chain/README.md#configuration), [block-sync](../modules/block-sync/README.md#configuration), [rpc](../modules/rpc/README.md#configuration)).

```toml
network = "main"               # main | testnet4 | regtest; signet is not supported in v0.1
datadir = "/path/to/datadir"   # required, an absolute path; stores live under <datadir>/<network>/
```

## Dependencies

Bitcoin data structures and consensus encoding come from rust-bitcoin. P2P message types and framing come from
`bitcoin-p2p-messages`. Script verification: C-bindings from bitcoin-core.
