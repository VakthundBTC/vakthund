# rpc

`rpc` lets clients on the same computer query and control the node with JSON-RPC 2.0. It has no state and no store:
every method is a call to [net](../net/README.md#interface), [chain](../chain/README.md#interface) or
[block-sync](../block-sync/README.md#interface). The methods are Vakthund's own, not Bitcoin Core's.

---

## Transports

| Transport          | Enabled                                                 | Address                             |
|--------------------|---------------------------------------------------------|-------------------------------------|
| Unix domain socket | always                                                  | `<datadir>/<network>/vakthund.sock` |
| TCP                | with `enabled = true` ([configuration](#configuration)) | `bind`, by default only `127.0.0.1` |

- The socket file is readable and writable only for the user who runs the node. At start-up a socket file left behind by
  a crash is replaced; one that another process listens on is a start-up failure.
- The TCP server has no authentication: every client that reaches its address can call every method, `stop` included.

---

## Requests

A request has the members `jsonrpc` (`"2.0"`), `id`, `method` and `params`. Parameters are given by name, as an object;
unknown ones are ignored. The answer has the request's `id` and either `result` or `error`.

- The request MUST have the header `Content-Type: application/json`; otherwise it gets status 415.
- The body is at most 2 MiB; a larger one gets status 413.
- A batch has at most 100 requests.
- An answer, also to a whole batch, is at most 16 MiB. A larger one is replaced by an [error](#errors).
- Each transport handles at most `max_requests` HTTP requests at once; a further one gets status 429. A batch counts as
  one.
- A request without `id` is a notification: it is not executed, and gets status 200 with the body `null`.

---

## Methods

Hashes are hex in Bitcoin's usual reversed byte order, and chain work is 32 bytes of hex. A parameter with `?` is
optional. A header, block, coin or peer that is not found is the result `null`, not an error.

### Node

| Method       | Parameters | Result                                                                                                                   |
|--------------|------------|--------------------------------------------------------------------------------------------------------------------------|
| `get_status` | —          | `network`, and `sync` with `mode` and `state` ([status](../block-sync/README.md#interface)), `null` until it has started |
| `stop`       | —          | `null`; the node then shuts down ([lifecycle](../../architecture/overview.md#lifecycle))                                 |

### Chain

| Method          | Parameters     | Result                                                                                                                    |
|-----------------|----------------|---------------------------------------------------------------------------------------------------------------------------|
| `get_tip`       | —              | `hash`, `height`, `chain_work`                                                                                            |
| `get_header`    | `hash`         | `hash`, `height`, `chain_work`, `has_block`, `version`, `prev_blockhash`, `merkle_root`, `time`, `bits`, `nonce`          |
| `get_header_at` | `height`       | the header of the active chain at the height, as `get_header`                                                             |
| `get_block`     | `hash`         | `hash`, `version`, `prev_blockhash`, `merkle_root`, `time`, `bits`, `nonce`, `tx_count`, `txids`, `hex` (the whole block) |
| `get_coin`      | `txid`, `vout` | the unspent output: `value_sat`, `script_pubkey_hex`, `height`, `is_coinbase`                                             |

`get_header` and `get_block` also return headers and blocks that are stored but not on the active chain.

### Peers

A peer is `id`, `address`, `keep_connected`, `state` (`known`, `connecting` or `connected`) and `features` (`services`,
`version`, `user_agent`; `null` until the first connection).

| Method            | Parameters                     | Result                                                            |
|-------------------|--------------------------------|-------------------------------------------------------------------|
| `get_peers`       | `state`?, `required_features`? | the peers ([get_peers](../net/README.md#get_peersstate-features)) |
| `get_peer`        | `id`                           | the peer                                                          |
| `add_peer`        | `address` (`ip:port`)          | `id`                                                              |
| `remove_peer`     | `id`                           | `null`                                                            |
| `connect_peer`    | `id`                           | `null`                                                            |
| `disconnect_peer` | `id`                           | `null`                                                            |

---

## Errors

| Code     | Meaning                                                             |
|----------|---------------------------------------------------------------------|
| `-32700` | the request is not valid JSON                                       |
| `-32600` | not a valid JSON-RPC 2.0 request                                    |
| `-32601` | unknown method                                                      |
| `-32602` | invalid parameters                                                  |
| `-32603` | internal error: a failure of `chain` or of the `peer-list` store    |
| `-32008` | the answer is larger than 16 MiB                                    |
| `-32010` | a batch of more than 100 requests                                   |
| `-32011` | the answer to a batch is larger than 16 MiB                         |
| `-1`     | unknown peer                                                        |
| `-2`     | the peer is connecting or connected, or `net` is reconnecting to it |
| `-3`     | the address gets the same peer id as another known peer             |

A failure of `chain` is returned to the client, and the node keeps running.

A server that cannot accept a connection, for example because too many files are open, tries again after a second.

---

## Command-line tool

`vakthund-cli` calls one method and prints its result as JSON. It connects to the Unix socket given by
`--config <file>`, `--datadir <dir>` with `--network <name>`, or `--socket <path>`, or to the TCP server at
`--rpc <ip:port>`. It waits at most 30 seconds for the answer.

---

## Configuration

```toml
[rpc]
enabled = false            # start the TCP server; the Unix socket is always on
# bind = "127.0.0.1:8332"  # address of the TCP server; optional, the default ports per network are below
max_requests = 100         # requests handled at once, for each transport separately; at least 1
```

| Network    | Default port |
|------------|--------------|
| `main`     | 8332         |
| `testnet4` | 48332        |
| `regtest`  | 18443        |
