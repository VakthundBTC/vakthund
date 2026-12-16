//! The constants of `docs/modules/chain/README.md`, "Consensus parameters".

use bitcoin::network::Params;
use bitcoin::{BlockHash, BlockHeight, Network, TestnetVersion};

/// Bitcoin Core's `MedianTimeSpan`.
pub const MEDIAN_TIME_SPAN: usize = 11;
/// Bitcoin Core's `MAX_FUTURE_BLOCK_TIME`, in seconds.
pub const MAX_FUTURE_BLOCK_TIME: i64 = 2 * 60 * 60;
/// Bitcoin Core's `MAX_TIMEWARP` of BIP94, in seconds.
pub const MAX_TIMEWARP: i64 = 600;
/// Bitcoin Core's `COINBASE_MATURITY`, in blocks: the same on every network.
#[expect(dead_code, reason = "read by connect_block")]
pub const COINBASE_MATURITY: u32 = 100;

#[expect(dead_code, reason = "the rest is read by the block checks")]
pub struct Consensus {
    /// rust-bitcoin's parameters: proof of work, the BIP34, BIP65 and BIP66 heights and BIP94.
    /// The fields below are the constants it does not have.
    pub params: Params,
    /// Main only: the hash of the block at the BIP34 height.
    pub bip34_hash: Option<BlockHash>,
    pub csv_height: BlockHeight,
    pub segwit_height: BlockHeight,
    pub halving_interval: u32,
}

impl Consensus {
    /// `None` for testnet3 and signet, which v0.1 does not support.
    pub fn new(network: Network) -> Option<Self> {
        let consensus = match network {
            Network::Bitcoin => Self {
                params: Params::MAINNET,
                bip34_hash: Some(BlockHash::from_byte_array(MAIN_BIP34_HASH)),
                csv_height: BlockHeight::from_u32(419_328),
                segwit_height: BlockHeight::from_u32(481_824),
                halving_interval: 210_000,
            },
            Network::Testnet(TestnetVersion::V4) => {
                Self::test(Params::TESTNET4, BlockHeight::from_u32(1), 210_000)
            }
            Network::Regtest => Self::test(Params::REGTEST, BlockHeight::ZERO, 150),
            Network::Testnet(_) | Network::Signet => return None,
        };
        Some(consensus)
    }

    /// The constants testnet4 and regtest share: CSV from height 1.
    fn test(params: Params, segwit_height: BlockHeight, halving_interval: u32) -> Self {
        Self {
            params,
            bip34_hash: None,
            csv_height: BlockHeight::from_u32(1),
            segwit_height,
            halving_interval,
        }
    }
}

/// `000000000000024b89b42a942fe0d9fea3bb44ab7bd1b19115dd6a759c0808b8`, in internal byte order.
const MAIN_BIP34_HASH: [u8; 32] = [
    0xb8, 0x08, 0x08, 0x9c, 0x75, 0x6a, 0xdd, 0x15, 0x91, 0xb1, 0xd1, 0x7b, 0xab, 0x44, 0xbb, 0xa3,
    0xfe, 0xd9, 0xe0, 0x2f, 0x94, 0x2a, 0xb4, 0x89, 0x4b, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
