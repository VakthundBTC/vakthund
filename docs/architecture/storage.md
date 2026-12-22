# Storage

## Introduction

A **store** is the unit of atomicity: a set of tables written together in all-or-nothing updates.

- Data that MUST change atomically together, or whose writes MUST keep their order, MUST be in the same store.
- A store belongs to exactly one module.
- There is no atomicity and no write ordering across stores.
- A failed read or write of a store is a node failure, and the node stops.

| Module | Store       | Tables                                                 | Path                                 |
|--------|-------------|--------------------------------------------------------|--------------------------------------|
| chain  | `chain`     | `coins`, `undo`, `active`, `meta`, `headers`, `blocks` | `<datadir>/<network>/chain/`         |
| net    | `peer-list` | `peer-list`                                            | `<datadir>/<network>/net/peer-list/` |

`block-sync` has no store.

### Engine

Every store in v0.1 is a separate RocksDB instance in its own directory, and each table is a column family of it. Each
table sets its own RocksDB options; the `Tuning` column of each table below lists them:

- bloom filter: for tables read by key;
- blob files: for large values, kept apart from the keys;
- cache: the table uses the block cache the store's tables share, sized by the module's configuration (RocksDB's
  default if the module has none). A table without it caches nothing. Values in blob files are never cached.

The write-ahead log stays on. All tables of a store share it, so after a crash RocksDB recovers every table of the store
to the same point: the last writes can be missing, but never a write without the writes before it.

----

## Stores

## chain

| Table     | Key        | Value                                                                                   | Tuning              |
|-----------|------------|-----------------------------------------------------------------------------------------|---------------------|
| `coins`   | outpoint   | amount, scriptPubKey, height, coinbase flag                                             | bloom filter, cache |
| `undo`    | block hash | the coins the block spent (amount, scriptPubKey, height, coinbase flag), in input order | blob files          |
| `active`  | height     | block hash, block time and median time past of the active chain at that height          | cache               |
| `meta`    | `tip`      | block hash and height of the tip                                                        | cache               |
| `headers` | block hash | header (80 bytes), height, cumulative chain work, has block                             | bloom filter, cache |
| `blocks`  | block hash | block in consensus encoding, including witness data                                     | blob files          |

The UTXO set and the tip are in one store, so a block is applied or reverted together with the tip move. Only valid
headers are stored.

## peer-list

| Table       | Key                      | Value                                                                                           | Tuning              |
|-------------|--------------------------|-------------------------------------------------------------------------------------------------|---------------------|
| `peer-list` | peer address (`ip:port`) | `keep_connected` and the features recorded for the peer ([net](../modules/net/README.md#state)) | bloom filter, cache |

----

## Write ordering

> Note: We use 1,2,3... when the order is important and dots when not. Writes to one store keep their order after a
> crash ([engine](#engine)), so no write needs to be synced.

### First start

- The `chain` writes one batch with the genesis: the block to `blocks`, its header to `headers`, and `active` and `meta`.

### Storing headers

- Write by batches into `headers`

### Storing a block

- One batch per block: the block to `blocks` and `has block` set in its `headers` entry

### Connecting a block to the tip block

Check the block is already in `blocks`. The `chain` writes one batch:

- apply the net per-outpoint UTXO diff to `coins` (put spendable new outputs not spent in the same block, delete
  persistent spent outputs; provably unspendable outputs and outputs both created and spent in the same block are not
  written);
- store the block's `undo` entry with every non-coinbase spent coin in forward input order (including coins created
  earlier in the same block);
- set `active` at the block's height;
- set `meta.tip` = the block hash and height.

### Disconnecting the tip block

`chain` writes one batch:

1. for each transaction, last to first: remove the outputs it created from `coins`, then save the coins its inputs
   spent from the block's `undo`. In this order an output created and spent in the same block ends up removed;
2. remove `undo` entry;
3. remove height record from `active`;
4. set `meta.tip` = its parent hash and height.

The disconnected block stays in `blocks`.
