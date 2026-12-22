//! The constants of `docs/modules/chain/README.md`, "Consensus parameters".

use bitcoin::network::Params;
use bitcoin::{Amount, BlockHash, BlockHeight, Network, TestnetVersion};
use bitcoinkernel::ScriptVerificationFlags;

/// Bitcoin Core's `MedianTimeSpan`.
pub const MEDIAN_TIME_SPAN: usize = 11;
/// Bitcoin Core's `MAX_FUTURE_BLOCK_TIME`, in seconds.
pub const MAX_FUTURE_BLOCK_TIME: i64 = 2 * 60 * 60;
/// Bitcoin Core's `MAX_TIMEWARP` of BIP94, in seconds.
pub const MAX_TIMEWARP: i64 = 600;
/// Bitcoin Core's `COINBASE_MATURITY`, in blocks: the same on every network.
pub const COINBASE_MATURITY: u32 = 100;
/// Bitcoin Core's `BIP34_IMPLIES_BIP30_LIMIT`: BIP30 is enforced unconditionally from this height.
pub const BIP30_REACTIVATION_HEIGHT: BlockHeight = BlockHeight::from_u32(1_983_702);
/// Bitcoin Core's `MAX_SCRIPT_SIZE`: outputs with longer scripts are provably unspendable.
pub const MAX_SCRIPT_SIZE: usize = 10_000;

pub struct Consensus {
    pub network: Network,
    /// rust-bitcoin's parameters: proof of work, the BIP34, BIP65 and BIP66 heights and BIP94.
    /// The fields below are the constants it does not have.
    pub params: Params,
    /// Main only: the hash of the block at the BIP34 height.
    pub bip34_hash: Option<BlockHash>,
    /// Activation height of the CSV soft fork: BIP68 (relative lock-times), BIP112
    /// (`OP_CHECKSEQUENCEVERIFY`), and BIP113 (MTP for `nLockTime`).
    pub csv_height: BlockHeight,
    /// Activation height of SegWit: BIP141 (witness commitment/weight), BIP143 (witness sighash),
    /// and BIP147 (`NULLDUMMY`).
    pub segwit_height: BlockHeight,
    pub halving_interval: u32,
}

impl Consensus {
    /// `None` for testnet3 and signet, which v0.1 does not support.
    pub fn new(network: Network) -> Option<Self> {
        let consensus = match network {
            Network::Bitcoin => Self {
                network,
                params: Params::MAINNET,
                bip34_hash: Some(BlockHash::from_byte_array(MAIN_BIP34_HASH)),
                csv_height: BlockHeight::from_u32(419_328),
                segwit_height: BlockHeight::from_u32(481_824),
                halving_interval: 210_000,
            },
            Network::Testnet(TestnetVersion::V4) => {
                Self::test(network, Params::TESTNET4, BlockHeight::from_u32(1), 210_000)
            }
            Network::Regtest => Self::test(network, Params::REGTEST, BlockHeight::ZERO, 150),
            Network::Testnet(_) | Network::Signet => return None,
        };
        Some(consensus)
    }

    /// The constants testnet4 and regtest share: CSV from height 1.
    fn test(
        network: Network,
        params: Params,
        segwit_height: BlockHeight,
        halving_interval: u32,
    ) -> Self {
        Self {
            network,
            params,
            bip34_hash: None,
            csv_height: BlockHeight::from_u32(1),
            segwit_height,
            halving_interval,
        }
    }

    /// Block subsidy in satoshis, as Bitcoin Core's `GetBlockSubsidy`.
    pub fn block_subsidy(&self, height: BlockHeight) -> u64 {
        let halvings = height.to_u32() / self.halving_interval;
        if halvings >= 64 {
            0
        } else {
            Amount::FIFTY_BTC.to_sat() >> halvings
        }
    }

    /// The two historical mainnet blocks allowed to overwrite unspent coinbase outputs.
    pub fn is_bip30_exception(&self, height: BlockHeight, hash: BlockHash) -> bool {
        if self.network != Network::Bitcoin {
            return false;
        }
        (height == BlockHeight::from_u32(91_842)
            && hash == BlockHash::from_byte_array(MAIN_BIP30_EXCEPTION_91842))
            || (height == BlockHeight::from_u32(91_880)
                && hash == BlockHash::from_byte_array(MAIN_BIP30_EXCEPTION_91880))
    }

    /// Script verification flags for a block, as Bitcoin Core's `GetBlockScriptFlags`
    /// (`docs/modules/chain/README.md`, "Consensus parameters").
    pub fn script_flags(&self, height: BlockHeight, hash: BlockHash) -> ScriptVerificationFlags {
        let mut flags = if self.network == Network::Bitcoin
            && hash == BlockHash::from_byte_array(MAIN_NO_SCRIPT_FLAGS_EXCEPTION)
        {
            bitcoinkernel::VERIFY_NONE
        } else if self.network == Network::Bitcoin
            && hash == BlockHash::from_byte_array(MAIN_TAPROOT_EXCEPTION)
        {
            bitcoinkernel::VERIFY_P2SH | bitcoinkernel::VERIFY_WITNESS
        } else {
            bitcoinkernel::VERIFY_P2SH
                | bitcoinkernel::VERIFY_WITNESS
                | bitcoinkernel::VERIFY_TAPROOT
        };

        if height >= self.params.bip66_height {
            flags |= bitcoinkernel::VERIFY_DERSIG;
        }
        if height >= self.params.bip65_height {
            flags |= bitcoinkernel::VERIFY_CHECKLOCKTIMEVERIFY;
        }
        if height >= self.csv_height {
            flags |= bitcoinkernel::VERIFY_CHECKSEQUENCEVERIFY;
        }
        if height >= self.segwit_height {
            flags |= bitcoinkernel::VERIFY_NULLDUMMY;
        }
        flags
    }
}

/// Converts a 64-character display-order (big-endian) hex hash into internal byte order.
const fn hash_from_display_hex(hex: &[u8; 64]) -> [u8; 32] {
    const fn nibble(byte: u8) -> u8 {
        match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => panic!("invalid hex digit"),
        }
    }
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        let hi = nibble(hex[i * 2]);
        let lo = nibble(hex[i * 2 + 1]);
        out[31 - i] = (hi << 4) | lo;
        i += 1;
    }
    out
}

const MAIN_BIP34_HASH: [u8; 32] =
    hash_from_display_hex(b"000000000000024b89b42a942fe0d9fea3bb44ab7bd1b19115dd6a759c0808b8");
const MAIN_BIP30_EXCEPTION_91842: [u8; 32] =
    hash_from_display_hex(b"00000000000a4d0a398161ffc163c503763b1f4360639393e0e4c8e300e0caec");
const MAIN_BIP30_EXCEPTION_91880: [u8; 32] =
    hash_from_display_hex(b"00000000000743f190a18c5577a3c2d2a1f610ae9601ac046a38084ccb7cd721");
/// Mainnet block 170,060: mined before BIP16 activated, it spends a P2SH-shaped output whose
/// preimage is not a valid redeemScript, so Core overrides its base flags to `VERIFY_NONE`.
const MAIN_NO_SCRIPT_FLAGS_EXCEPTION: [u8; 32] =
    hash_from_display_hex(b"00000000000002dc756eebf4f49723ed8d30cc28a5f108eb94b1ba88ac4f9c22");
/// Mainnet block 681,406: mined before Taproot activated, it spends a witness v1 output under
/// pre-Taproot rules, so Core overrides its base flags to `VERIFY_P2SH | VERIFY_WITNESS`.
const MAIN_TAPROOT_EXCEPTION: [u8; 32] =
    hash_from_display_hex(b"0000000000000000000f14c35b2d841e986ab5441de8c585d5ffe55ea1e395ad");
