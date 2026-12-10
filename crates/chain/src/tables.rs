//! Tables of the `chain` store (`docs/architecture/storage.md`, "chain"). Numbers in keys are
//! big-endian, so key order is numeric order; numbers in values are little-endian.

use bitcoin::block::Header;
use bitcoin::encoding::{decode_from_slice, decode_from_slice_unbounded, encode_to_vec};
use bitcoin::pow::Work;
use bitcoin::{Block, BlockHash, BlockHeight, BlockMtp, BlockTime, OutPoint, TxOut, Txid};
use interfaces::chain::{Coin, HeaderEntry};
use store::{DecodeError, Table, TableSpec};

pub struct Coins;
pub struct Undo;
pub struct Active;
pub struct Meta;
pub struct Headers;
pub struct Blocks;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveEntry {
    pub hash: BlockHash,
    pub time: BlockTime,
    pub median_time_past: BlockMtp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaKey {
    Tip,
}

/// The tip's chain work is in its header entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TipRecord {
    pub hash: BlockHash,
    pub height: BlockHeight,
}

impl Table for Coins {
    const SPEC: TableSpec = TableSpec {
        name: "coins",
        bloom_filter: Some(10.0),
        blob_files: false,
        block_cache: true,
    };
    type Key = OutPoint;
    type Value = Coin;

    /// Txid (32 bytes), then vout (4 bytes).
    fn encode_key(key: &OutPoint) -> Vec<u8> {
        let mut bytes = key.txid.to_byte_array().to_vec();
        bytes.extend_from_slice(&key.vout.to_be_bytes());
        bytes
    }

    fn decode_key(mut bytes: &[u8]) -> Result<OutPoint, DecodeError> {
        let txid = Txid::from_byte_array(take(&mut bytes)?);
        let vout = u32::from_be_bytes(take(&mut bytes)?);
        finish(bytes)?;
        Ok(OutPoint { txid, vout })
    }

    fn encode_value(value: &Coin) -> Vec<u8> {
        let mut bytes = Vec::new();
        encode_coin(value, &mut bytes);
        bytes
    }

    fn decode_value(mut bytes: &[u8]) -> Result<Coin, DecodeError> {
        let coin = decode_coin(&mut bytes)?;
        finish(bytes)?;
        Ok(coin)
    }
}

impl Table for Undo {
    const SPEC: TableSpec = TableSpec {
        name: "undo",
        bloom_filter: None,
        blob_files: true,
        block_cache: false,
    };
    type Key = BlockHash;
    /// The coins the block spent, in input order.
    type Value = Vec<Coin>;

    fn encode_key(key: &BlockHash) -> Vec<u8> {
        key.to_byte_array().to_vec()
    }

    fn decode_key(bytes: &[u8]) -> Result<BlockHash, DecodeError> {
        decode_hash(bytes)
    }

    /// The number of coins (4 bytes), then the coins.
    fn encode_value(value: &Vec<Coin>) -> Vec<u8> {
        let count = u32::try_from(value.len()).unwrap_or(u32::MAX);
        let mut bytes = count.to_le_bytes().to_vec();
        for coin in value {
            encode_coin(coin, &mut bytes);
        }
        bytes
    }

    fn decode_value(mut bytes: &[u8]) -> Result<Vec<Coin>, DecodeError> {
        let count = u32::from_le_bytes(take(&mut bytes)?);
        let coins = (0..count)
            .map(|_| decode_coin(&mut bytes))
            .collect::<Result<_, _>>()?;
        finish(bytes)?;
        Ok(coins)
    }
}

impl Table for Active {
    const SPEC: TableSpec = TableSpec {
        name: "active",
        bloom_filter: None,
        blob_files: false,
        block_cache: true,
    };
    type Key = BlockHeight;
    type Value = ActiveEntry;

    fn encode_key(key: &BlockHeight) -> Vec<u8> {
        key.to_u32().to_be_bytes().to_vec()
    }

    fn decode_key(mut bytes: &[u8]) -> Result<BlockHeight, DecodeError> {
        let height = u32::from_be_bytes(take(&mut bytes)?);
        finish(bytes)?;
        Ok(BlockHeight::from_u32(height))
    }

    /// Hash (32 bytes), time (4 bytes), median time past (4 bytes).
    fn encode_value(value: &ActiveEntry) -> Vec<u8> {
        let mut bytes = value.hash.to_byte_array().to_vec();
        bytes.extend_from_slice(&value.time.to_u32().to_le_bytes());
        bytes.extend_from_slice(&value.median_time_past.to_u32().to_le_bytes());
        bytes
    }

    fn decode_value(mut bytes: &[u8]) -> Result<ActiveEntry, DecodeError> {
        let hash = BlockHash::from_byte_array(take(&mut bytes)?);
        let time = BlockTime::from_u32(u32::from_le_bytes(take(&mut bytes)?));
        let median_time_past = BlockMtp::from_u32(u32::from_le_bytes(take(&mut bytes)?));
        finish(bytes)?;
        Ok(ActiveEntry {
            hash,
            time,
            median_time_past,
        })
    }
}

impl Table for Meta {
    const SPEC: TableSpec = TableSpec {
        name: "meta",
        bloom_filter: None,
        blob_files: false,
        block_cache: true,
    };
    type Key = MetaKey;
    type Value = TipRecord;

    fn encode_key(key: &MetaKey) -> Vec<u8> {
        match key {
            MetaKey::Tip => b"tip".to_vec(),
        }
    }

    fn decode_key(bytes: &[u8]) -> Result<MetaKey, DecodeError> {
        match bytes {
            b"tip" => Ok(MetaKey::Tip),
            _ => Err(DecodeError(format!("unknown meta key: {bytes:?}"))),
        }
    }

    /// Hash (32 bytes), height (4 bytes).
    fn encode_value(value: &TipRecord) -> Vec<u8> {
        let mut bytes = value.hash.to_byte_array().to_vec();
        bytes.extend_from_slice(&value.height.to_u32().to_le_bytes());
        bytes
    }

    fn decode_value(mut bytes: &[u8]) -> Result<TipRecord, DecodeError> {
        let hash = BlockHash::from_byte_array(take(&mut bytes)?);
        let height = BlockHeight::from_u32(u32::from_le_bytes(take(&mut bytes)?));
        finish(bytes)?;
        Ok(TipRecord { hash, height })
    }
}

impl Table for Headers {
    const SPEC: TableSpec = TableSpec {
        name: "headers",
        bloom_filter: Some(10.0),
        blob_files: false,
        block_cache: true,
    };
    type Key = BlockHash;
    type Value = HeaderEntry;

    fn encode_key(key: &BlockHash) -> Vec<u8> {
        key.to_byte_array().to_vec()
    }

    fn decode_key(bytes: &[u8]) -> Result<BlockHash, DecodeError> {
        decode_hash(bytes)
    }

    /// Header (80 bytes), height (4 bytes), chain work (32 bytes, big-endian), has block (1 byte).
    fn encode_value(value: &HeaderEntry) -> Vec<u8> {
        let mut bytes = encode_to_vec(&value.header);
        bytes.extend_from_slice(&value.height.to_u32().to_le_bytes());
        bytes.extend_from_slice(&value.chain_work.to_be_bytes());
        bytes.push(u8::from(value.has_block));
        bytes
    }

    fn decode_value(mut bytes: &[u8]) -> Result<HeaderEntry, DecodeError> {
        let header: [u8; 80] = take(&mut bytes)?;
        let header = decode_from_slice::<Header>(&header)
            .map_err(|error| DecodeError(format!("invalid header: {error:?}")))?;
        let height = BlockHeight::from_u32(u32::from_le_bytes(take(&mut bytes)?));
        let chain_work = Work::from_be_bytes(take(&mut bytes)?);
        let has_block = decode_flag(&mut bytes)?;
        finish(bytes)?;
        Ok(HeaderEntry {
            header,
            height,
            chain_work,
            has_block,
        })
    }
}

impl Table for Blocks {
    const SPEC: TableSpec = TableSpec {
        name: "blocks",
        bloom_filter: None,
        blob_files: true,
        block_cache: false,
    };
    type Key = BlockHash;
    type Value = Block;

    fn encode_key(key: &BlockHash) -> Vec<u8> {
        key.to_byte_array().to_vec()
    }

    fn decode_key(bytes: &[u8]) -> Result<BlockHash, DecodeError> {
        decode_hash(bytes)
    }

    /// Consensus encoding, including witness data.
    fn encode_value(value: &Block) -> Vec<u8> {
        encode_to_vec(value)
    }

    fn decode_value(bytes: &[u8]) -> Result<Block, DecodeError> {
        decode_from_slice(bytes).map_err(|error| DecodeError(format!("invalid block: {error:?}")))
    }
}

/// Height (4 bytes), coinbase flag (1 byte), then the output in consensus encoding.
fn encode_coin(coin: &Coin, bytes: &mut Vec<u8>) {
    bytes.extend_from_slice(&coin.height.to_u32().to_le_bytes());
    bytes.push(u8::from(coin.is_coinbase));
    bytes.extend_from_slice(&encode_to_vec(&coin.output));
}

fn decode_coin(bytes: &mut &[u8]) -> Result<Coin, DecodeError> {
    let height = BlockHeight::from_u32(u32::from_le_bytes(take(bytes)?));
    let is_coinbase = decode_flag(bytes)?;
    let output = decode_from_slice_unbounded::<TxOut>(bytes)
        .map_err(|error| DecodeError(format!("invalid output: {error:?}")))?;
    Ok(Coin {
        output,
        height,
        is_coinbase,
    })
}

fn decode_hash(mut bytes: &[u8]) -> Result<BlockHash, DecodeError> {
    let hash = BlockHash::from_byte_array(take(&mut bytes)?);
    finish(bytes)?;
    Ok(hash)
}

fn decode_flag(bytes: &mut &[u8]) -> Result<bool, DecodeError> {
    match take(bytes)? {
        [0] => Ok(false),
        [1] => Ok(true),
        [flag] => Err(DecodeError(format!("invalid flag: {flag}"))),
    }
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N], DecodeError> {
    let (head, rest) = bytes
        .split_first_chunk::<N>()
        .ok_or_else(|| DecodeError(format!("expected {N} more bytes, got {}", bytes.len())))?;
    *bytes = rest;
    Ok(*head)
}

fn finish(bytes: &[u8]) -> Result<(), DecodeError> {
    if bytes.is_empty() {
        Ok(())
    } else {
        Err(DecodeError(format!(
            "{} unexpected bytes at the end",
            bytes.len()
        )))
    }
}
