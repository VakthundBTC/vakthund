# net

`net` is the module responsible for handling peers, and the CRUD for peers. It maintains the `peer-list` table: all
known peers, whether to keep each of them connected, and the features stored for each of them. Besides `ping`/`pong`
and the commands of the connection flow, it knows only the requests other modules make through it (`getheaders`,
`getdata`) and their answers, and which module must process each other message.

## State

| State                                                       | Where             |
|-------------------------------------------------------------|-------------------|
| Known peers: address, `keep_connected`, features            | table `peer-list` |
| Per known peer while the process runs: id, connection state | memory            |

For the `peer-list` table details see ([storage.md](../../architecture/storage.md#peer-list)). In memory, per known
peer:

| Field   | Description                                                                                              |
|---------|----------------------------------------------------------------------------------------------------------|
| `id`    | Peer identifier: the first 64 bits of the SHA-256 of the peer's `peer-list` key, shown as 16 hex digits. |
| `state` | `known` (not connected), `connecting`, `connected`.                                                      |

The `id` depends only on the address, so a peer keeps it across restarts, and a removed peer that is added again gets
the same `id` back. Two addresses with the same `id` are an error.

---

## Peers

Known peers come from the configuration (`peers`) and from [`add_peer`](#add_peeraddress); both are stored in
`peer-list`. Known peers are trusted: `net` requires no services and no minimum protocol version from them.

`keep_connected` records the operator's choice, so it lasts across restarts: [`connect`](#connectid) sets it,
[`disconnect`](#disconnectid) clears it, and [`add_peer`](#add_peeraddress) adds a peer with it cleared. On start-up
`net` adds every configured peer that is not in `peer-list` with `keep_connected` set; for a configured peer already
there, the stored flag wins. Then it connects to every peer whose `keep_connected` is set. With
`clear_peer_list = true` it first empties `peer-list`, so only the configured peers remain.

After start-up, `net` connects to a peer only on [`connect`](#connectid). From then on `net` keeps the peer connected:
when the connection ends on its own (the [connection flow](#connection-flow) fails, the [pong](#pings) is missing, the
peer sends an [invalid message](#message-exchange) or closes the connection), the peer's state becomes `known` and `net`
starts the connection flow again after `reconnect_delay_secs`. This goes on until [`disconnect`](#disconnectid).
Adding a peer does not connect it; a removed configured peer comes back at the next
start-up, with `keep_connected` set. `net` does not accept inbound connections.

---

## Connection flow

```
Connect TCP -> Exchange features (version, verack) -> Peer connected -> sendheaders
```

1. `net` sets the peer's state to `connecting` and opens a TCP connection to the peer's address.
2. Features exchange: `net` sends `version` and the peer answers with its own `version`; each side acknowledges the
   other's `version` with `verack`. Our `version` advertises no services, `relay = false` (no transactions) and
   `start_height = 0` (`net` does not call `chain`). The peer's features recorded in `peer-list` are its services,
   protocol version and user agent.
3. After both `verack`s, `net` sets the peer's state to `connected`. Messages of other modules are sent only to
   `connected` peers, so they never reach a peer before the handshake is complete.
4. `net` sends `sendheaders` ([BIP 130](https://bips.dev/130/), empty payload) to express a preference for
   `headers`. It accepts block announcements through both `headers` and `inv`.

If the flow, the TCP connection included, does not complete within 60 seconds, or the TCP connection fails, `net`
disconnects, the peer's state becomes `known`, and `net` [reconnects](#peers) after `reconnect_delay_secs`.

---

## Pings

Every 30 seconds `net` sends a `ping` with a random 64-bit nonce to each connected peer (BIP31). `net` responds to every
`ping` with a `pong` carrying the same nonce. Only a `pong` whose nonce matches the last `ping` counts as an answer. If
no matching `pong` arrives for 20 minutes (Bitcoin Core's `TIMEOUT_INTERVAL`), `net` disconnects the peer, its state
becomes `known`, and `net` [reconnects](#peers) after `reconnect_delay_secs`.

---

## Message exchange

Each message type (command) is bound to exactly one module. A message of that type is only sent by that module and only
delivered to that module ([routing table](#routing-table)). In v0.1 `block-sync` is the only module besides `net` that
needs messages from peers: the answers to its [requests](#requests), and block announcements.

`net` reads the message header of the v1 transport: network magic, command, payload length, checksum. It decodes the
payloads of `ping`, `pong`, the [connection flow](#connection-flow), and of `headers`, `block` and `notfound`, which
can answer [requests](#requests). It also decodes `inv` to filter block inventory. Announcements reach
`block-sync` as encoded payloads.

A message is invalid when the magic is wrong, the checksum does not match, or the payload length exceeds 4 000 000
bytes (Core's `MAX_PROTOCOL_MESSAGE_LENGTH`). A payload that `net` decodes and that cannot be decoded is invalid as
well. On an invalid message `net` disconnects the peer, its state becomes `known`, and `net` [reconnects](#peers)
after `reconnect_delay_secs`.

### Requests

A request is a direct call that sends a message to a peer and returns its answer:
[`get_headers`](#get_headersid-locator-stop) and [`get_blocks`](#get_blocksid-hashes). The caller waits until the answer
arrives, or until the request fails.

1. `net` checks that the peer is `connected` and gives the request, with a reply channel, to the peer's connection.
2. The connection writes the message and keeps the request, with a deadline `request_timeout_secs` later, in a list
   of the requests of its kind.
3. The connection decodes every `headers`, `block` and `notfound` it reads and offers it to the requests that such a
   message may answer, in the order they were written; the first one it answers takes it. A `headers` answers a
   `getheaders` when it is empty or the parent of its first header is in the request's locator. A `block` answers the
   `getdata` that asked for its hash, and a `notfound` each hash it names; a `getdata` is answered when every hash it
   asked for is.
4. The answer is sent back through the reply channel, and the call returns it.

Once a second the connection fails the requests whose deadline has passed, so a request waits at most
`request_timeout_secs` and a second. A request fails with:

- `Timeout`: no answer before its deadline;
- `Disconnected`: the connection ended while the request waited; the call returns at once;
- `NotConnected`: the peer is not `connected` when the call is made.

An answer that arrives after its request timed out answers nothing: a `headers` is then taken for an announcement.

Writing one message takes at most 60 seconds: with a peer that stops reading, the connection ends, and `net`
[reconnects](#peers) after `reconnect_delay_secs`.

P2P messages carry no request id: the answer is recognised by the peer it comes from and by its content.

### Routing table

| Message                                            | Goes to                                       |
|----------------------------------------------------|-----------------------------------------------|
| `ping`, `pong`                                     | `net`                                         |
| `version`, `verack`, `sendheaders`                 | `net`                                         |
| `headers`, `block`, `notfound` answering a request | the waiting [request](#requests)              |
| `headers` answering no request                     | the `block-sync` queue                        |
| `inv` containing at least one `MSG_BLOCK`          | the `block-sync` queue                        |
| *every other message*, including other `inv`       | dropped in v0.1                               |

For `inv`, `net` keeps only `MSG_BLOCK` entries in their original order. It drops empty results, re-encodes
mixed inventory and forwards block-only payloads unchanged. Each announcement enters the queue once as
`{peer, command, payload}`. The [standard machine](../block-sync/state-machines.md#idle) selects the block hash
to follow. A full queue stops the node ([queue](../block-sync/state-machines.md#queue)).

---

## Stopping

`net` stops when the node asks it to ([lifecycle](../../architecture/overview.md#lifecycle)), or on a node failure of its
own. Other modules cannot stop it.

`net` closes every connection: a message being written is finished, messages queued for sending are dropped, and the
TCP connection is closed. A connection flow in progress and a wait to reconnect end at once. `net` waits up to 5 seconds
for the connections to close, then aborts the ones still open. Requests that were waiting for an answer fail with
`Disconnected`. `keep_connected` is kept, so the same peers are connected at the next start-up.

---

## Interface

Direct calls. In v0.1 the callers are `block-sync` and, for everything but `get_headers` and `get_blocks`,
[rpc](../rpc/README.md). Every call that takes a peer id, except `get_peer`, fails for an unknown one.

### get_peers(state?, features?)

Returns known peers: `peer-list` rows with their in-memory fields. With `state`, only the peers in that state; with
`features`, only the peers whose features include all of the given services.

### get_peer(id)

Return the peer from `peer-list` with its in-memory fields, or not found

### add_peer(address)

Adds the peer to `peer-list` as `known`, with `keep_connected` cleared; does not connect to it. For an address that is
already known, returns that peer.

### remove_peer(id)

Removes the peer from `peer-list`. Fails for a peer that is `connecting` or `connected`, or that `net` is waiting to
reconnect to: it must be disconnected first.
Messages the peer sent before the removal may still be in the queue; if the peer is added again, they carry its `id` as
well.

### connect(id)

Sets the peer's `keep_connected`, and starts the connection flow with the peer if it is `known`; starts nothing if it
is `connecting` or `connected`, or if `net` is waiting to reconnect to it.

### disconnect(id)

Clears the peer's `keep_connected`, and stops the connection with the peer and the reconnects to it; its state becomes
`known` and it stays in `peer-list`. The connection is closed as on [stopping](#stopping); `disconnect` does not wait
for it.
Stops nothing for a `known` peer that `net` is not reconnecting to.

### get_headers(id, locator, stop)

Sends `getheaders` with the locator and the stop hash to the peer and returns the headers of its answer, possibly none
([requests](#requests)).

### get_blocks(id, hashes)

Sends `getdata` (`MSG_WITNESS_BLOCK`, BIP144) for the hashes to the peer and returns, for each hash, the block, or
nothing when the peer answered `notfound` ([requests](#requests)).

---

## Configuration

```toml
[net]
peers = []                 # peers to add and connect to (see "Peers"): ["ip:port"]; host names are not resolved
clear_peer_list = false    # empty peer-list at start-up, so only the configured peers remain
reconnect_delay_secs = 30  # delay before reconnecting to a peer whose connection ended
request_timeout_secs = 60  # how long a request waits for its answer
```
