# chain

`chain` accepts new blocks, validates them, appends them to the current active chain and updates the tip. It is the CRUD
for tip, headers and blocks. It has no business logic except validating headers and blocks and updating the tip when a
block is sequential (its parent is the tip block).

`chain` maintains the UTXO set of the active chain. The tip is stored together with the UTXO set, so every change of the
UTXO set and the tip is atomic.

Decisions about which headers and blocks to fetch, which chain is active, and when the tip is rolled back belong
to [block-sync](../block-sync/README.md).

--- 

## State

| State                                                            | Table     |
|------------------------------------------------------------------|-----------|
| UTXO set                                                         | `coins`   |
| Undo data per block                                              | `undo`    |
| Active chain by height: block hash, block time, median time past | `active`  |
| Tip                                                              | `meta`    |
| Valid headers with height, cumulative chain work                 | `headers` |
| Blocks                                                           | `blocks`  |

All tables are in the `chain` store ([storage.md](../../architecture/storage.md)).

`chain` also keeps every stored header entry and the active chain by height in memory. They are loaded from the store
at start, and every write updates the store first and then memory, so memory never gets ahead of the store. Reads of
headers and of the active chain are served from memory.

---

## Genesis

On the very first start `chain` stores the network's genesis header and block, and sets the tip to the genesis block at
height 0. The genesis coinbase output is not added to the UTXO set, as in Bitcoin Core.

---

## Validation

Consensus rules are the ones active at the height of the header or block on the network in use (main, testnet4,
regtest; signet is not supported in v0.1). The `chain` module validates headers and blocks with the constants of the
[consensus parameters](#consensus-parameters) table below. From rust-bitcoin's network parameters `chain` takes
the proof-of-work parameters (proof-of-work limit, target spacing, target timespan, the min-difficulty flag and the
no-retargeting flag), the BIP34, BIP65 and BIP66 heights and the BIP94 flag; their values match the table. The other
constants of the table are `chain`'s own.

### Consensus parameters

Values as in Bitcoin Core `kernel/chainparams.cpp`. A rule "from height h" is active for blocks at height h and above.

| Constant                               | main                                                                            | testnet4 | regtest |
|----------------------------------------|---------------------------------------------------------------------------------|----------|---------|
| BIP34 height (height in coinbase)      | 227931, hash `000000000000024b89b42a942fe0d9fea3bb44ab7bd1b19115dd6a759c0808b8` | 1        | 1       |
| BIP66 height (strict DER)              | 363725                                                                          | 1        | 1       |
| BIP65 height (CHECKLOCKTIMEVERIFY)     | 388381                                                                          | 1        | 1       |
| CSV height (BIP68, BIP112, BIP113)     | 419328                                                                          | 1        | 1       |
| SegWit height (BIP141, BIP143, BIP147) | 481824                                                                          | 1        | 0       |
| Subsidy halving interval, blocks       | 210000                                                                          | 210000   | 150     |
| Coinbase maturity, blocks              | 100                                                                             | 100      | 100     |
| BIP94 enforced (testnet4 rules)        | no                                                                              | yes      | no      |

Script verification flags of a block, as Bitcoin Core's `GetBlockScriptFlags`:

| Flag                         | Active                 |
|------------------------------|------------------------|
| `P2SH`, `WITNESS`, `TAPROOT` | every block            |
| `DERSIG`                     | from the BIP66 height  |
| `CHECKLOCKTIMEVERIFY`        | from the BIP65 height  |
| `CHECKSEQUENCEVERIFY`        | from the CSV height    |
| `NULLDUMMY`                  | from the SegWit height |

Two main blocks are exceptions whose base flags (`P2SH`, `WITNESS`, `TAPROOT`) are replaced by the listed flags before
applying the height-activated flags above:

| Block hash                                                         | Flags             |
|--------------------------------------------------------------------|-------------------|
| `00000000000002dc756eebf4f49723ed8d30cc28a5f108eb94b1ba88ac4f9c22` | none              |
| `0000000000000000000f14c35b2d841e986ab5441de8c585d5ffe55ea1e395ad` | `P2SH`, `WITNESS` |

### Headers

As Bitcoin Core's `CheckBlockHeader` and `ContextualCheckBlockHeader`:

- proof of work: the header hash is at most the target encoded in `bits`;
- `bits` equals the required target (`GetNextWorkRequired`);
- timestamp above the median time past of the previous 11 blocks and at most 2 hours in the future;
- version at least the minimum required after BIP34, BIP66 and BIP65;
- BIP94 networks only (testnet4): a header at a height that is a multiple of 2016 has a timestamp of at least the
  parent's timestamp minus 600 seconds (`MAX_TIMEWARP`, `time-timewarp-attack`);
- BIP94 networks only (testnet4): the retarget at a height that is a multiple of 2016 derives the new target from the
  `bits` of the first header of the finished period, not of the last (`CalculateNextWorkRequired`).

Contextual checks need the parent header, so the parent of the first header of a call MUST be stored.

### Chain work

The work of a header is the expected number of hash evaluations needed to meet its target, as Bitcoin Core's
`GetBlockProof`:

```
target = the 256-bit integer encoded by the header's `bits`
work   = floor(2^256 / (target + 1))
```

The chain work of a header is the sum of the work of the header and of all its ancestors: the chain work of the genesis
header is its work; the chain work of every other header is the chain work of its parent plus its work.
`store_headers` computes it from `bits` after the `bits` check above, stores it in the header entry and returns it as
`last_chain_work`. The chain work of the tip is the chain work of the tip block's header
entry, returned by `tip`.

Two header chains are compared by chain work, never by height: the chain whose last header has the greater chain work
has more work. On equal chain work the node keeps its current chain, as Bitcoin Core.

### Blocks

Block checks run in two groups. The first needs only the block (and its height) and runs in `store_block`; the second
needs the active chain and the UTXO set and runs in `connect_block`.

#### Block structure and commitment checks

Checks run in `store_block` (a rejection returns `invalid-block` and does not blacklist the block hash in `block-sync`):

- non-empty block, block weight limit (4 000 000 WU), exactly one coinbase at position 0;
- `CheckTransaction` for every transaction (non-empty inputs and outputs, output sum within `MAX_MONEY`, no duplicate
  inputs, coinbase `scriptSig` 2..=100 bytes, no null prevout in non-coinbase transactions);
- Merkle root and no Merkle-tree duplicate mutation (`bad-txnmrklroot`);
- BIP141 witness commitment from `segwit_height` onward (`bad-witness-commitment`), and no witness data before
  `segwit_height` (`unexpected-witness`);
- legacy sigop limit (`bad-blk-sigops`).

A block that fails decoding in `net` or fails `store_block` is not marked invalid in `block-sync`, so `block-sync` may
request it from other peers. Only a block that passes `store_block` and fails `connect_block` is added to
`invalid_blocks`; v0.1 accepts this gap.

#### Check with context

As Bitcoin Core's `ContextualCheckBlock` and `ConnectBlock` we check the block against the active chain and the UTXO
set. A failure means the block is invalid by consensus:

- transaction finality, BIP34 coinbase height;
- BIP30: a transaction does not overwrite an unspent output (with Core's exceptions);
- `Consensus::CheckTxInputs`: inputs exist and are unspent, coinbase maturity (100 blocks), amounts in range, inputs
  cover outputs;
- BIP68 sequence locks, using the median time past stored in `active`;
- block sigop cost limit (80 000), counting P2SH and witness sigops;
- script verification of every input;
- coinbase outputs at most subsidy plus fees.

Header and contextual block rejections carry Bitcoin Core's reject reasons (`high-hash`, `bad-diffbits`,
`bad-txns-inputs-missingorspent`, `bad-cb-amount`, etc.); `store_block` groups weight, Merkle-mutation and witness
commitment failures under the labels listed above.

---

## Interface

Direct calls. In v0.1 the only caller is `block-sync`. `connect_block` and `disconnect_tip` MUST NOT overlap; all
other calls may run concurrently ([execution](#execution)).

### Headers

| Call            | Input                                                                             | Output                                                                                                                                                                |
|-----------------|-----------------------------------------------------------------------------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `store_headers` | headers in chain order, each extending the previous and optional `min_chain_work` | `ok {first_height, last_height, last_chain_work}`, or `rejected {index, reason}`, or `not_connected` if the first header's parent is not stored, or `not_enough_work` |
| `header`        | block hash                                                                        | stored header entry `{header, height, chain_work, has_block}`, or not found; `has_block` is true when the block is in `blocks`                                        |
| `header_at`     | height                                                                            | header entry of the active chain at that height, or not found                                                                                                         |

`store_headers`:

1. The parent of the first header MUST be stored, otherwise `not_connected`.
2. Validate the headers ([headers](#headers)) and compute their chain work ([chain work](#chain-work)). If a header is
   invalid: `rejected {index, reason}`, with the index of the first invalid header.
3. If `min_chain_work` is given, the chain work of the last header MUST be greater than it. Otherwise`not_enough_work`.
4. Store the headers with their height and chain work
   ([storage.md](../../architecture/storage.md#storing-headers)).

A rejection (`not_connected`, `rejected`, `not_enough_work`) writes nothing.

### Blocks

| Call            | Input      | Output                           |
|-----------------|------------|----------------------------------|
| `store_block`   | block      | `stored`, or `rejected {reason}` |
| `connect_block` | block hash | new tip, or `rejected {reason}`  |
| `block`         | block hash | stored block, or not found       |

`store_block`:

1. The block's header MUST be stored; otherwise `rejected {unknown-header}`.
2. Run the block structure and commitment checks ([block validation](#blocks)). If one fails: `rejected {reason}` and
   nothing is written.
3. Store the block and set `has_block` in its header entry, in one batch
   ([storage.md](../../architecture/storage.md#storing-a-block)). Storing a block that is already stored writes nothing
   and returns `stored`.

`connect_block`:

1. The block's header MUST be stored; otherwise `rejected {unknown-header}`.
2. The block MUST be stored; otherwise `rejected {no-block}`.
3. The block's parent MUST be the tip block; otherwise `rejected {not-sequential}`.
4. Read the block from `blocks` and run the contextual and UTXO checks of the [block validation](#blocks). If invalid:
   `rejected {reason}` and nothing is written. Every such rejection is a consensus failure.
5. Apply the block to the UTXO set and move the
   tip ([storage.md](../../architecture/storage.md#connecting-a-block-to-the-tip-block)).

### Tip and UTXO set

| Call             | Input    | Output                                                                                                                                                                                                                                            |
|------------------|----------|---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `tip`            | —        | `{hash, height, chain_work}` of the tip block                                                                                                                                                                                                     |
| `disconnect_tip` | —        | new tip. Removes the outputs the tip block created, restores the coins from its `undo` entry and moves the tip to its parent ([storage.md](../../architecture/storage.md#disconnecting-the-tip-block)). The genesis block cannot be disconnected. |
| `coin`           | outpoint | the unspent output, or not found                                                                                                                                                                                                                  |

---

## Execution

Each call runs its handler directly.

| Calls                                                                              | Run in                              |
|------------------------------------------------------------------------------------|-------------------------------------|
| `tip`, `header`, `header_at`                                                       | the caller's task, read from memory |
| `store_headers`, `store_block`, `connect_block`, `disconnect_tip`, `block`, `coin` | the runtime's blocking thread pool  |

`connect_block` checks the scripts of a block on rayon's global thread pool and waits for the result. The node creates
the pool at start-up, with one thread per core, except one.

Calls may run concurrently, except `connect_block` and `disconnect_tip`: they MUST NOT overlap with each other or with
themselves. The caller MUST ensure it. Currently, the `block-sync` is the only module that calls them, and it
awaits each call before it makes the next.

A handler in the blocking thread pool runs to its end even if the caller stops waiting for it. So the caller MUST NOT
abandon a `connect_block` or `disconnect_tip` call, for example with a timeout.

A rejection (`rejected`, `not_connected`, not found) is an answer to the caller. Any other failure of a handler, such as
a failed store read or write or a panic, is a node failure: it is returned to the caller, which MUST stop the node.

---

## Configuration

```toml
[chain]
cache_mib = 768 # RocksDB block cache of the chain store
```
