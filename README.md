# Vakthund

Vakthund is a Bitcoin full node written in Rust. It downloads the blockchain from peers you trust, validates every
header and block, and then follows new blocks and reorgs.

v0.1 has no transaction relay, mempool, mining or wallet.

**Documentation:** [vakthundbtc.github.io/vakthund](https://vakthundbtc.github.io/vakthund/)

## Build

You need Rust 1.95 or newer, CMake, a C++ compiler, Clang/LLVM and Boost.

```bash
cargo build --release
```

This builds the node, `target/release/vakthund`, and its command-line client, `target/release/vakthund-cli`.

## Run and sync

Vakthund does not search for peers: give it at least one fully synced, unpruned node that you trust, such as your own
Bitcoin Core. Create `vakthund.toml`:

```toml
network = "main"              # main | testnet4 | regtest
datadir = "/path/to/datadir"  # an absolute path

[net]
peers = ["192.0.2.1:8333"]    # ip:port of your peers
```

Start the node:

```bash
vakthund vakthund.toml
```

The sync starts by itself and continues where it stopped after a restart. It is done when `status` shows the mode
`standard` instead of `ibd`. Every block is stored, so `main` needs hundreds of gigabytes of disk space.

Stop the node with Ctrl+C or with `vakthund-cli stop`.

All options: [configuration](https://vakthundbtc.github.io/vakthund/architecture/overview.html#configuration).

## Docker

The image contains the node and the CLI. Use `datadir = "/data"` in `vakthund.toml`.

```bash
docker build -t vakthund .
```

```bash
docker run -d --name vakthund --stop-timeout 30 \
  -v vakthund-data:/data \
  -v "$PWD/vakthund.toml:/etc/vakthund.toml:ro" \
  vakthund
```

```bash
docker exec vakthund vakthund-cli --config /etc/vakthund.toml status
```

If the build is killed for lack of memory, limit its parallel jobs with `--build-arg JOBS=4`.

## CLI and RPC

```bash
vakthund-cli --config vakthund.toml status  # mode and state of the sync
vakthund-cli --config vakthund.toml tip     # the latest connected block
vakthund-cli --config vakthund.toml peers   # known peers
vakthund-cli --help                         # all commands
```

The CLI uses JSON-RPC over a Unix socket, which is always on. For JSON-RPC over HTTP, add this to `vakthund.toml`:

```toml
[rpc]
enabled = true                # listens on 127.0.0.1:8332 on main
```

```bash
curl -d '{"jsonrpc":"2.0","id":1,"method":"get_tip"}' http://127.0.0.1:8332
```

The HTTP server has no password, so do not expose it to a network.

All methods: [RPC documentation](https://vakthundbtc.github.io/vakthund/modules/rpc/README.html).
