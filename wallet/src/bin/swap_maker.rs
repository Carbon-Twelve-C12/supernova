//! Trustless BTC <-> SNV Atomic Swap Router & Maker Watcher Daemon (`supernova-swap-maker`)
//!
//! Coordinates zero-custody, non-custodial Bitcoin P2WSH <-> Supernova `v4` SHA-256 HTLC
//! atomic swaps with mandatory asymmetric timelocks (`T_btc >= T_snv + 6h`):
//! - `plan`: Deterministically generate matching Bitcoin P2WSH HTLC (`bc1q...`/`tb1q...`),
//!   BIP-21 funding URI, and consensus Supernova `v4` SHA-256 HTLC (`nova1...`/`tnova1...`)
//!   plus exact `supernova-wallet` funding/claim/refund CLI commands.
//! - `quote`: Produce a canonical JSON liquidity quote signed with the maker's ML-DSA key.
//! - `watch`: Poll a Supernova node via JSON-RPC, inspect every new block for `v4` HTLC
//!   `Claim` witnesses, extract the revealed 32-byte SHA-256 preimage, verify
//!   `SHA-256(preimage) == hashlock` in constant time, and output the exact
//!   Bitcoin P2WSH claim witness stack.
//!
//! All production paths are strictly panic-free (`ADR-0009`).

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use supernova_core::types::witness_program::{
    htlc_sha256_hashlock, OutputDescriptor, WitnessVersion,
};
use wallet::quantum_wallet::htlc_spend::{
    build_bitcoin_p2wsh_funding_uri, extract_htlc_preimages_from_raw_tx, DEFAULT_BTC_TIMEOUT_SECS,
    DEFAULT_SNV_TIMEOUT_SECS, MIN_TIMELOCK_SAFETY_MARGIN_SECS, SATS_PER_BTC,
};
use wallet::quantum_wallet::{KeyScheme, WalletStorage};

const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const SNV_BLOCK_SECS: u64 = 150;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SwapNetwork {
    Mainnet,
    Testnet,
    Regtest,
}

impl SwapNetwork {
    fn nova_hrp(self) -> &'static str {
        match self {
            Self::Mainnet => "nova",
            Self::Testnet => "tnova",
            Self::Regtest => "rnova",
        }
    }

    fn btc_hrp(self) -> &'static str {
        match self {
            Self::Mainnet => "bc",
            Self::Testnet => "tb",
            Self::Regtest => "bcrt",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Testnet => "testnet",
            Self::Regtest => "regtest",
        }
    }
}

#[derive(Parser)]
#[command(
    name = "supernova-swap-maker",
    version,
    about = "Trustless BTC <-> SNV Atomic Swap Router & v4 Preimage Watcher Daemon"
)]
struct Cli {
    /// Network profile (`mainnet`: bc1q/nova1, `testnet`: tb1q/tnova1, `regtest`: bcrt1q/rnova1)
    #[arg(long, value_enum, default_value = "testnet")]
    network: SwapNetwork,

    /// Supernova node JSON-RPC URL (or SUPERNOVA_RPC_URL)
    #[arg(long, env = "SUPERNOVA_RPC_URL", default_value = "http://127.0.0.1:8332")]
    rpc_url: String,

    /// Supernova node Bearer API key (or SUPERNOVA_API_KEY)
    #[arg(long, env = "SUPERNOVA_API_KEY", hide_env_values = true)]
    api_key: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Build a complete, trustless BTC P2WSH <-> Supernova v4 SHA-256 HTLC swap plan (JSON)
    Plan {
        /// BTC deposit amount in satoshis (e.g. 10000000 = 0.1 BTC)
        #[arg(long)]
        btc_sats: u64,

        /// SNV payout amount in base units (10^-8 SNV)
        #[arg(long)]
        snv_units: u64,

        /// 33-byte compressed secp256k1 Bitcoin pubkey of the liquidity maker (66 hex chars)
        #[arg(long)]
        maker_btc_pubkey: String,

        /// 33-byte compressed secp256k1 Bitcoin refund pubkey of the user (66 hex chars)
        #[arg(long)]
        user_btc_refund_pubkey: String,

        /// User's Supernova claim address (v0 ML-DSA-65, v1 ML-DSA-87, or v2 SLH-DSA Cold Vault)
        #[arg(long)]
        user_snv_address: String,

        /// Maker's Supernova refund address (v0/v1/v2)
        #[arg(long)]
        maker_snv_address: String,

        /// 32-byte SHA-256 hashlock (64 hex chars); omit to derive from --preimage or --generate-preimage
        #[arg(long)]
        hashlock: Option<String>,

        /// Optional 32-byte preimage (64 hex chars)
        #[arg(long)]
        preimage: Option<String>,

        /// Generate a fresh 32-byte CSPRNG preimage locally
        #[arg(long)]
        generate_preimage: bool,

        /// Supernova v4 HTLC refund timeout in seconds (default: 43200 = 12h = 288 blocks)
        #[arg(long, default_value_t = DEFAULT_SNV_TIMEOUT_SECS)]
        snv_timeout_secs: u64,

        /// Bitcoin P2WSH HTLC CLTV refund timeout in seconds (default: 86400 = 24h; must be >= snv_timeout + 6h)
        #[arg(long, default_value_t = DEFAULT_BTC_TIMEOUT_SECS)]
        btc_timeout_secs: u64,
    },

    /// Produce an ML-DSA-signed liquidity quote JSON using a local encrypted supernova-wallet
    Quote {
        /// Encrypted supernova-wallet directory holding the maker's ML-DSA key
        #[arg(long, default_value = "~/.supernova/pq-wallet")]
        wallet_dir: String,

        /// Wallet encryption passphrase (or SUPERNOVA_WALLET_PASSPHRASE)
        #[arg(long, env = "SUPERNOVA_WALLET_PASSPHRASE", hide_env_values = true)]
        passphrase: String,

        /// Maker's local Supernova refund address inside the wallet
        #[arg(long)]
        maker_snv_address: String,

        /// Maker's 33-byte compressed Bitcoin claim pubkey (66 hex chars)
        #[arg(long)]
        maker_btc_pubkey: String,

        /// Human-readable maker ID
        #[arg(long, default_value = "supernova-maker-1")]
        maker_id: String,

        /// Exchange rate in SNV base units per 1.0 BTC
        #[arg(long)]
        snv_units_per_btc: u64,

        /// Minimum BTC swap amount in satoshis
        #[arg(long, default_value_t = 100_000)]
        min_btc_sats: u64,

        /// Maximum BTC swap amount in satoshis
        #[arg(long, default_value_t = 100_000_000)]
        max_btc_sats: u64,

        /// Maker spread in basis points (max 500 = 5%)
        #[arg(long, default_value_t = 25)]
        fee_bps: u16,

        /// Quote validity TTL in seconds (default: 900 = 15m)
        #[arg(long, default_value_t = 900)]
        ttl_secs: u64,
    },

    /// Watch Supernova blocks for a v4 HTLC claim revealing the preimage for --hashlock
    Watch {
        /// Target 32-byte SHA-256 hashlock (64 hex chars) to watch for
        #[arg(long)]
        hashlock: String,

        /// Optional starting block height (defaults to current tip - 6)
        #[arg(long)]
        from_height: Option<u64>,

        /// Optional Bitcoin P2WSH HTLC redeem script hex (printed in claim witness output)
        #[arg(long)]
        btc_redeem_script: Option<String>,

        /// Poll interval in seconds (default: 5)
        #[arg(long, default_value_t = 5)]
        poll_secs: u64,

        /// Scan once up to the current tip and exit (useful for scripts & cron)
        #[arg(long)]
        once: bool,
    },
}

/// Complete deterministic JSON swap plan consumed by makers, takers, and web frontends.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwapPlanOutput {
    pub network: String,
    pub btc_amount_sats: u64,
    pub snv_amount_units: u64,
    pub sha256_hashlock_hex: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_preimage_hex: Option<String>,
    pub btc_p2wsh_address: String,
    pub btc_p2wsh_script_hash_hex: String,
    pub btc_redeem_script_hex: String,
    pub btc_bip21_uri: String,
    pub btc_refund_locktime_unix: u64,
    pub snv_v4_htlc_address: String,
    pub snv_v4_script_pubkey_hex: String,
    pub snv_v4_refund_delay_blocks: u32,
    pub safety_margin_secs: u64,
    pub user_snv_claim_address: String,
    pub maker_snv_refund_address: String,
    pub cli_commands: SwapCliCommands,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwapCliCommands {
    pub maker_fund_snv_htlc: String,
    pub user_claim_snv_htlc: String,
    pub maker_watch_preimage: String,
    pub maker_refund_snv_htlc: String,
}

/// Preimage discovery event emitted by `supernova-swap-maker watch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreimageFoundEvent {
    pub found: bool,
    pub block_height: u64,
    pub block_hash: String,
    pub txid: String,
    pub sha256_hashlock_hex: String,
    pub preimage_hex: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub btc_claim_witness_template: Option<Value>,
}

/// Signed maker liquidity quote emitted by `supernova-swap-maker quote`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedMakerQuote {
    pub network: String,
    pub quote_id_hex: String,
    pub maker_id: String,
    pub maker_snv_address: String,
    pub maker_snv_pubkey_hex: String,
    pub maker_btc_pubkey_hex: String,
    pub scheme: String,
    pub snv_units_per_btc: u64,
    pub min_btc_sats: u64,
    pub max_btc_sats: u64,
    pub fee_bps: u16,
    pub created_at: u64,
    pub expires_at: u64,
    pub signature_hex: String,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn parse_hex_exact<const N: usize>(label: &str, value: &str) -> Result<[u8; N]> {
    let raw = hex::decode(value.trim().trim_start_matches("0x"))
        .with_context(|| format!("Invalid hex for --{}", label))?;
    if raw.len() != N {
        return Err(anyhow!(
            "--{} must be exactly {} bytes ({} hex chars), got {} bytes",
            label,
            N,
            N * 2,
            raw.len()
        ));
    }
    let mut out = [0u8; N];
    out.copy_from_slice(&raw);
    Ok(out)
}

fn validate_compressed_btc_pubkey(label: &str, bytes: &[u8; 33]) -> Result<()> {
    if bytes[0] != 0x02 && bytes[0] != 0x03 {
        return Err(anyhow!(
            "--{} must be a 33-byte compressed secp256k1 pubkey starting with 0x02 or 0x03",
            label
        ));
    }
    Ok(())
}

fn pubkey_hash_for_network(addr: &str, expected_hrp: &str) -> Result<[u8; 32]> {
    let (hrp, desc) = OutputDescriptor::from_bech32m(addr)
        .map_err(|e| anyhow!("Invalid Supernova address '{}': {}", addr, e))?;
    if hrp != expected_hrp {
        return Err(anyhow!(
            "Address '{}' has HRP '{}', expected '{}' for selected network",
            addr,
            hrp,
            expected_hrp
        ));
    }
    match desc.version {
        WitnessVersion::V0MlDsa65
        | WitnessVersion::V1MlDsa87
        | WitnessVersion::V2SlhDsa256sVault => {
            if desc.program.len() != 32 {
                return Err(anyhow!("Address '{}' does not carry a 32-byte key hash", addr));
            }
            let mut out = [0u8; 32];
            out.copy_from_slice(&desc.program);
            Ok(out)
        }
        other => Err(anyhow!(
            "Swap party address '{}' must be a standard v0/v1/v2 key address, got {:?}",
            addr,
            other
        )),
    }
}

/// Pure deterministic builder for a trustless BTC P2WSH <-> Supernova v4 HTLC swap plan.
#[allow(clippy::too_many_arguments)]
pub fn build_swap_plan(
    network: SwapNetwork,
    btc_sats: u64,
    snv_units: u64,
    maker_btc_pubkey: &[u8; 33],
    user_btc_refund_pubkey: &[u8; 33],
    user_snv_address: &str,
    maker_snv_address: &str,
    hashlock: [u8; 32],
    secret_preimage: Option<[u8; 32]>,
    snv_timeout_secs: u64,
    btc_timeout_secs: u64,
    now_unix: u64,
) -> Result<SwapPlanOutput> {
    if btc_sats == 0 || snv_units == 0 {
        return Err(anyhow!("btc_sats and snv_units must both be > 0"));
    }
    validate_compressed_btc_pubkey("maker-btc-pubkey", maker_btc_pubkey)?;
    validate_compressed_btc_pubkey("user-btc-refund-pubkey", user_btc_refund_pubkey)?;

    let required_btc_timeout = snv_timeout_secs
        .checked_add(MIN_TIMELOCK_SAFETY_MARGIN_SECS)
        .ok_or_else(|| anyhow!("timeout overflow"))?;
    if btc_timeout_secs < required_btc_timeout {
        return Err(anyhow!(
            "Unsafe timelock ordering: btc_timeout_secs ({}) must exceed snv_timeout_secs ({}) by at least {}s (6 hours)",
            btc_timeout_secs,
            snv_timeout_secs,
            MIN_TIMELOCK_SAFETY_MARGIN_SECS
        ));
    }

    let claim_pk_hash = pubkey_hash_for_network(user_snv_address, network.nova_hrp())?;
    let refund_pk_hash = pubkey_hash_for_network(maker_snv_address, network.nova_hrp())?;

    let refund_delay_blocks = u32::try_from((snv_timeout_secs / SNV_BLOCK_SECS).max(1))
        .map_err(|_| anyhow!("snv_timeout_secs exceeds u32 block delay"))?;
    let btc_refund_locktime = now_unix
        .checked_add(btc_timeout_secs)
        .ok_or_else(|| anyhow!("btc_refund_locktime overflow"))?;

    let (btc_p2wsh_address, btc_redeem_script, btc_p2wsh_script_hash, btc_bip21_uri) =
        build_bitcoin_p2wsh_funding_uri(
            network.btc_hrp(),
            &hashlock,
            maker_btc_pubkey,
            user_btc_refund_pubkey,
            btc_refund_locktime,
            btc_sats,
        )
        .map_err(|e| anyhow!("Bitcoin P2WSH HTLC error: {}", e))?;

    let v4_desc = OutputDescriptor::p2pq_htlc_sha256(
        refund_delay_blocks,
        hashlock,
        claim_pk_hash,
        refund_pk_hash,
    )
    .map_err(|e| anyhow!("Supernova v4 HTLC error: {}", e))?;
    let snv_v4_htlc_address = v4_desc
        .to_bech32m(network.nova_hrp())
        .map_err(|e| anyhow!("Bech32m encode error: {}", e))?;

    let hashlock_hex = hex::encode(hashlock);
    let snv_whole = snv_units / SATS_PER_BTC;
    let snv_frac = snv_units % SATS_PER_BTC;
    let net_flag = network.name();
    let redeem_hex = hex::encode(&btc_redeem_script);

    let cli_commands = SwapCliCommands {
        maker_fund_snv_htlc: format!(
            "supernova-wallet --network {net_flag} send --to {snv_v4_htlc_address} --amount {snv_whole}.{snv_frac:08}"
        ),
        user_claim_snv_htlc: format!(
            "supernova-wallet --network {net_flag} htlc-claim --htlc {snv_v4_htlc_address} --preimage <64_HEX_PREIMAGE> --claim-address {user_snv_address} --refund-address {maker_snv_address} --to {user_snv_address}"
        ),
        maker_watch_preimage: format!(
            "supernova-swap-maker --network {net_flag} watch --hashlock {hashlock_hex} --btc-redeem-script {redeem_hex}"
        ),
        maker_refund_snv_htlc: format!(
            "supernova-wallet --network {net_flag} htlc-refund --htlc {snv_v4_htlc_address} --hashlock {hashlock_hex} --refund-address {maker_snv_address} --claim-address {user_snv_address} --to {maker_snv_address}"
        ),
    };

    Ok(SwapPlanOutput {
        network: net_flag.to_string(),
        btc_amount_sats: btc_sats,
        snv_amount_units: snv_units,
        sha256_hashlock_hex: hashlock_hex,
        secret_preimage_hex: secret_preimage.map(hex::encode),
        btc_p2wsh_address,
        btc_p2wsh_script_hash_hex: hex::encode(btc_p2wsh_script_hash),
        btc_redeem_script_hex: redeem_hex,
        btc_bip21_uri,
        btc_refund_locktime_unix: btc_refund_locktime,
        snv_v4_htlc_address,
        snv_v4_script_pubkey_hex: hex::encode(v4_desc.to_script_pubkey()),
        snv_v4_refund_delay_blocks: refund_delay_blocks,
        safety_margin_secs: btc_timeout_secs.saturating_sub(snv_timeout_secs),
        user_snv_claim_address: user_snv_address.to_string(),
        maker_snv_refund_address: maker_snv_address.to_string(),
        cli_commands,
    })
}

fn rpc_call(rpc_url: &str, api_key: Option<&str>, method: &str, params: Value) -> Result<Value> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("Failed to create HTTP client")?;
    let mut req = client.post(rpc_url).json(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    }));
    if let Some(key) = api_key {
        req = req.header("Authorization", format!("Bearer {}", key));
    }
    let resp = req
        .send()
        .with_context(|| format!("RPC {} failed against {}", method, rpc_url))?;
    let status = resp.status();
    let mut buf = Vec::new();
    resp.take((MAX_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .context("Failed reading RPC response")?;
    if buf.len() > MAX_RESPONSE_BYTES {
        return Err(anyhow!("RPC response exceeded 64 MiB cap"));
    }
    if !status.is_success() {
        return Err(anyhow!(
            "RPC {} returned HTTP {}: {}",
            method,
            status,
            String::from_utf8_lossy(&buf)
        ));
    }
    let parsed: Value = serde_json::from_slice(&buf).context("Invalid JSON-RPC response")?;
    if let Some(err) = parsed.get("error").filter(|v| !v.is_null()) {
        return Err(anyhow!("RPC {} error: {}", method, err));
    }
    parsed
        .get("result")
        .cloned()
        .ok_or_else(|| anyhow!("RPC {} missing result field", method))
}

/// Scan a single raw Supernova transaction for a revealed `v4` HTLC preimage matching `target_hashlock`
/// using constant-time equality (`subtle::ConstantTimeEq`).
pub fn find_matching_preimage_in_raw_tx(
    raw_tx: &[u8],
    target_hashlock: &[u8; 32],
) -> Result<Option<[u8; 32]>> {
    let preimages = extract_htlc_preimages_from_raw_tx(raw_tx)
        .map_err(|e| anyhow!("Failed decoding raw tx: {}", e))?;
    for preimage in preimages {
        let computed = htlc_sha256_hashlock(&preimage);
        if bool::from(computed.ct_eq(target_hashlock)) {
            return Ok(Some(preimage));
        }
    }
    Ok(None)
}

fn scan_block_for_hashlock(
    rpc_url: &str,
    api_key: Option<&str>,
    height: u64,
    target_hashlock: &[u8; 32],
    btc_redeem_script: Option<&str>,
) -> Result<Option<PreimageFoundEvent>> {
    let block_hash = rpc_call(rpc_url, api_key, "getblockhash", json!([height]))?
        .as_str()
        .ok_or_else(|| anyhow!("Invalid getblockhash response at height {}", height))?
        .to_string();
    let block = rpc_call(rpc_url, api_key, "getblock", json!([block_hash, 1]))?;
    let Some(txids) = block.get("tx").and_then(|v| v.as_array()) else {
        return Ok(None);
    };

    for tx_val in txids {
        let Some(txid) = tx_val.as_str() else {
            continue;
        };
        let raw_hex = match rpc_call(rpc_url, api_key, "getrawtransaction", json!([txid])) {
            Ok(v) => v.as_str().map(str::to_string),
            Err(_) => None,
        };
        let Some(raw_hex) = raw_hex else {
            continue;
        };
        let Ok(raw_bytes) = hex::decode(raw_hex.trim_start_matches("0x")) else {
            continue;
        };
        if let Ok(Some(preimage)) = find_matching_preimage_in_raw_tx(&raw_bytes, target_hashlock) {
            let pre_hex = hex::encode(preimage);
            let btc_claim_witness_template = btc_redeem_script.map(|redeem| {
                json!({
                    "witness_stack": [
                        "<maker_ecdsa_sig_sighash_all>",
                        pre_hex,
                        "01",
                        redeem
                    ],
                    "note": "Sign the Bitcoin P2WSH HTLC spend with the maker's secp256k1 key and attach this witness stack to claim the locked BTC."
                })
            });
            return Ok(Some(PreimageFoundEvent {
                found: true,
                block_height: height,
                block_hash,
                txid: txid.to_string(),
                sha256_hashlock_hex: hex::encode(target_hashlock),
                preimage_hex: hex::encode(preimage),
                btc_claim_witness_template,
            }));
        }
    }
    Ok(None)
}

fn expand_dir(raw: &str) -> PathBuf {
    PathBuf::from(shellexpand::tilde(raw).into_owned())
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Plan {
            btc_sats,
            snv_units,
            maker_btc_pubkey,
            user_btc_refund_pubkey,
            user_snv_address,
            maker_snv_address,
            hashlock,
            preimage,
            generate_preimage,
            snv_timeout_secs,
            btc_timeout_secs,
        } => {
            let maker_btc_pk = parse_hex_exact::<33>("maker-btc-pubkey", &maker_btc_pubkey)?;
            let user_btc_pk =
                parse_hex_exact::<33>("user-btc-refund-pubkey", &user_btc_refund_pubkey)?;

            let (resolved_hashlock, secret_preimage) = match (hashlock, preimage, generate_preimage)
            {
                (Some(h), None, false) => (parse_hex_exact::<32>("hashlock", &h)?, None),
                (None, Some(p), false) => {
                    let pre = parse_hex_exact::<32>("preimage", &p)?;
                    (htlc_sha256_hashlock(&pre), Some(pre))
                }
                (None, None, true) => {
                    let mut pre = [0u8; 32];
                    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut pre);
                    (htlc_sha256_hashlock(&pre), Some(pre))
                }
                _ => {
                    return Err(anyhow!(
                        "Specify exactly one of --hashlock, --preimage, or --generate-preimage"
                    ));
                }
            };

            let plan = build_swap_plan(
                cli.network,
                btc_sats,
                snv_units,
                &maker_btc_pk,
                &user_btc_pk,
                &user_snv_address,
                &maker_snv_address,
                resolved_hashlock,
                secret_preimage,
                snv_timeout_secs,
                btc_timeout_secs,
                unix_now(),
            )?;
            println!("{}", serde_json::to_string_pretty(&plan)?);
        }

        Commands::Quote {
            wallet_dir,
            passphrase,
            maker_snv_address,
            maker_btc_pubkey,
            maker_id,
            snv_units_per_btc,
            min_btc_sats,
            max_btc_sats,
            fee_bps,
            ttl_secs,
        } => {
            if snv_units_per_btc == 0 || min_btc_sats == 0 || max_btc_sats < min_btc_sats {
                return Err(anyhow!(
                    "Rate and min/max satoshi bounds must be positive and ordered"
                ));
            }
            if fee_bps > 500 {
                return Err(anyhow!("--fee-bps cannot exceed 500 (5%)"));
            }
            if ttl_secs == 0 {
                return Err(anyhow!("--ttl-secs must be > 0"));
            }
            let btc_pk = parse_hex_exact::<33>("maker-btc-pubkey", &maker_btc_pubkey)?;
            validate_compressed_btc_pubkey("maker-btc-pubkey", &btc_pk)?;
            let _ = pubkey_hash_for_network(&maker_snv_address, cli.network.nova_hrp())?;

            let mut storage = WalletStorage::open(expand_dir(&wallet_dir))?;
            storage.unlock(&passphrase)?;
            let kp = storage
                .load_keypair(&maker_snv_address)
                .with_context(|| format!("Address '{}' not found in wallet", maker_snv_address))?;

            let now = unix_now();
            let expires_at = now
                .checked_add(ttl_secs)
                .ok_or_else(|| anyhow!("expires_at overflow"))?;

            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(b"supernova-btc-snv-quote-v2");
            h.update(cli.network.name().as_bytes());
            h.update((maker_id.len() as u32).to_be_bytes());
            h.update(maker_id.as_bytes());
            h.update((kp.public_key.len() as u32).to_be_bytes());
            h.update(&kp.public_key);
            h.update((maker_snv_address.len() as u32).to_be_bytes());
            h.update(maker_snv_address.as_bytes());
            h.update(btc_pk);
            h.update(snv_units_per_btc.to_be_bytes());
            h.update(min_btc_sats.to_be_bytes());
            h.update(max_btc_sats.to_be_bytes());
            h.update(fee_bps.to_be_bytes());
            h.update(now.to_be_bytes());
            h.update(expires_at.to_be_bytes());
            let quote_id = h.finalize();
            let sig = kp
                .sign(&quote_id)
                .map_err(|e| anyhow!("Failed signing maker quote: {}", e))?;

            let scheme = match kp.scheme {
                KeyScheme::MlDsa65 => "v0_mldsa65",
                KeyScheme::MlDsa87 => "v1_mldsa87",
                KeyScheme::SlhDsa256sColdVault => "v2_slhdsa256s",
            };

            let out = SignedMakerQuote {
                network: cli.network.name().to_string(),
                quote_id_hex: hex::encode(quote_id),
                maker_id,
                maker_snv_address,
                maker_snv_pubkey_hex: hex::encode(&kp.public_key),
                maker_btc_pubkey_hex: hex::encode(btc_pk),
                scheme: scheme.to_string(),
                snv_units_per_btc,
                min_btc_sats,
                max_btc_sats,
                fee_bps,
                created_at: now,
                expires_at,
                signature_hex: hex::encode(sig),
            };
            println!("{}", serde_json::to_string_pretty(&out)?);
        }

        Commands::Watch {
            hashlock,
            from_height,
            btc_redeem_script,
            poll_secs,
            once,
        } => {
            let target_hashlock = parse_hex_exact::<32>("hashlock", &hashlock)?;
            let tip = rpc_call(&cli.rpc_url, cli.api_key.as_deref(), "getblockcount", json!([]))?
                .as_u64()
                .ok_or_else(|| anyhow!("Invalid getblockcount response"))?;
            let mut next_height = from_height.unwrap_or_else(|| tip.saturating_sub(6));

            loop {
                let current_tip =
                    rpc_call(&cli.rpc_url, cli.api_key.as_deref(), "getblockcount", json!([]))?
                        .as_u64()
                        .ok_or_else(|| anyhow!("Invalid getblockcount response"))?;

                while next_height <= current_tip {
                    if let Some(event) = scan_block_for_hashlock(
                        &cli.rpc_url,
                        cli.api_key.as_deref(),
                        next_height,
                        &target_hashlock,
                        btc_redeem_script.as_deref(),
                    )? {
                        println!("{}", serde_json::to_string_pretty(&event)?);
                        return Ok(());
                    }
                    next_height = next_height.saturating_add(1);
                }

                if once {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "found": false,
                            "scanned_through_height": current_tip,
                            "sha256_hashlock_hex": hex::encode(target_hashlock),
                        }))?
                    );
                    return Ok(());
                }
                std::thread::sleep(Duration::from_secs(poll_secs.max(1)));
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use supernova_core::consensus::capabilities::NetworkProfile;
    use wallet::quantum_wallet::htlc_spend::{build_htlc_spend, HtlcCoin, HtlcSigner, HtlcSpendMode};
    use wallet::quantum_wallet::keystore::KeyPair;

    #[test]
    fn swap_plan_builds_matching_btc_p2wsh_and_v4_htlc_and_rejects_unsafe_timelocks() {
        let user_kp =
            KeyPair::from_seed_with_hrp(&[0x11; 32], KeyScheme::MlDsa87, None, None, "tnova")
                .unwrap();
        let maker_kp =
            KeyPair::from_seed_with_hrp(&[0x22; 32], KeyScheme::MlDsa87, None, None, "tnova")
                .unwrap();
        let preimage = [0x42u8; 32];
        let hashlock = htlc_sha256_hashlock(&preimage);
        let maker_btc_pk = [0x02u8; 33];
        let user_btc_pk = [0x03u8; 33];

        let plan = build_swap_plan(
            SwapNetwork::Testnet,
            10_000_000,
            10_000_000_000,
            &maker_btc_pk,
            &user_btc_pk,
            &user_kp.address.to_string(),
            &maker_kp.address.to_string(),
            hashlock,
            Some(preimage),
            DEFAULT_SNV_TIMEOUT_SECS,
            DEFAULT_BTC_TIMEOUT_SECS,
            1_800_000_000,
        )
        .unwrap();

        assert!(plan.btc_p2wsh_address.starts_with("tb1q"));
        assert!(plan.btc_bip21_uri.starts_with("bitcoin:tb1q"));
        assert!(plan.btc_bip21_uri.contains("amount=0.10000000"));
        assert!(plan.snv_v4_htlc_address.starts_with("tnova1"));
        assert_eq!(plan.snv_v4_refund_delay_blocks, 288);
        assert_eq!(plan.safety_margin_secs, 12 * 3600);

        // Unsafe timelock (< 6h gap) MUST be rejected fail-closed
        assert!(build_swap_plan(
            SwapNetwork::Testnet,
            10_000_000,
            10_000_000_000,
            &maker_btc_pk,
            &user_btc_pk,
            &user_kp.address.to_string(),
            &maker_kp.address.to_string(),
            hashlock,
            None,
            DEFAULT_SNV_TIMEOUT_SECS,
            DEFAULT_SNV_TIMEOUT_SECS + 3600,
            1_800_000_000,
        )
        .is_err());

        // End-to-end watcher extraction: user claims v4 HTLC -> watcher finds exact preimage
        let (_, desc) = OutputDescriptor::from_bech32m(&plan.snv_v4_htlc_address).unwrap();
        let signer = HtlcSigner {
            network: NetworkProfile::Testnet,
            descriptor: &desc,
            signer_key: &user_kp,
            mode: HtlcSpendMode::Claim {
                preimage,
                refund_pubkey_hash: *maker_kp.address.pubkey_hash(),
            },
        };
        let spend = build_htlc_spend(
            vec![HtlcCoin {
                txid: [0xaa; 32],
                vout: 0,
                value: 10_000_000_000,
                confirm_height: 100,
            }],
            &signer,
            &user_kp.address.to_script_pubkey(),
            1_000,
        )
        .unwrap();
        let raw_tx = bincode::serialize(&spend.transaction).unwrap();
        assert_eq!(
            find_matching_preimage_in_raw_tx(&raw_tx, &hashlock).unwrap(),
            Some(preimage)
        );
        assert_eq!(
            find_matching_preimage_in_raw_tx(&raw_tx, &[0xff; 32]).unwrap(),
            None
        );
    }
}
