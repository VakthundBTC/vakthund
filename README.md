# Vakthund

Vakthund is a Bitcoin full node written in Rust. It downloads the blockchain from peers you trust, validates every
header and block, and then follows new blocks and reorgs.

v0.1 has no transaction relay, mempool, mining or wallet.

**Documentation:** [docs/README.md](docs/README.md)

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

All options: [configuration](docs/architecture/overview.md#configuration).

## CLI and RPC

```bash
vakthund-cli --config vakthund.toml status                   # mode and state of the sync
vakthund-cli --config vakthund.toml tip                      # the latest connected block
vakthund-cli --config vakthund.toml header-at 100            # the header at height 100
vakthund-cli --help                                          # all commands
```

The CLI uses JSON-RPC over a Unix socket, which is always on. To also serve it over TCP, add this to `vakthund.toml`:

```toml
[rpc]
enabled = true                # listens on 127.0.0.1:8332 on main
```

```bash
curl -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"get_header_at","params":{"height":100}}' \
  http://127.0.0.1:8332
```

All methods: [RPC documentation](docs/modules/rpc/README.md).
