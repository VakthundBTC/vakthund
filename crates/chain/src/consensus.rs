//! The constants of `docs/modules/chain/README.md`, "Consensus parameters".

use bitcoin::network::Params;
use bitcoin::{BlockHash, BlockHeight, Network, TestnetVersion};

#[expect(dead_code, reason = "the rest is read by the block checks")]
pub struct Consensus {
    /// Only the proof-of-work fields are used: the limit, spacing, timespan, min-difficulty and
    /// no-retargeting flags. The other constants are the fields below.
    pub pow: Params,
    pub bip34_height: BlockHeight,
    /// Main only: the hash of the block at the BIP34 height.
    pub bip34_hash: Option<BlockHash>,
    pub bip66_height: BlockHeight,
    pub bip65_height: BlockHeight,
    pub csv_height: BlockHeight,
    pub segwit_height: BlockHeight,
    pub halving_interval: u32,
    pub coinbase_maturity: u32,
    pub bip94: bool,
}

impl Consensus {
    /// `None` for testnet3 and signet, which v0.1 does not support.
    pub fn new(network: Network) -> Option<Self> {
        let consensus = match network {
            Network::Bitcoin => Self {
                pow: Params::MAINNET,
                bip34_height: BlockHeight::from_u32(227_931),
                bip34_hash: Some(BlockHash::from_byte_array(MAIN_BIP34_HASH)),
                bip66_height: BlockHeight::from_u32(363_725),
                bip65_height: BlockHeight::from_u32(388_381),
                csv_height: BlockHeight::from_u32(419_328),
                segwit_height: BlockHeight::from_u32(481_824),
                halving_interval: 210_000,
                coinbase_maturity: 100,
                bip94: false,
            },
            Network::Testnet(TestnetVersion::V4) => Self {
                bip94: true,
                ..Self::test(Params::TESTNET4, BlockHeight::from_u32(1), 210_000)
            },
            Network::Regtest => Self::test(Params::REGTEST, BlockHeight::ZERO, 150),
            Network::Testnet(_) | Network::Signet => return None,
        };
        Some(consensus)
    }

    /// The constants testnet4 and regtest share: every soft fork from height 1, except
    /// SegWit.
    fn test(pow: Params, segwit_height: BlockHeight, halving_interval: u32) -> Self {
        let one = BlockHeight::from_u32(1);
        Self {
            pow,
            bip34_height: one,
            bip34_hash: None,
            bip66_height: one,
            bip65_height: one,
            csv_height: one,
            segwit_height,
            halving_interval,
            coinbase_maturity: 100,
            bip94: false,
        }
    }
}

/// `000000000000024b89b42a942fe0d9fea3bb44ab7bd1b19115dd6a759c0808b8`, in internal byte order.
const MAIN_BIP34_HASH: [u8; 32] = [
    0xb8, 0x08, 0x08, 0x9c, 0x75, 0x6a, 0xdd, 0x15, 0x91, 0xb1, 0xd1, 0x7b, 0xab, 0x44, 0xbb, 0xa3,
    0xfe, 0xd9, 0xe0, 0x2f, 0x94, 0x2a, 0xb4, 0x89, 0x4b, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
