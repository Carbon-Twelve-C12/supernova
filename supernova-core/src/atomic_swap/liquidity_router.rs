//! Trustless 1-Click BTC-to-NOVA Atomic Swap Liquidity Router
//!
//! Enables existing Bitcoin holders to migrate value from Bitcoin L1 directly
//! into post-quantum Supernova addresses (including `v2` SLH-DSA-SHAKE-256s
//! Hash-Only Cold Vaults) without centralized exchanges, custodians, wrapped
//! tokens, or inflationary minting (strictly preserving the 42M NOVA hard cap).
//!
//! ## Protocol Flow (Zero-Loss Asymmetric Timelocks)
//! 1. **Quote Discovery**: Decentralized NOVA liquidity makers broadcast
//!    ML-DSA-signed [`LiquidityQuote`]s specifying rate, satoshi bounds, fees,
//!    and Bitcoin/Supernova public keys.
//! 2. **1-Click Plan Construction**: [`LiquidityRouter::build_btc_to_nova_plan`]
//!    selects the optimal verified quote within the user's slippage cap, generates
//!    a 256-bit preimage `S` and `H = SHA256(S)`, enforces the mandatory asymmetric
//!    timelock safety margin (`T_btc >= T_nova + 6h`), and produces a standard
//!    BIP-21 Bitcoin payment URI + P2WSH HTLC redeem script + matching
//!    [`SupernovaHTLC`] template.
//! 3. **Trustless Execution**:
//!    - Bitcoin holder funds the P2WSH HTLC from *any* standard Bitcoin wallet
//!      (Hardware wallet, Sparrow, BlueWallet, Bitcoin Core) via QR/BIP-21.
//!    - Liquidity maker locks NOVA into the matching SHA-256 + ML-DSA Supernova
//!      HTLC with shorter timeout `T_nova`.
//!    - User's wallet auto-claims NOVA by revealing `S` (depositing directly into
//!      a BIP39 PQ HD ML-DSA or SLH-DSA Cold Vault address).
//!    - Maker's `CrossChainMonitor` observes `S` and claims the BTC before `T_btc`.

use crate::atomic_swap::crypto::{HashFunction, HashLock};
use crate::atomic_swap::error::HTLCError;
use crate::atomic_swap::htlc::{FeeStructure, ParticipantInfo, SupernovaHTLC, TimeLock};
use crate::crypto::quantum::{MLDSAPrivateKey, MLDSAPublicKey, MLDSASignature};
use crate::types::witness_program::OutputDescriptor;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Minimum required safety gap between Bitcoin HTLC refund timeout (`T_btc`)
/// and Supernova HTLC refund timeout (`T_nova`): 6 hours (21,600 seconds).
///
/// Guarantees that after the Bitcoin holder claims NOVA and reveals preimage `S`,
/// the liquidity maker has ample Bitcoin block confirmation headroom to claim BTC
/// before the holder's Bitcoin refund path opens.
pub const MIN_TIMELOCK_SAFETY_MARGIN_SECS: u64 = 6 * 3600;

/// Default Supernova-side HTLC timeout for BTC -> NOVA swaps (12 hours).
pub const DEFAULT_NOVA_TIMEOUT_SECS: u64 = 12 * 3600;

/// Default Bitcoin-side HTLC timeout for BTC -> NOVA swaps (24 hours).
pub const DEFAULT_BTC_TIMEOUT_SECS: u64 = 24 * 3600;

/// Satoshis per BTC (`10^8`).
pub const SATS_PER_BTC: u64 = 100_000_000;

/// Errors produced by the BTC-to-NOVA liquidity router and migration planner.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RouterError {
    #[error("Quote signature verification failed")]
    InvalidQuoteSignature,

    #[error("Quote expired at {expired_at} (current time {now})")]
    QuoteExpired { expired_at: u64, now: u64 },

    #[error("Invalid quote parameters: {0}")]
    InvalidQuote(String),

    #[error("No eligible liquidity quote available for {btc_sats} sats")]
    NoLiquidityAvailable { btc_sats: u64 },

    #[error("Slippage exceeded: quoted {actual_nova} < minimum acceptable {min_nova}")]
    SlippageExceeded { actual_nova: u64, min_nova: u64 },

    #[error("Unsafe timelock ordering: BTC timeout ({btc_timeout}) must exceed NOVA timeout ({nova_timeout}) by at least {min_margin}s")]
    UnsafeTimelockOrdering {
        btc_timeout: u64,
        nova_timeout: u64,
        min_margin: u64,
    },

    #[error("Arithmetic overflow during rate/fee conversion")]
    ArithmeticOverflow,

    #[error("HTLC construction failed: {0}")]
    HtlcError(String),
}

impl From<HTLCError> for RouterError {
    fn from(err: HTLCError) -> Self {
        RouterError::HtlcError(err.to_string())
    }
}

/// A cryptographically signed quote advertised by a decentralized NOVA liquidity maker.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiquidityQuote {
    /// Deterministic unique quote ID (`SHA256` of quote body).
    pub quote_id: [u8; 32],
    /// Maker's human-readable identifier or peer ID.
    pub maker_id: String,
    /// Maker's NIST FIPS 204 ML-DSA public key (authenticates quote & Supernova HTLC).
    pub maker_nova_pubkey: MLDSAPublicKey,
    /// Maker's Supernova refund address.
    pub maker_nova_address: String,
    /// Maker's 33-byte compressed secp256k1 Bitcoin public key (claim key on Bitcoin HTLC).
    pub maker_btc_pubkey: Vec<u8>,
    /// Price expressed in NOVA base units (`10^-8` NOVA) per `1.0 BTC` (`10^8` sats).
    pub nova_units_per_btc: u64,
    /// Minimum BTC swap amount in satoshis.
    pub min_btc_sats: u64,
    /// Maximum BTC swap amount in satoshis.
    pub max_btc_sats: u64,
    /// Maker spread / service fee in basis points (`100` = `1.00%`, max `500` = `5%`).
    pub fee_bps: u16,
    /// Quote creation Unix timestamp (seconds).
    pub created_at: u64,
    /// Quote expiration Unix timestamp (seconds).
    pub expires_at: u64,
    /// Maker's NIST FIPS 204 ML-DSA signature over canonical quote fields.
    pub signature: MLDSASignature,
}

impl LiquidityQuote {
    /// Compute canonical signing digest covering every economic and key field.
    pub fn canonical_digest(
        maker_id: &str,
        maker_nova_pubkey: &MLDSAPublicKey,
        maker_nova_address: &str,
        maker_btc_pubkey: &[u8],
        nova_units_per_btc: u64,
        min_btc_sats: u64,
        max_btc_sats: u64,
        fee_bps: u16,
        created_at: u64,
        expires_at: u64,
    ) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(b"supernova-btc-nova-quote-v1");
        h.update((maker_id.len() as u32).to_be_bytes());
        h.update(maker_id.as_bytes());
        h.update((maker_nova_pubkey.bytes.len() as u32).to_be_bytes());
        h.update(&maker_nova_pubkey.bytes);
        h.update((maker_nova_address.len() as u32).to_be_bytes());
        h.update(maker_nova_address.as_bytes());
        h.update((maker_btc_pubkey.len() as u32).to_be_bytes());
        h.update(maker_btc_pubkey);
        h.update(nova_units_per_btc.to_be_bytes());
        h.update(min_btc_sats.to_be_bytes());
        h.update(max_btc_sats.to_be_bytes());
        h.update(fee_bps.to_be_bytes());
        h.update(created_at.to_be_bytes());
        h.update(expires_at.to_be_bytes());
        let res = h.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&res);
        out
    }

    /// Construct and sign a new liquidity quote using the maker's NIST FIPS 204 ML-DSA key.
    #[allow(clippy::too_many_arguments)]
    pub fn create_signed(
        maker_id: String,
        maker_key: &MLDSAPrivateKey,
        maker_nova_address: String,
        maker_btc_pubkey: Vec<u8>,
        nova_units_per_btc: u64,
        min_btc_sats: u64,
        max_btc_sats: u64,
        fee_bps: u16,
        ttl_secs: u64,
    ) -> Result<Self, RouterError> {
        if maker_btc_pubkey.len() != 33 {
            return Err(RouterError::InvalidQuote(format!(
                "Bitcoin compressed pubkey must be 33 bytes, got {}",
                maker_btc_pubkey.len()
            )));
        }
        if nova_units_per_btc == 0 || min_btc_sats == 0 || max_btc_sats < min_btc_sats {
            return Err(RouterError::InvalidQuote(
                "Quote rate and min/max satoshi bounds must be positive and ordered".to_string(),
            ));
        }
        if fee_bps > 500 {
            return Err(RouterError::InvalidQuote(
                "Maker fee_bps cannot exceed 500 bps (5%)".to_string(),
            ));
        }
        if ttl_secs == 0 {
            return Err(RouterError::InvalidQuote(
                "Quote TTL must be greater than zero".to_string(),
            ));
        }

        let now = current_unix_secs();
        let expires_at = now
            .checked_add(ttl_secs)
            .ok_or(RouterError::ArithmeticOverflow)?;
        let maker_nova_pubkey = maker_key.public_key();
        let quote_id = Self::canonical_digest(
            &maker_id,
            &maker_nova_pubkey,
            &maker_nova_address,
            &maker_btc_pubkey,
            nova_units_per_btc,
            min_btc_sats,
            max_btc_sats,
            fee_bps,
            now,
            expires_at,
        );
        let signature = maker_key
            .sign(&quote_id)
            .map_err(|_| RouterError::InvalidQuoteSignature)?;

        Ok(Self {
            quote_id,
            maker_id,
            maker_nova_pubkey,
            maker_nova_address,
            maker_btc_pubkey,
            nova_units_per_btc,
            min_btc_sats,
            max_btc_sats,
            fee_bps,
            created_at: now,
            expires_at,
            signature,
        })
    }

    /// Verify ML-DSA signature, structural integrity, and expiration at `now`.
    pub fn verify_at(&self, now: u64) -> Result<(), RouterError> {
        if self.expires_at <= now {
            return Err(RouterError::QuoteExpired {
                expired_at: self.expires_at,
                now,
            });
        }
        if self.maker_btc_pubkey.len() != 33 {
            return Err(RouterError::InvalidQuote(
                "Compressed Bitcoin pubkey must be 33 bytes".to_string(),
            ));
        }
        if self.fee_bps > 500 || self.nova_units_per_btc == 0 || self.max_btc_sats < self.min_btc_sats {
            return Err(RouterError::InvalidQuote(
                "Quote bounds or fee_bps out of range".to_string(),
            ));
        }
        let expected_id = Self::canonical_digest(
            &self.maker_id,
            &self.maker_nova_pubkey,
            &self.maker_nova_address,
            &self.maker_btc_pubkey,
            self.nova_units_per_btc,
            self.min_btc_sats,
            self.max_btc_sats,
            self.fee_bps,
            self.created_at,
            self.expires_at,
        );
        if expected_id != self.quote_id {
            return Err(RouterError::InvalidQuoteSignature);
        }
        let valid = self
            .maker_nova_pubkey
            .verify(&self.quote_id, &self.signature)
            .map_err(|_| RouterError::InvalidQuoteSignature)?;
        if !valid {
            return Err(RouterError::InvalidQuoteSignature);
        }
        Ok(())
    }

    /// Compute net NOVA base units received for `btc_sats` after deducting `fee_bps`,
    /// using overflow-safe `u128` arithmetic.
    pub fn net_nova_for_sats(&self, btc_sats: u64) -> Result<u64, RouterError> {
        if btc_sats < self.min_btc_sats || btc_sats > self.max_btc_sats {
            return Err(RouterError::NoLiquidityAvailable { btc_sats });
        }
        let gross = (btc_sats as u128)
            .checked_mul(self.nova_units_per_btc as u128)
            .ok_or(RouterError::ArithmeticOverflow)?
            / (SATS_PER_BTC as u128);
        let fee_multiplier = 10_000u128.saturating_sub(self.fee_bps as u128);
        let net = gross
            .checked_mul(fee_multiplier)
            .ok_or(RouterError::ArithmeticOverflow)?
            / 10_000u128;
        u64::try_from(net).map_err(|_| RouterError::ArithmeticOverflow)
    }
}

/// Complete, ready-to-execute 1-click BTC -> NOVA atomic migration plan.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BtcToNovaMigrationPlan {
    /// Selected maker quote ID.
    pub quote_id: [u8; 32],
    /// Maker identifier.
    pub maker_id: String,
    /// Amount of BTC to lock in Bitcoin P2WSH HTLC (satoshis).
    pub btc_amount_sats: u64,
    /// Guaranteed net NOVA base units the user will claim upon preimage reveal.
    pub nova_amount_units: u64,
    /// SHA-256 hashlock shared by Bitcoin `OP_SHA256` and Supernova HTLC.
    pub hash_lock: HashLock,
    /// Canonical Bitcoin P2WSH HTLC redeem script (`OP_IF OP_SHA256 ... OP_ENDIF`).
    pub btc_htlc_redeem_script: Vec<u8>,
    /// SHA-256 witness program (`P2WSH` 32-byte script hash) of `btc_htlc_redeem_script`.
    pub btc_p2wsh_script_hash: [u8; 32],
    /// Ready-to-scan BIP-21 Bitcoin funding URI (`bitcoin:bc1q...?amount=...`).
    pub bitcoin_payment_uri: String,
    /// Bitcoin-side refund locktime (Unix timestamp; strictly `>= nova_timeout + 6h`).
    pub btc_refund_timeout: u64,
    /// Supernova-side refund locktime (Unix timestamp).
    pub nova_refund_timeout: u64,
    /// Destination post-quantum output descriptor (`v0` ML-DSA-65, `v1` ML-DSA-87, or `v2` SLH-DSA Cold Vault).
    pub destination_descriptor: OutputDescriptor,
    /// Consensus-enforced Supernova `v4` SHA-256 HTLC output descriptor locking the maker's SNV.
    pub supernova_v4_htlc_descriptor: OutputDescriptor,
    /// Bech32m-encoded Supernova `v4` SHA-256 HTLC address (`nova1...` / `tnova1...`).
    pub supernova_v4_htlc_address: String,
    /// Supernova `v4` HTLC refund delay in blocks (derived from `nova_timeout_secs / 150`, >= 1).
    pub supernova_v4_refund_delay_blocks: u32,
    /// Pre-built Supernova-side HTLC contract ready for verification once maker funds it.
    pub supernova_htlc: SupernovaHTLC,
}

/// Format a standard BIP-21 Bitcoin payment URI (`bitcoin:<addr>?amount=<btc>&label=...`)
/// for a P2WSH HTLC deposit, returning `(btc_address, redeem_script, p2wsh_hash, bip21_uri)`.
pub fn build_bitcoin_p2wsh_funding_uri(
    btc_hrp: &str,
    hash_lock: &[u8; 32],
    maker_btc_pubkey: &[u8],
    user_btc_refund_pubkey: &[u8],
    btc_refund_timeout: u64,
    btc_amount_sats: u64,
) -> Result<(String, Vec<u8>, [u8; 32], String), RouterError> {
    let (redeem_script, script_hash) = build_bitcoin_p2wsh_htlc_script(
        hash_lock,
        maker_btc_pubkey,
        user_btc_refund_pubkey,
        btc_refund_timeout,
    )?;
    let btc_address = encode_bitcoin_p2wsh_address(btc_hrp, &script_hash)?;
    let btc_whole = btc_amount_sats / SATS_PER_BTC;
    let btc_frac = btc_amount_sats % SATS_PER_BTC;
    let uri = format!(
        "bitcoin:{}?amount={}.{:08}&label=Supernova%20PQ%20Migration",
        btc_address, btc_whole, btc_frac
    );
    Ok((btc_address, redeem_script, script_hash, uri))
}

/// Build the exact standard Bitcoin P2WSH HTLC redeem script (compatible with every
/// Bitcoin Core, Sparrow, Ledger, Trezor, and Electrum wallet):
/// ```text
/// OP_IF
///     OP_SHA256 <32-byte hash_lock> OP_EQUALVERIFY
///     <33-byte maker_btc_pubkey> OP_CHECKSIG
/// OP_ELSE
///     <btc_refund_timeout (minimal CScriptNum)> OP_CHECKLOCKTIMEVERIFY OP_DROP
///     <33-byte user_btc_refund_pubkey> OP_CHECKSIG
/// OP_ENDIF
/// ```
pub fn build_bitcoin_p2wsh_htlc_script(
    hash_lock: &[u8; 32],
    maker_btc_pubkey: &[u8],
    user_btc_refund_pubkey: &[u8],
    btc_refund_timeout: u64,
) -> Result<(Vec<u8>, [u8; 32]), RouterError> {
    if maker_btc_pubkey.len() != 33 || user_btc_refund_pubkey.len() != 33 {
        return Err(RouterError::InvalidQuote(
            "Bitcoin HTLC requires 33-byte compressed pubkeys".to_string(),
        ));
    }

    // Minimal little-endian signed Bitcoin CScriptNum encoding for locktime.
    let mut locktime_bytes = Vec::with_capacity(8);
    let mut v = btc_refund_timeout;
    while v > 0 {
        locktime_bytes.push((v & 0xff) as u8);
        v >>= 8;
    }
    if locktime_bytes.last().is_some_and(|&b| (b & 0x80) != 0) {
        locktime_bytes.push(0x00);
    }

    let mut script = Vec::with_capacity(124);
    script.push(0x63); // OP_IF
    script.push(0x82); // OP_SIZE
    script.push(0x01); // PUSH 1 byte
    script.push(0x20); // 32 bytes (matches Supernova [u8; 32] preimage)
    script.push(0x88); // OP_EQUALVERIFY
    script.push(0xa8); // OP_SHA256
    script.push(0x20); // PUSH 32 bytes
    script.extend_from_slice(hash_lock);
    script.push(0x88); // OP_EQUALVERIFY
    script.push(0x21); // PUSH 33 bytes
    script.extend_from_slice(maker_btc_pubkey);
    script.push(0xac); // OP_CHECKSIG
    script.push(0x67); // OP_ELSE
    script.push(locktime_bytes.len() as u8);
    script.extend_from_slice(&locktime_bytes);
    script.push(0xb1); // OP_CHECKLOCKTIMEVERIFY
    script.push(0x75); // OP_DROP
    script.push(0x21); // PUSH 33 bytes
    script.extend_from_slice(user_btc_refund_pubkey);
    script.push(0xac); // OP_CHECKSIG
    script.push(0x68); // OP_ENDIF

    let digest = Sha256::digest(&script);
    let mut witness_script_hash = [0u8; 32];
    witness_script_hash.copy_from_slice(&digest);
    Ok((script, witness_script_hash))
}

/// Encode a Bitcoin P2WSH (BIP-173 SegWit v0, 32-byte witness program) Bech32 address
/// (`bc1q...` for mainnet, `tb1q...` for testnet/signet).
pub fn encode_bitcoin_p2wsh_address(
    hrp: &str,
    witness_script_hash: &[u8; 32],
) -> Result<String, RouterError> {
    use bech32::{ToBase32, Variant};
    let mut data = Vec::with_capacity(53);
    data.push(bech32::u5::try_from_u8(0).map_err(|e| RouterError::InvalidQuote(e.to_string()))?);
    data.extend_from_slice(&witness_script_hash.to_base32());
    bech32::encode(hrp, data, Variant::Bech32)
        .map_err(|e| RouterError::InvalidQuote(format!("Bitcoin Bech32 encode error: {}", e)))
}

/// Decentralized quote book and 1-click BTC -> NOVA atomic migration planner.
#[derive(Default, Debug)]
pub struct LiquidityRouter {
    quotes: HashMap<[u8; 32], LiquidityQuote>,
}

impl LiquidityRouter {
    pub fn new() -> Self {
        Self {
            quotes: HashMap::new(),
        }
    }

    /// Verify and register a maker's ML-DSA-signed liquidity quote.
    pub fn register_quote(&mut self, quote: LiquidityQuote) -> Result<(), RouterError> {
        let now = current_unix_secs();
        quote.verify_at(now)?;
        self.quotes.insert(quote.quote_id, quote);
        Ok(())
    }

    /// Prune expired quotes from memory.
    pub fn prune_expired(&mut self, now: u64) {
        self.quotes.retain(|_, q| q.expires_at > now);
    }

    /// Select the single best verified quote maximizing net NOVA received for `btc_sats`.
    pub fn best_quote_for_btc(&self, btc_sats: u64, now: u64) -> Result<(&LiquidityQuote, u64), RouterError> {
        let mut best: Option<(&LiquidityQuote, u64)> = None;
        for quote in self.quotes.values() {
            if quote.verify_at(now).is_err() {
                continue;
            }
            if let Ok(net_nova) = quote.net_nova_for_sats(btc_sats) {
                match best {
                    None => best = Some((quote, net_nova)),
                    Some((_, prev_best)) if net_nova > prev_best => {
                        best = Some((quote, net_nova));
                    }
                    _ => {}
                }
            }
        }
        best.ok_or(RouterError::NoLiquidityAvailable { btc_sats })
    }

    /// Build a complete, cryptographically verified 1-click BTC -> NOVA migration plan.
    ///
    /// Enforces:
    /// 1. Valid ML-DSA maker quote within `min_acceptable_nova` slippage limit.
    /// 2. Strict asymmetric timelock safety (`btc_timeout >= nova_timeout + 6h`).
    /// 3. Shared `SHA-256` hashlock binding Bitcoin `OP_SHA256` and Supernova HTLC.
    /// Build a complete, cryptographically verified 1-click BTC -> NOVA migration plan
    /// targeting Supernova Mainnet (`nova1...`).
    #[allow(clippy::too_many_arguments)]
    pub fn build_btc_to_nova_plan(
        &self,
        btc_amount_sats: u64,
        min_acceptable_nova: u64,
        user_btc_refund_pubkey: &[u8],
        user_nova_pubkey: MLDSAPublicKey,
        destination_descriptor: OutputDescriptor,
        btc_hrp: &str,
        nova_timeout_secs: u64,
        btc_timeout_secs: u64,
    ) -> Result<BtcToNovaMigrationPlan, RouterError> {
        self.build_btc_to_nova_plan_for_network(
            btc_amount_sats,
            min_acceptable_nova,
            user_btc_refund_pubkey,
            user_nova_pubkey,
            destination_descriptor,
            btc_hrp,
            "nova",
            nova_timeout_secs,
            btc_timeout_secs,
        )
    }

    /// Build a complete, cryptographically verified 1-click BTC -> SNV migration plan
    /// for an explicit Supernova HRP (`"nova"`, `"tnova"`, or `"rnova"`).
    ///
    /// Enforces:
    /// 1. Valid ML-DSA maker quote within `min_acceptable_nova` slippage limit.
    /// 2. Strict asymmetric timelock safety (`btc_timeout >= nova_timeout + 6h`).
    /// 3. Shared `SHA-256` hashlock binding Bitcoin `OP_SHA256` P2WSH and consensus `v4` HTLC.
    /// 4. Post-quantum destination descriptor (`v0` ML-DSA-65, `v1` ML-DSA-87, or
    ///    `v2` SLH-DSA-SHAKE-256s Cold Vault).
    #[allow(clippy::too_many_arguments)]
    pub fn build_btc_to_nova_plan_for_network(
        &self,
        btc_amount_sats: u64,
        min_acceptable_nova: u64,
        user_btc_refund_pubkey: &[u8],
        user_nova_pubkey: MLDSAPublicKey,
        destination_descriptor: OutputDescriptor,
        btc_hrp: &str,
        nova_hrp: &str,
        nova_timeout_secs: u64,
        btc_timeout_secs: u64,
    ) -> Result<BtcToNovaMigrationPlan, RouterError> {
        let now = current_unix_secs();

        // Enforce mandatory asymmetric timelock margin so neither party can lose funds.
        let required_btc_timeout = nova_timeout_secs
            .checked_add(MIN_TIMELOCK_SAFETY_MARGIN_SECS)
            .ok_or(RouterError::ArithmeticOverflow)?;
        if btc_timeout_secs < required_btc_timeout {
            return Err(RouterError::UnsafeTimelockOrdering {
                btc_timeout: btc_timeout_secs,
                nova_timeout: nova_timeout_secs,
                min_margin: MIN_TIMELOCK_SAFETY_MARGIN_SECS,
            });
        }

        let (quote, net_nova) = self.best_quote_for_btc(btc_amount_sats, now)?;
        if net_nova < min_acceptable_nova {
            return Err(RouterError::SlippageExceeded {
                actual_nova: net_nova,
                min_nova: min_acceptable_nova,
            });
        }

        // Alice (BTC holder) creates the secret S and SHA-256 hash H = SHA256(S).
        let hash_lock = HashLock::new(HashFunction::SHA256)?;
        let nova_refund_timeout = now
            .checked_add(nova_timeout_secs)
            .ok_or(RouterError::ArithmeticOverflow)?;
        let btc_refund_timeout = now
            .checked_add(btc_timeout_secs)
            .ok_or(RouterError::ArithmeticOverflow)?;

        let (_btc_htlc_address, btc_htlc_redeem_script, btc_p2wsh_script_hash, bitcoin_payment_uri) =
            build_bitcoin_p2wsh_funding_uri(
                btc_hrp,
                &hash_lock.hash_value,
                &quote.maker_btc_pubkey,
                user_btc_refund_pubkey,
                btc_refund_timeout,
                btc_amount_sats,
            )?;

        let dest_addr = destination_descriptor
            .to_bech32m(nova_hrp)
            .map_err(|e| RouterError::InvalidQuote(e.to_string()))?;

        let refund_delay_blocks = u32::try_from((nova_timeout_secs / 150).max(1))
            .map_err(|_| RouterError::ArithmeticOverflow)?;
        let supernova_v4_htlc_descriptor = OutputDescriptor::p2pq_htlc_sha256_from_pubkeys(
            refund_delay_blocks,
            hash_lock.hash_value,
            &user_nova_pubkey.bytes,
            &quote.maker_nova_pubkey.bytes,
        )
        .map_err(|e| RouterError::HtlcError(e.to_string()))?;
        let supernova_v4_htlc_address = supernova_v4_htlc_descriptor
            .to_bech32m(nova_hrp)
            .map_err(|e| RouterError::HtlcError(e.to_string()))?;

        // Build matching Supernova-side HTLC (Maker = initiator locking NOVA; User = participant claiming NOVA).
        let initiator = ParticipantInfo {
            pubkey: quote.maker_nova_pubkey.clone(),
            address: quote.maker_nova_address.clone(),
            refund_address: Some(quote.maker_nova_address.clone()),
        };
        let participant = ParticipantInfo {
            pubkey: user_nova_pubkey,
            address: dest_addr,
            refund_address: None,
        };
        let time_lock = TimeLock {
            absolute_timeout: nova_refund_timeout,
            relative_timeout: refund_delay_blocks,
            grace_period: 12,
        };
        // Strip plaintext preimage from the public Supernova HTLC shared with the maker
        // so only Alice's local `plan.hash_lock` retains the secret until she claims.
        let public_hash_lock =
            HashLock::from_hash(hash_lock.hash_type.clone(), hash_lock.hash_value);
        let supernova_htlc = SupernovaHTLC::new(
            initiator,
            participant,
            public_hash_lock,
            time_lock,
            net_nova,
            FeeStructure::default(),
        )?;

        Ok(BtcToNovaMigrationPlan {
            quote_id: quote.quote_id,
            maker_id: quote.maker_id.clone(),
            btc_amount_sats,
            nova_amount_units: net_nova,
            hash_lock,
            btc_htlc_redeem_script,
            btc_p2wsh_script_hash,
            bitcoin_payment_uri,
            btc_refund_timeout,
            nova_refund_timeout,
            destination_descriptor,
            supernova_v4_htlc_descriptor,
            supernova_v4_htlc_address,
            supernova_v4_refund_delay_blocks: refund_delay_blocks,
            supernova_htlc,
        })
    }
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::quantum::{MLDSASecurityLevel, SlhDsaVaultKeyPair};

    #[test]
    fn test_btc_to_nova_1click_migration_router_and_cold_vault_target() {
        let maker1_key = MLDSAPrivateKey::from_seed(&[0x10u8; 32], MLDSASecurityLevel::Level3);
        let maker2_key = MLDSAPrivateKey::from_seed(&[0x20u8; 32], MLDSASecurityLevel::Level3);
        let user_claim_key = MLDSAPrivateKey::from_seed(&[0x30u8; 32], MLDSASecurityLevel::Level3);
        let user_cold_vault = SlhDsaVaultKeyPair::from_seed(&[0x40u8; 32]);

        let maker1_btc_pk = vec![0x02u8; 33];
        let maker2_btc_pk = vec![0x03u8; 33];
        let user_btc_refund_pk = vec![0x02u8; 33];

        // Maker 1: 1,000 NOVA / BTC with 0.50% fee
        let q1 = LiquidityQuote::create_signed(
            "maker-alpha".into(),
            &maker1_key,
            "nova1maker1".into(),
            maker1_btc_pk,
            1_000 * 100_000_000,
            100_000,
            500_000_000,
            50,
            3600,
        )
        .unwrap();

        // Maker 2: Better rate (1,050 NOVA / BTC with 0.20% fee)
        let q2 = LiquidityQuote::create_signed(
            "maker-beta".into(),
            &maker2_key,
            "nova1maker2".into(),
            maker2_btc_pk,
            1_050 * 100_000_000,
            100_000,
            500_000_000,
            20,
            3600,
        )
        .unwrap();

        let mut router = LiquidityRouter::new();
        router.register_quote(q1).unwrap();
        router.register_quote(q2).unwrap();

        // User wants to migrate 0.1 BTC directly into a v2 SLH-DSA-256s Hash-Only Cold Vault
        let cold_vault_desc =
            OutputDescriptor::p2pq_slhdsa_cold_vault(&user_cold_vault.public_key).unwrap();
        let plan = router
            .build_btc_to_nova_plan(
                10_000_000, // 0.1 BTC
                100 * 100_000_000,
                &user_btc_refund_pk,
                user_claim_key.public_key(),
                cold_vault_desc.clone(),
                "bc",
                DEFAULT_NOVA_TIMEOUT_SECS,
                DEFAULT_BTC_TIMEOUT_SECS,
            )
            .unwrap();

        // Must automatically pick maker-beta (best net NOVA rate)
        assert_eq!(plan.maker_id, "maker-beta");
        assert!(plan.nova_amount_units > 104 * 100_000_000);
        assert!(plan.bitcoin_payment_uri.starts_with("bitcoin:bc1q"));
        assert!(plan.bitcoin_payment_uri.contains("amount=0.10000000"));
        assert_eq!(plan.destination_descriptor, cold_vault_desc);
        assert_eq!(
            plan.supernova_v4_htlc_descriptor.version,
            crate::types::witness_program::WitnessVersion::V4Htlc
        );
        assert_eq!(
            plan.supernova_v4_htlc_descriptor.to_script_pubkey(),
            plan.supernova_htlc.create_funding_output().script_pubkey()
        );
        assert!(plan.supernova_v4_htlc_address.starts_with("nova1"));
        assert!(plan.btc_refund_timeout >= plan.nova_refund_timeout + MIN_TIMELOCK_SAFETY_MARGIN_SECS);

        // Verify SHA-256 preimage satisfies the Supernova HTLC claim path
        let preimage = plan.hash_lock.preimage.expect("initiator holds secret");
        assert!(plan.hash_lock.verify_preimage(&preimage).unwrap());

        // Unsafe timelock ordering (BTC timeout <= NOVA timeout + 6h) MUST fail closed
        let unsafe_plan = router.build_btc_to_nova_plan(
            10_000_000,
            100 * 100_000_000,
            &user_btc_refund_pk,
            user_claim_key.public_key(),
            cold_vault_desc,
            "bc",
            DEFAULT_NOVA_TIMEOUT_SECS,
            DEFAULT_NOVA_TIMEOUT_SECS + 3600, // only 1h gap — unsafe!
        );
        assert!(matches!(
            unsafe_plan,
            Err(RouterError::UnsafeTimelockOrdering { .. })
        ));
    }

    #[test]
    fn test_tampered_maker_quote_is_rejected() {
        let maker_key = MLDSAPrivateKey::from_seed(&[0x99u8; 32], MLDSASecurityLevel::Level3);
        let mut quote = LiquidityQuote::create_signed(
            "maker-honest".into(),
            &maker_key,
            "nova1honest".into(),
            vec![0x02u8; 33],
            1_000 * 100_000_000,
            100_000,
            100_000_000,
            25,
            3600,
        )
        .unwrap();

        // Tamper with rate after signing
        quote.nova_units_per_btc = 9_999 * 100_000_000;
        let mut router = LiquidityRouter::new();
        assert!(matches!(
            router.register_quote(quote),
            Err(RouterError::InvalidQuoteSignature)
        ));
    }
}
