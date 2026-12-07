# Communication

This file is mostly refer to ([net](../modules/net/README.md)) module. It gives a high-level overview of how we
establish connections with peers and exchange messages.

## Connecting to the peer

```mermaid
sequenceDiagram
    autonumber
    participant N as net
    participant P as peer
    N ->> P: TCP connect
    Note over N: peer state = connected
    N -) P: features
    P -) N: features
    Note over N: store peer features in peer-list
    N -) P: sendheaders
    Note over P: announces new blocks with headers (BIP130)
```

### Features

TBD

### sendheaders

`net` sends `sendheaders` (BIP130, empty payload) once the features are exchanged. The peer then announces new blocks
with `headers` messages instead of `inv` ([standard mode](mode-standard.md)).

---

## Pings

```mermaid
sequenceDiagram
    participant N as net
    participant P as peer
    loop every 30 s
        N -) P: ping (nonce)
        P -) N: pong (nonce)
    end
    P -) N: ping (nonce)
    N -) P: pong (nonce)
```

### Missing pong

If the pong is missing we disconnect the peer; its state becomes `known` and `net` reconnects after
`reconnect_delay_secs`.

---

## Requesting a peer

A request is a direct call to `net` that returns the peer's answer ([requests](../modules/net/README.md#requests)).

```mermaid
sequenceDiagram
    autonumber
    participant S as block-sync
    participant N as net
    participant C as connection to the peer
    participant P as peer
    S ->> N: net.get_headers(peer, locator, stop)
    Note over N: check the peer is connected<br/>build getheaders
    N -) C: getheaders, reply channel
    C -) P: getheaders
    P -) C: headers
    Note over C: matches the request:<br/>empty, or first header's parent in the locator
    C -) N: headers, through the reply channel
    N -->> S: headers
    Note over N: no answer within request_timeout_secs — timeout<br/>the connection ends — disconnected
```

---

## Header announcements

```mermaid
sequenceDiagram
    autonumber
    participant P as peer
    participant C as connection to the peer
    participant Q as block-sync queue
    participant S as block-sync
    P -) C: headers
    Note over C: answers no request — an announcement
    C -) Q: push {peer, "headers", payload}
    Q -) S: consume {peer, "headers", payload}
    Note over S: standard mode — processing headers
```

Every other message that answers no request, `inv` included, is dropped
([routing table](../modules/net/README.md#routing-table)).

### Example

`block-sync` asks a peer for the headers that follow its tip at height 1000. The peer's chain extends ours.

```mermaid
sequenceDiagram
    autonumber
    participant S as block-sync
    participant N as net
    participant P as peer
    Note over S: build the block locator<br/>heights 1000 … 990, 988, 984, … 480, 0
    S ->> N: net.get_headers(peer, locator, stop = 0)
    N -) P: getheaders
    Note over P: first locator hash on its chain: height 1000<br/>take up to 2000 headers after it
    P -) N: headers (heights 1001 … 3000)
    Note over N: first header's parent is in the locator — the answer
    N -->> S: 2000 headers
```

> Note: P2P messages carry no request id. `net` recognises the `headers` message as the answer to the `getheaders` by
the peer it comes from and by its content: the first header's parent is a block from the locator.
