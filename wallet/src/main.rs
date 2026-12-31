// Supernova Post-Quantum HD Wallet CLI (`supernova-wallet`)
//
// Uses finalized NIST FIPS 204 ML-DSA (65/87) and NIST FIPS 205 SLH-DSA-SHAKE-256s
// with deterministic 24-word BIP39 HD derivation, Argon2id (64 MiB) + AES-256-GCM
// encrypted sled persistence (`wallet::quantum_wallet`), live JSON-RPC UTXO queries,
// multi-input PQ sending, and full `v3` Timelocked Recovery Vault spend & 0-delay
// SLH-DSA-256s emergency recovery sweep support.

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use supernova_core::types::transaction::Transaction;
use supernova_core::types::witness_program::{
    htlc_sha256_hashlock, OutputDescriptor, WitnessVersion,
};
use supernova_core::consensus::capabilities::NetworkProfile;
use wallet::quantum_wallet::htlc_spend::{
    build_htlc_spend, extract_htlc_preimages_from_raw_tx, HtlcCoin, HtlcSigner, HtlcSpendMode,
};
use wallet::quantum_wallet::storage::{HtlcRecord, RecoveryVaultRecord, UnsettledPayment};
use wallet::quantum_wallet::utxo_index::COINBASE_MATURITY;
use wallet::quantum_wallet::vault_spend::{
    build_vault_spends, verify_previous_output, VaultCoin, VaultSigner, VerifiedOutput,
};
use wallet::quantum_wallet::{
    Address, BuilderConfig, KeyScheme, Keystore, TransactionBuilder, Utxo, WalletStorage,
};

const ATTO_PER_SNV: u64 = 100_000_000;

/// Highest fee rate honest nodes relay, in base units per vbyte.
const MAX_FEE_RATE: u64 = 100_000;

/// A block holds up to 16 MiB, which hex doubles. Nothing a node answers is larger.
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// Longest time to spend on reading one answer.
const MAX_READ_TIME: Duration = Duration::from_secs(120);

/// How often to wait for a node that answers "too many requests", and for how long at most.
/// Nodes count requests per minute.
const MAX_BUSY_WAITS: u32 = 5;
const MAX_BUSY_WAIT_SECS: u64 = 60;

/// Unused HD indexes that `restore --scan` looks past. Every payment uses an index for its
/// change, and a node only lists coins that are still unspent.
const SCAN_LOOK_AHEAD: u32 = 1_000;

const ALL_SCHEMES: [KeyScheme; 3] =
    [KeyScheme::MlDsa87, KeyScheme::MlDsa65, KeyScheme::SlhDsa256sColdVault];

#[derive(Debug, Clone, Copy, ValueEnum)]
enum NetworkArg {
    Mainnet,
    Testnet,
    Regtest,
}

impl NetworkArg {
    fn hrp(self) -> &'static str {
        match self {
            Self::Mainnet => "nova",
            Self::Testnet => "tnova",
            Self::Regtest => "rnova",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Testnet => "testnet",
            Self::Regtest => "regtest",
        }
    }

    /// The network that signatures commit to.
    fn profile(self) -> NetworkProfile {
        match self {
            Self::Mainnet => NetworkProfile::Mainnet,
            Self::Testnet => NetworkProfile::Testnet,
            Self::Regtest => NetworkProfile::Regtest,
        }
    }

    fn from_name(s: &str) -> Self {
        match s {
            "testnet" | "supernova-testnet" => Self::Testnet,
            "regtest" | "supernova-regtest" => Self::Regtest,
            _ => Self::Mainnet,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SchemeArg {
    /// v1 NIST FIPS 204 ML-DSA-87 (CNSA 2.0 Level 5 default)
    Mldsa87,
    /// v0 NIST FIPS 204 ML-DSA-65 (compact Level 3)
    Mldsa65,
    /// v2 NIST FIPS 205 SLH-DSA-SHAKE-256s (zero-lattice Cold Vault)
    Slhdsa256s,
}

impl From<SchemeArg> for KeyScheme {
    fn from(arg: SchemeArg) -> Self {
        match arg {
            SchemeArg::Mldsa87 => KeyScheme::MlDsa87,
            SchemeArg::Mldsa65 => KeyScheme::MlDsa65,
            SchemeArg::Slhdsa256s => KeyScheme::SlhDsa256sColdVault,
        }
    }
}

#[derive(Parser)]
#[command(
    name = "supernova-wallet",
    version,
    about = "Supernova Post-Quantum BIP39 HD Wallet (NIST FIPS 204 ML-DSA / FIPS 205 SLH-DSA)"
)]
struct Cli {
    /// Encrypted sled wallet directory
    #[arg(long, default_value = "~/.supernova/pq-wallet")]
    wallet_dir: String,

    /// Network prefix (`mainnet` = nova1..., `testnet` = tnova1..., `regtest` = rnova1...)
    #[arg(long, value_enum, default_value = "mainnet")]
    network: NetworkArg,

    /// Encryption passphrase (or set SUPERNOVA_WALLET_PASSPHRASE env var)
    #[arg(long, env = "SUPERNOVA_WALLET_PASSPHRASE", hide_env_values = true)]
    passphrase: Option<String>,

    /// Supernova node JSON-RPC endpoint URL (or set SUPERNOVA_RPC_URL)
    #[arg(long, env = "SUPERNOVA_RPC_URL", default_value = "http://127.0.0.1:8332")]
    rpc_url: String,

    /// Supernova node Bearer API key (or set SUPERNOVA_API_KEY)
    #[arg(long, env = "SUPERNOVA_API_KEY", hide_env_values = true)]
    api_key: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize a new encrypted PQ HD wallet with a 24-word BIP39 mnemonic
    Init {
        /// Optional label for the initial v1 ML-DSA-87 receive address
        #[arg(long, default_value = "default")]
        label: String,
    },

    /// Restore an encrypted PQ HD wallet deterministically from a BIP39 recovery phrase
    Restore {
        /// 12- or 24-word English BIP39 mnemonic phrase. Leave it out to enter it on standard
        /// input: other users of this machine can read command-line arguments
        #[arg(long)]
        mnemonic: Option<String>,

        /// Optional BIP39 passphrase (encrypted and persisted cleanly inside the wallet)
        #[arg(
            long,
            env = "SUPERNOVA_BIP39_PASSPHRASE",
            hide_env_values = true,
            default_value = ""
        )]
        bip39_passphrase: String,

        /// Number of sequential HD indexes to derive immediately upon restore
        #[arg(long, default_value_t = 20)]
        count: u32,

        /// Derive only this signature scheme (default: every scheme at every index)
        #[arg(long, value_enum)]
        scheme: Option<SchemeArg>,

        /// Ask the node which addresses hold coins, and keep going until `--count`
        /// indexes in a row hold none
        #[arg(long)]
        scan: bool,
    },

    /// Restore a v3 Recovery Vault from the three numbers `create-vault` printed
    RestoreVault {
        /// HD index of the hot key
        #[arg(long)]
        hot_index: u32,

        /// HD index of the recovery key
        #[arg(long)]
        recovery_index: u32,

        /// Hot-key spend delay in blocks
        #[arg(long)]
        delay_blocks: u32,

        /// Optional vault label
        #[arg(long, default_value = "restored-vault")]
        label: String,
    },

    /// Print the BIP39 recovery phrase of this wallet. Also works on the wallet directory
    /// of a stopped node
    ShowRecoveryPhrase,

    /// Derive and persist the next deterministic PQ HD receive address
    NewAddress {
        /// Post-quantum signature tier (`mldsa87`, `mldsa65`, or `slhdsa256s` Cold Vault)
        #[arg(long, value_enum, default_value = "mldsa87")]
        scheme: SchemeArg,

        /// Optional label
        #[arg(long)]
        label: Option<String>,
    },

    /// Create a v3 Timelocked Recovery Vault (hot ML-DSA-87 + 0-delay SLH-DSA-256s recovery key)
    CreateVault {
        /// Hot-key spend delay in blocks (e.g. 144 ~ 6h, 576 ~ 24h)
        #[arg(long, default_value_t = 576)]
        delay_blocks: u32,

        /// Optional vault label
        #[arg(long, default_value = "recovery-vault")]
        label: String,
    },

    /// List all stored post-quantum addresses and v3 Recovery Vaults in this wallet
    List,

    /// Query live confirmed balance across all wallet addresses and v3 Recovery Vaults via node RPC
    Balance {
        /// Minimum confirmations required (default: 1)
        #[arg(long, default_value_t = 1)]
        min_conf: u64,
    },

    /// List live unspent UTXOs across all wallet addresses and v3 Recovery Vaults via node RPC
    ListUnspent {
        /// Minimum confirmations required (default: 0)
        #[arg(long, default_value_t = 0)]
        min_conf: u64,
    },

    /// Build, sign (NIST ML-DSA / SLH-DSA), and broadcast an SNV payment via node RPC
    Send {
        /// Destination Supernova Bech32m address (`nova1...` / `tnova1...`)
        #[arg(long)]
        to: String,

        /// Amount in SNV (e.g. 12.5)
        #[arg(long)]
        amount: f64,

        /// Fee rate in base units per vbyte (default: 1000)
        #[arg(long, default_value_t = 1000)]
        fee_rate: u64,

        /// Minimum confirmations required on spent inputs (default: 1)
        #[arg(long, default_value_t = 1)]
        min_conf: u64,

        /// Pay although an earlier payment, which the node did not confirm to have sent, may
        /// still go through or already has
        #[arg(long)]
        pay_again: bool,
    },

    /// Spend a matured v3 Timelocked Recovery Vault via its hot ML-DSA-87 key (after delay_blocks)
    SpendVault {
        /// Bech32m v3 Recovery Vault address to spend from
        #[arg(long)]
        vault: String,

        /// Destination Supernova Bech32m address
        #[arg(long)]
        to: String,

        /// Fee rate in base units per vbyte (default: 1000)
        #[arg(long, default_value_t = 1000)]
        fee_rate: u64,
    },

    /// Emergency 0-delay recovery sweep of a v3 Recovery Vault using its offline SLH-DSA-256s key
    RecoverySweep {
        /// Bech32m v3 Recovery Vault address to sweep
        #[arg(long)]
        vault: String,

        /// Safe destination Supernova Bech32m address
        #[arg(long)]
        to: String,

        /// Fee rate in base units per vbyte (default: 1500 for priority mempool override)
        #[arg(long, default_value_t = 1500)]
        fee_rate: u64,
    },

    /// Create a consensus v4 SHA-256 HTLC output address for trustless BTC <-> SNV atomic swaps
    HtlcCreate {
        /// 32-byte SHA-256 hashlock (64 hex chars), matching Bitcoin OP_SHA256 P2WSH
        #[arg(long)]
        hashlock: Option<String>,

        /// Optional 32-byte preimage (64 hex chars); derives SHA-256 hashlock automatically
        #[arg(long)]
        preimage: Option<String>,

        /// Generate a fresh random 32-byte preimage via OS CSPRNG and derive its SHA-256 hashlock
        #[arg(long)]
        generate_preimage: bool,

        /// Refund timelock delay in blocks from funding confirmation (e.g. 144 ~ 6h, must be >= 1)
        #[arg(long, default_value_t = 144)]
        refund_delay: u32,

        /// Claimer Supernova address (v0/v1/v2); omit (and omit --claim-pubkey-hash) to derive a new local key
        #[arg(long)]
        claim_address: Option<String>,

        /// Claimer 32-byte PQ pubkey hash (64 hex chars)
        #[arg(long)]
        claim_pubkey_hash: Option<String>,

        /// Refunder Supernova address (v0/v1/v2); omit (and omit --refund-pubkey-hash) to derive a new local key
        #[arg(long)]
        refund_address: Option<String>,

        /// Refunder 32-byte PQ pubkey hash (64 hex chars)
        #[arg(long)]
        refund_pubkey_hash: Option<String>,

        /// Optional swap label
        #[arg(long, default_value = "htlc-swap")]
        label: String,
    },

    /// Claim a funded v4 SHA-256 HTLC output by revealing its 32-byte SHA-256 preimage
    HtlcClaim {
        /// Bech32m v4 SHA-256 HTLC address
        #[arg(long)]
        htlc: String,

        /// 32-byte SHA-256 preimage (64 hex chars, or SUPERNOVA_HTLC_PREIMAGE env var)
        #[arg(long, env = "SUPERNOVA_HTLC_PREIMAGE", hide_env_values = true)]
        preimage: String,

        /// Destination Supernova Bech32m address to receive the claimed SNV
        #[arg(long)]
        to: String,

        /// Local wallet address owning the claim key (auto-detected from stored HTLC record if omitted)
        #[arg(long)]
        claim_address: Option<String>,

        /// Counterparty refunder address (used to derive refund_pubkey_hash if no local record exists)
        #[arg(long)]
        refund_address: Option<String>,

        /// Counterparty refunder 32-byte pubkey hash (64 hex chars; overrides stored record)
        #[arg(long)]
        refund_pubkey_hash: Option<String>,

        /// Fee rate in base units per vbyte (default: 1000)
        #[arg(long, default_value_t = 1000)]
        fee_rate: u64,
    },

    /// Refund an expired v4 SHA-256 HTLC output after refund_delay blocks have elapsed
    HtlcRefund {
        /// Bech32m v4 SHA-256 HTLC address
        #[arg(long)]
        htlc: String,

        /// Destination Supernova Bech32m address to receive the refunded SNV
        #[arg(long)]
        to: String,

        /// 32-byte SHA-256 hashlock (64 hex chars; auto-loaded from stored HTLC record if omitted)
        #[arg(long)]
        hashlock: Option<String>,

        /// Local wallet address owning the refund key (auto-detected from stored HTLC record if omitted)
        #[arg(long)]
        refund_address: Option<String>,

        /// Counterparty claimer address (used to derive claim_pubkey_hash if no local record exists)
        #[arg(long)]
        claim_address: Option<String>,

        /// Counterparty claimer 32-byte pubkey hash (64 hex chars; overrides stored record)
        #[arg(long)]
        claim_pubkey_hash: Option<String>,

        /// Fee rate in base units per vbyte (default: 1000)
        #[arg(long, default_value_t = 1000)]
        fee_rate: u64,

        /// Skip the local tip-height timelock check (the node still enforces consensus timelock)
        #[arg(long)]
        skip_timelock_check: bool,
    },

    /// Extract revealed 32-byte SHA-256 preimage(s) from a confirmed v4 HTLC claim transaction
    HtlcExtractPreimage {
        /// Transaction ID to fetch via node RPC `getrawtransaction`
        #[arg(long)]
        txid: Option<String>,

        /// Offline hex-encoded serialized Supernova transaction
        #[arg(long)]
        raw_tx: Option<String>,
    },

    /// Create an encrypted filesystem backup copy of the wallet directory (`0700`/`0600`)
    Backup {
        /// Destination backup directory path (must not already exist)
        #[arg(long)]
        output: String,
    },

    /// Decode any Supernova Bech32m address or hex script_pubkey (v0-v4 & reserved soft-forks)
    Decode {
        /// Bech32m address (`nova1...` / `tnova1...`) or hex-encoded script_pubkey
        target: String,
    },

    /// Generate an offline NIST FIPS 204 ML-DSA-87 keypair for post-quantum release signing
    ReleaseKeygen {
        /// Directory where `release_mldsa87.key` (0600) and `release_mldsa87.pub` will be written
        #[arg(long)]
        out_dir: String,
    },

    /// Sign a release file (e.g. `SHA256SUMS`) with an offline NIST FIPS 204 ML-DSA-87 key
    ReleaseSign {
        /// Path to `release_mldsa87.key` secret key file
        #[arg(long)]
        key: String,

        /// Path to artifact file to sign (e.g. `SHA256SUMS`)
        #[arg(long)]
        file: String,

        /// Release version tag bound into the signature (e.g. `v1.0.0`)
        #[arg(long)]
        tag: String,

        /// Output path for the detached signature JSON (default: `<file>.mldsa87.sig`)
        #[arg(long)]
        out: Option<String>,
    },

    /// Verify a detached NIST FIPS 204 ML-DSA-87 release signature offline
    ReleaseVerify {
        /// Path to maintainer `release_mldsa87.pub` public key file
        #[arg(long)]
        pubkey: String,

        /// Path to downloaded release file (e.g. `SHA256SUMS`)
        #[arg(long)]
        file: String,

        /// Path to detached signature file (e.g. `SHA256SUMS.mldsa87.sig`)
        #[arg(long)]
        sig: String,

        /// Expected release version tag (e.g. `v1.0.0`)
        #[arg(long)]
        tag: String,
    },
}

#[derive(Debug, Deserialize)]
struct RpcUtxo {
    address: String,
    txid: String,
    vout: u32,
    value: u64,
    height: u64,
    confirmations: u64,
    script_pubkey: String,
}

fn expand_dir(raw: &str) -> PathBuf {
    PathBuf::from(shellexpand::tilde(raw).into_owned())
}

fn require_passphrase(cli_pass: Option<String>) -> Result<String> {
    match cli_pass {
        Some(p) if !p.is_empty() => Ok(p),
        _ => Err(anyhow!(
            "Wallet passphrase required: pass --passphrase <SECRET> or set SUPERNOVA_WALLET_PASSPHRASE"
        )),
    }
}

/// Whether `api_key` would cross a network unencrypted.
fn exposes_api_key(rpc_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(rpc_url) else {
        return false;
    };
    let host = url.host_str().unwrap_or("").trim_matches(['[', ']']);
    let loopback = host == "localhost"
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    url.scheme() == "http" && !loopback
}

fn read_line(prompt: &str) -> Result<String> {
    eprintln!("{prompt}");
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .context("Failed to read standard input")?;
    Ok(line.trim().to_string())
}

/// Read an answer of limited size in limited time. The server chooses both.
fn read_limited(mut resp: reqwest::blocking::Response) -> Result<Vec<u8>> {
    let started = Instant::now();
    let mut body = Vec::new();
    let mut part = vec![0u8; 64 * 1024];
    loop {
        let n = resp.read(&mut part).context("Failed to read the RPC response")?;
        if n == 0 {
            return Ok(body);
        }
        if body.len() + n > MAX_RESPONSE_BYTES {
            return Err(anyhow!("The RPC response is too large"));
        }
        if started.elapsed() > MAX_READ_TIME {
            return Err(anyhow!("The RPC response takes too long"));
        }
        body.extend_from_slice(&part[..n]);
    }
}

fn rpc_call(rpc_url: &str, api_key: Option<&str>, method: &str, params: Value) -> Result<Value> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        // The API key and the request are meant for this server only.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Failed to initialize HTTP RPC client")?;

    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    let mut waits = 0;
    let resp = loop {
        let mut req = client.post(rpc_url).json(&request);
        if let Some(key) = api_key {
            if !key.trim().is_empty() {
                req = req.header("Authorization", format!("Bearer {}", key.trim()));
            }
        }
        let resp = req
            .send()
            .with_context(|| format!("Failed to reach Supernova RPC at {}", rpc_url))?;
        if resp.status() != reqwest::StatusCode::TOO_MANY_REQUESTS || waits == MAX_BUSY_WAITS {
            break resp;
        }
        waits += 1;
        let seconds = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
            .unwrap_or(10)
            .clamp(1, MAX_BUSY_WAIT_SECS);
        eprintln!("The node is limiting requests; trying again in {seconds} s");
        std::thread::sleep(Duration::from_secs(seconds));
    };
    let status = resp.status();
    if status.is_redirection() {
        let target = resp.headers().get(reqwest::header::LOCATION).map(|v| {
            String::from_utf8_lossy(v.as_bytes())
                .chars()
                .take(256)
                .collect::<String>()
        });
        return Err(anyhow!(
            "{} answered with a redirect to {:?} (HTTP {}), which is not followed. \
             If you trust that address, pass it as --rpc-url",
            rpc_url,
            target.unwrap_or_default(),
            status
        ));
    }
    let body: Value = serde_json::from_slice(&read_limited(resp)?)
        .with_context(|| format!("Non-JSON response from {} (HTTP {})", rpc_url, status))?;
    if let Some(err) = body.get("error").filter(|v| !v.is_null()) {
        return Err(anyhow!("RPC '{}' error: {}", method, err));
    }
    body.get("result")
        .cloned()
        .ok_or_else(|| anyhow!("RPC '{}' returned no result (HTTP {})", method, status))
}

/// Ask the node for the coins of `addresses`.
///
/// Every coin is listed once. A second entry could carry another amount or age than the
/// one that gets checked, and be spent in its place.
fn fetch_live_utxos(rpc_url: &str, api_key: Option<&str>, addresses: &[String]) -> Result<Vec<RpcUtxo>> {
    // One script can have an address on several networks. Asking for both would make an
    // honest node list its coins twice.
    let mut scripts = HashSet::new();
    let addresses: Vec<&String> = addresses
        .iter()
        .filter(|a| match OutputDescriptor::from_bech32m(a) {
            Ok((_, descriptor)) => scripts.insert(descriptor.to_script_pubkey()),
            Err(_) => true,
        })
        .collect();
    let mut seen = HashSet::new();
    let mut all = Vec::new();
    for chunk in addresses.chunks(128) {
        let val = rpc_call(rpc_url, api_key, "getaddressutxos", json!([chunk]))?;
        let batch: Vec<RpcUtxo> =
            serde_json::from_value(val).context("Failed to parse getaddressutxos response")?;
        for coin in batch {
            if !chunk.iter().any(|a| **a == coin.address) {
                return Err(anyhow!(
                    "The node listed a coin of {:?}, which is not an address of this wallet. \
                     Do not trust this node",
                    coin.address
                ));
            }
            if !seen.insert((parse_txid(&coin.txid)?, coin.vout)) {
                return Err(anyhow!(
                    "The node listed the coin {}:{} more than once. Do not trust this node",
                    coin.txid,
                    coin.vout
                ));
            }
            all.push(coin);
        }
    }
    Ok(all)
}

fn parse_txid(txid: &str) -> Result<[u8; 32]> {
    hex::decode(txid)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| anyhow!("The node returned an invalid txid: {:?}", txid))
}

/// Check a coin the node reported against the transaction that created it.
///
/// Signatures do not cover input amounts. Trusting an amount that is too low would send
/// the difference to miners as a fee, so any disagreement stops the spend.
fn verify_coin(
    rpc_url: &str,
    api_key: Option<&str>,
    coin: &RpcUtxo,
) -> Result<([u8; 32], VerifiedOutput)> {
    let txid = parse_txid(&coin.txid)?;
    let raw = rpc_call(rpc_url, api_key, "getrawtransaction", json!([coin.txid])).with_context(
        || {
            format!(
                "Cannot verify the amount of {}:{}, so it will not be spent. The node must \
                 support getrawtransaction for mined transactions",
                coin.txid, coin.vout
            )
        },
    )?;
    let raw = raw
        .as_str()
        .and_then(|r| hex::decode(r).ok())
        .ok_or_else(|| anyhow!("Invalid getrawtransaction response"))?;
    let verified = verify_previous_output(&raw, &txid, coin.vout)?;
    if verified.output.value() != coin.value
        || hex::encode(verified.output.script_pubkey()) != coin.script_pubkey.to_ascii_lowercase()
    {
        return Err(anyhow!(
            "The node reported {} base units for {}:{}, but the transaction pays {}. \
             Do not trust this node",
            coin.value,
            coin.txid,
            coin.vout,
            verified.output.value()
        ));
    }
    Ok((txid, verified))
}

fn check_fee_rate(fee_rate: u64) -> Result<()> {
    if fee_rate > MAX_FEE_RATE {
        return Err(anyhow!(
            "--fee-rate {} is above {}, the most that nodes relay",
            fee_rate,
            MAX_FEE_RATE
        ));
    }
    Ok(())
}

fn payment_script(address: &str, network: NetworkArg) -> Result<Vec<u8>> {
    if !address
        .to_ascii_lowercase()
        .starts_with(&format!("{}1", network.hrp()))
    {
        return Err(anyhow!(
            "Destination '{}' does not match wallet network HRP '{}1...'",
            address,
            network.hrp()
        ));
    }
    Address::from_str(address)
        .and_then(|a| a.payment_script())
        .map_err(|e| anyhow!("Invalid destination address '{}': {}", address, e))
}

fn broadcast(rpc_url: &str, api_key: Option<&str>, tx: &Transaction) -> Result<String> {
    let raw = hex::encode(bincode::serialize(tx).context("Failed to serialize transaction")?);
    rpc_call(rpc_url, api_key, "sendrawtransaction", json!([raw]))?;
    // Not the id the node answers with, which may be that of another payment.
    Ok(hex::encode(tx.hash()))
}

fn snv(base_units: u64) -> f64 {
    base_units as f64 / ATTO_PER_SNV as f64
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn open_hd_wallet(
    dir: &Path,
    passphrase: &str,
) -> Result<(WalletStorage, Keystore, NetworkArg)> {
    let mut storage = WalletStorage::open(dir).context("Failed to open encrypted wallet storage")?;
    storage
        .unlock(passphrase)
        .context("Failed to unlock wallet storage (wrong passphrase or corrupted canary)")?;
    let network = storage
        .load_metadata()
        .map(|m| NetworkArg::from_name(&m.network))
        .unwrap_or(NetworkArg::Mainnet);
    let (mnemonic, next_idx) = storage
        .load_hd_mnemonic()
        .context("Failed to load encrypted BIP39 HD seed")?
        .ok_or_else(|| {
            anyhow!(
                "Wallet directory has no BIP39 HD seed; run `supernova-wallet init` or `restore` first"
            )
        })?;
    let bip39_passphrase = storage
        .load_hd_bip39_passphrase()
        .context("Failed to load encrypted BIP39 passphrase")?;

    let mut keystore = Keystore::new();
    keystore
        .initialize_from_mnemonic(passphrase, &mnemonic, &bip39_passphrase)
        .context("Failed to rehydrate PQ HD keystore from persisted mnemonic")?;
    keystore.set_next_hd_index(next_idx);

    // Load all persisted keypairs into the in-memory keystore index
    for addr in storage.list_addresses()? {
        match storage.load_keypair(&addr) {
            Ok(kp) => keystore.load_keypair(addr, kp)?,
            Err(e) => eprintln!("Warning: cannot read the key of {addr}: {e}"),
        }
    }

    Ok((storage, keystore, network))
}

/// Whether `path`, which need not exist yet, lies in `dir`.
fn is_inside(path: &Path, dir: &Path) -> Result<bool> {
    let dir = dir.canonicalize()?;
    let path = std::env::current_dir()?.join(path);
    let existing = path
        .ancestors()
        .find_map(|p| p.canonicalize().ok())
        .ok_or_else(|| anyhow!("Invalid path {}", path.display()))?;
    Ok(existing.starts_with(dir))
}

fn copy_dir_secure(src: &Path, dst: &Path) -> Result<()> {
    if dst.exists() {
        return Err(anyhow!(
            "Backup destination {} already exists; choose a fresh path",
            dst.display()
        ));
    }
    std::fs::create_dir_all(dst)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o700));
    }
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_secure(&entry.path(), &target)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &target)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    Ok(())
}

fn build_and_broadcast_vault_spend(
    rpc_url: &str,
    api_key: Option<&str>,
    storage: &WalletStorage,
    network: NetworkArg,
    vault_addr: &str,
    to_addr: &str,
    fee_rate: u64,
    is_recovery_sweep: bool,
) -> Result<()> {
    let vault = storage
        .load_recovery_vault(vault_addr)?
        .ok_or_else(|| {
            anyhow!(
                "v3 Recovery Vault '{}' not found in this wallet (check `supernova-wallet list`)",
                vault_addr
            )
        })?;

    check_fee_rate(fee_rate)?;
    let dest_script = payment_script(to_addr, network)?;

    let hot_kp = storage
        .load_keypair(&vault.hot_address)
        .context("Missing hot ML-DSA-87 keypair for vault")?;
    let rec_kp = storage
        .load_keypair(&vault.recovery_address)
        .context("Missing recovery SLH-DSA-256s keypair for vault")?;

    let tip_height = rpc_call(rpc_url, api_key, "getblockcount", json!([]))?
        .as_u64()
        .ok_or_else(|| anyhow!("Invalid getblockcount response"))?;

    let vault_utxos = fetch_live_utxos(rpc_url, api_key, &[vault.vault_address.clone()])?;
    if vault_utxos.is_empty() {
        return Err(anyhow!(
            "No live unspent UTXOs found for v3 Recovery Vault {}",
            vault.vault_address
        ));
    }

    // Anyone can pay into a vault. A fresh deposit must not hold back the matured coins.
    let (ready, locked): (Vec<RpcUtxo>, Vec<RpcUtxo>) = vault_utxos.into_iter().partition(|u| {
        is_recovery_sweep || tip_height >= u.height.saturating_add(u64::from(vault.delay_blocks))
    });
    if let Some(next) = locked.iter().map(|u| u.height).min() {
        let unlock = next.saturating_add(u64::from(vault.delay_blocks));
        let note = format!(
            "{} vault coin(s) are still timelocked; the next unlocks at height {} (tip {}). \
             `recovery-sweep` can move them now",
            locked.len(),
            unlock,
            tip_height
        );
        if ready.is_empty() {
            return Err(anyhow!(note));
        }
        println!("{note}");
    }

    let vault_script = hex::decode(&vault.script_pubkey_hex).context("Corrupt vault record")?;
    let signer = VaultSigner {
        network: network.profile(),
        script: &vault_script,
        hot: &hot_kp,
        recovery: &rec_kp,
        recovery_sweep: is_recovery_sweep,
    };
    // Checking a coin takes a request, and nodes limit those. Dust, which anyone can send
    // here, must not use them up.
    let input_fee = signer.input_fee(&dest_script, fee_rate)?;
    let (ready, dust): (Vec<RpcUtxo>, Vec<RpcUtxo>) =
        ready.into_iter().partition(|u| u.value > input_fee);
    if ready.is_empty() {
        return Err(anyhow!(
            "The node reports {} coin(s) that can be moved now, but at --fee-rate {} moving \
             them costs more than they are worth",
            dust.len(),
            fee_rate
        ));
    }
    let mut coins = Vec::with_capacity(ready.len());
    // Count and value of the block rewards that mature at each height.
    let mut immature: BTreeMap<u64, (usize, u64)> = BTreeMap::new();
    for u in &ready {
        let (txid, verified) = verify_coin(rpc_url, api_key, u)?;
        if verified.output.script_pubkey() != vault_script {
            return Err(anyhow!("{}:{} does not belong to this vault", u.txid, u.vout));
        }
        // A miner can pay a block reward into any vault. Neither key can move it before it
        // matures, and nodes refuse the whole transaction that tries.
        if verified.is_coinbase && u.confirmations < COINBASE_MATURITY {
            let matures = u.height.saturating_add(COINBASE_MATURITY - 1);
            let (count, value) = immature.entry(matures).or_default();
            *count += 1;
            *value = value.saturating_add(verified.output.value());
            continue;
        }
        coins.push(VaultCoin {
            txid,
            vout: u.vout,
            value: verified.output.value(),
            confirm_height: u.height,
        });
    }
    if let Some((first, _)) = immature.first_key_value() {
        println!(
            "Skipping block rewards, which nobody can spend before {} confirmations (tip {}):",
            COINBASE_MATURITY, tip_height
        );
        for (matures, (count, value)) in &immature {
            println!(
                "  {} coin(s), {:.8} SNV: can be moved from height {}",
                count,
                snv(*value),
                matures
            );
        }
        if coins.is_empty() {
            return Err(anyhow!(
                "No coin of this vault can be moved now; its next block reward matures at height {}",
                first
            ));
        }
    }
    let movable = coins.len() + dust.len();

    let spends = build_vault_spends(coins, &signer, &dest_script, fee_rate)?;
    let spent: usize = spends.iter().map(|s| s.transaction.inputs().len()).sum();
    if spent < movable {
        println!(
            "Leaving {} coin(s) behind: moving them costs more than they are worth",
            movable - spent
        );
    }

    println!(
        "{} from {} to {}",
        if is_recovery_sweep {
            "v3 RecoverySweep (0-delay SLH-DSA-256s)"
        } else {
            "v3 HotTimelockedSpend (ML-DSA-87)"
        },
        vault.vault_address,
        to_addr
    );
    // One rejected transaction must not stop the rest of an emergency sweep.
    let mut failed = 0usize;
    for spend in &spends {
        let amount: u64 = spend.transaction.outputs().iter().map(|o| o.value()).sum();
        match broadcast(rpc_url, api_key, &spend.transaction) {
            Ok(txid) => println!("  TxID        : {}", txid),
            Err(e) => {
                failed += 1;
                println!("  NOT SENT    : {:#}", e);
            }
        }
        println!("  Amount      : {:.8} SNV", snv(amount));
        println!("  Fee         : {:.8} SNV", snv(spend.fee));
        println!("  Inputs      : {}", spend.transaction.inputs().len());
    }
    if failed > 0 {
        return Err(anyhow!("{} of {} transactions were not sent", failed, spends.len()));
    }
    Ok(())
}

/// The highest index at or after `from` whose address holds coins, within the look-ahead.
///
/// Change always goes to ML-DSA-87 addresses, so only those are asked for.
fn look_ahead(
    rpc_url: &str,
    api_key: Option<&str>,
    keystore: &Keystore,
    schemes: &[KeyScheme],
    network: NetworkArg,
    from: u32,
) -> Result<Option<u32>> {
    if !schemes.contains(&KeyScheme::MlDsa87) {
        return Ok(None);
    }
    let mut indexes = BTreeMap::new();
    for index in from..from.saturating_add(SCAN_LOOK_AHEAD) {
        let address =
            keystore.derive_hd_address_for_hrp(index, KeyScheme::MlDsa87, None, network.hrp())?;
        indexes.insert(address.to_string(), index);
    }
    let addresses: Vec<String> = indexes.keys().cloned().collect();
    let coins = fetch_live_utxos(rpc_url, api_key, &addresses)?;
    Ok(coins.iter().filter_map(|c| indexes.get(&c.address).copied()).max())
}

/// Persist a vault, both of its keys and the HD index they used.
fn store_vault(
    storage: &WalletStorage,
    keystore: &Keystore,
    network: NetworkArg,
    hot: &Address,
    recovery: &Address,
    delay_blocks: u32,
    label: String,
) -> Result<RecoveryVaultRecord> {
    let hot_kp = keystore.get_keypair(&hot.to_string())?;
    let rec_kp = keystore.get_keypair(&recovery.to_string())?;
    let descriptor =
        OutputDescriptor::p2pq_recovery_vault(delay_blocks, &hot_kp.public_key, &rec_kp.public_key)
            .map_err(|e| anyhow!("Failed to construct v3 Recovery Vault descriptor: {}", e))?;
    let record = RecoveryVaultRecord {
        vault_address: descriptor
            .to_bech32m(network.hrp())
            .map_err(|e| anyhow!("Failed to encode v3 Recovery Vault address: {}", e))?,
        script_pubkey_hex: hex::encode(descriptor.to_script_pubkey()),
        delay_blocks,
        hot_address: hot.to_string(),
        recovery_address: recovery.to_string(),
        label,
        created_at: unix_now(),
    };
    let (mnemonic, _) = storage
        .load_hd_mnemonic()?
        .ok_or_else(|| anyhow!("Missing HD mnemonic"))?;
    storage.store_keypair(&record.hot_address, &hot_kp)?;
    storage.store_keypair(&record.recovery_address, &rec_kp)?;
    storage.store_recovery_vault(&record)?;
    storage.store_hd_mnemonic(&mnemonic, keystore.next_hd_index())?;
    Ok(record)
}

fn main() -> Result<()> {
    env_logger::init();
    let cli = Cli::parse();
    let dir = expand_dir(&cli.wallet_dir);
    if cli.api_key.as_deref().is_some_and(|k| !k.trim().is_empty()) && exposes_api_key(&cli.rpc_url)
    {
        eprintln!(
            "Warning: sending the API key to {} without encryption. Use https:// or a tunnel",
            cli.rpc_url
        );
    }

    match cli.command {
        Commands::Init { label } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let mut storage =
                WalletStorage::open(&dir).context("Failed to create encrypted wallet storage")?;
            storage
                .unlock(&passphrase)
                .context("Failed to initialize wallet encryption")?;
            if storage.load_hd_mnemonic()?.is_some() {
                return Err(anyhow!(
                    "Wallet at {} is already initialized; refusing to overwrite existing seed",
                    dir.display()
                ));
            }

            let mut keystore = Keystore::new();
            let mnemonic = keystore
                .generate_mnemonic_and_initialize(&passphrase)
                .context("Failed to generate 24-word BIP39 PQ HD wallet")?;
            let addr = keystore
                .derive_next_address_for_hrp(KeyScheme::MlDsa87, Some(label), cli.network.hrp())
                .context("Failed to derive initial v1 ML-DSA-87 address")?;
            let kp = keystore
                .get_keypair(&addr.to_string())
                .context("Derived keypair missing from keystore")?;

            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            storage.store_metadata(&wallet::quantum_wallet::storage::WalletMetadata {
                version: 2,
                created_at: now,
                last_modified: now,
                network: cli.network.name().to_string(),
            })?;
            storage.store_hd_mnemonic(&mnemonic, keystore.next_hd_index())?;
            storage.store_hd_bip39_passphrase("")?;
            storage.store_keypair(&addr.to_string(), &kp)?;

            println!("Supernova Post-Quantum HD Wallet Initialized");
            println!("  Directory : {}", dir.display());
            println!("  Network   : {} (HRP: {})", cli.network.name(), cli.network.hrp());
            println!("  Address 0 : {} (v1 ML-DSA-87)", addr);
            println!();
            println!("WRITE DOWN THIS 24-WORD BIP39 RECOVERY PHRASE OFFLINE:");
            println!("  {}", mnemonic);
        }
        Commands::Restore {
            mnemonic,
            bip39_passphrase,
            count,
            scheme,
            scan,
        } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let mnemonic = match mnemonic {
                Some(m) => m,
                None => read_line("Enter the recovery phrase, then press Enter:")?,
            };
            let mut storage =
                WalletStorage::open(&dir).context("Failed to open wallet storage for restore")?;
            storage.unlock(&passphrase)?;
            if storage.load_hd_mnemonic()?.is_some() {
                return Err(anyhow!(
                    "Wallet at {} already contains a seed; restore into a fresh --wallet-dir",
                    dir.display()
                ));
            }

            let mut keystore = Keystore::new();
            keystore
                .initialize_from_mnemonic(&passphrase, &mnemonic, &bip39_passphrase)
                .context("Invalid BIP39 mnemonic phrase")?;

            // One counter numbers the addresses of all schemes, and the phrase does not
            // record which scheme an index used, so every scheme is derived at each index.
            let schemes = match scheme {
                Some(s) => vec![s.into()],
                None => ALL_SCHEMES.to_vec(),
            };
            let mut derived = Vec::new();
            let (mut next, mut end) = (0u32, count);
            loop {
                if next >= end {
                    if !scan {
                        break;
                    }
                    let api_key = cli.api_key.as_deref();
                    let found =
                        look_ahead(&cli.rpc_url, api_key, &keystore, &schemes, cli.network, next)?;
                    let Some(index) = found else { break };
                    end = index.saturating_add(1).saturating_add(count);
                }
                let mut batch = Vec::new();
                for index in next..end {
                    for key_scheme in &schemes {
                        let addr = keystore
                            .derive_hd_address_for_hrp(
                                index,
                                *key_scheme,
                                Some(format!("restored-{}", index)),
                                cli.network.hrp(),
                            )?
                            .to_string();
                        storage.store_keypair(&addr, &keystore.get_keypair(&addr)?)?;
                        batch.push((index, *key_scheme, addr));
                    }
                }
                next = end;
                if scan {
                    let addrs: Vec<String> = batch.iter().map(|(_, _, a)| a.clone()).collect();
                    let coins = fetch_live_utxos(&cli.rpc_url, cli.api_key.as_deref(), &addrs)?;
                    let last_used = batch
                        .iter()
                        .filter(|(_, _, a)| coins.iter().any(|c| c.address == *a))
                        .map(|(index, _, _)| *index)
                        .max();
                    if let Some(index) = last_used {
                        end = index.saturating_add(1).saturating_add(count);
                    }
                }
                derived.extend(batch);
            }
            keystore.set_next_hd_index(next);

            let now = unix_now();
            storage.store_metadata(&wallet::quantum_wallet::storage::WalletMetadata {
                version: 2,
                created_at: now,
                last_modified: now,
                network: cli.network.name().to_string(),
            })?;
            // The mnemonic marks the wallet as complete, so it goes last. A crash before it
            // leaves a wallet that can be restored again; a crash after it, but without the
            // BIP39 passphrase, would leave one that derives the wrong addresses.
            storage.store_hd_bip39_passphrase(&bip39_passphrase)?;
            storage.store_hd_mnemonic(&mnemonic, keystore.next_hd_index())?;

            println!(
                "Restored {} deterministic address(es) at {} HD index(es) into {}",
                derived.len(),
                next,
                dir.display()
            );
            for (idx, key_scheme, addr) in &derived {
                println!("  [{}] {} ({:?})", idx, addr, key_scheme);
            }
            if scan {
                println!(
                    "Only coins that are unspent now could be found. If some are missing, \
                     restore into a fresh directory with a larger --count."
                );
            }
            println!("v3 Recovery Vaults need `restore-vault` as well.");
        }
        Commands::RestoreVault {
            hot_index,
            recovery_index,
            delay_blocks,
            label,
        } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, keystore, network) = open_hd_wallet(&dir, &passphrase)?;
            let hot = keystore.derive_hd_address_for_hrp(
                hot_index,
                KeyScheme::MlDsa87,
                Some(format!("{}-hot", label)),
                network.hrp(),
            )?;
            let recovery = keystore.derive_hd_address_for_hrp(
                recovery_index,
                KeyScheme::SlhDsa256sColdVault,
                Some(format!("{}-recovery", label)),
                network.hrp(),
            )?;
            let next = keystore
                .next_hd_index()
                .max(hot_index.saturating_add(1))
                .max(recovery_index.saturating_add(1));
            keystore.set_next_hd_index(next);
            let vault = store_vault(&storage, &keystore, network, &hot, &recovery, delay_blocks, label)?;
            println!("Restored v3 Timelocked Recovery Vault");
            println!("  Vault Address  : {}", vault.vault_address);
            println!("Check that this is the address you know before relying on it.");
        }
        Commands::ShowRecoveryPhrase => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let mut storage = WalletStorage::open(&dir)?;
            storage.unlock(&passphrase)?;
            let (mnemonic, next_index) = storage
                .load_hd_mnemonic()?
                .ok_or_else(|| anyhow!("This wallet has no recovery phrase; back up its files"))?;
            eprintln!("Anyone who reads this phrase can take the coins of this wallet.");
            println!("{}", mnemonic);
            if !storage.load_hd_bip39_passphrase()?.is_empty() {
                eprintln!("A BIP39 passphrase is also required to restore this wallet.");
            }
            eprintln!("HD indexes in use: {}", next_index);
            for v in storage.list_recovery_vaults()? {
                let index = |addr: &str| {
                    storage.load_keypair(addr).ok().and_then(|kp| kp.hd_index).map_or_else(
                        || "none (back up the wallet files)".to_string(),
                        |i| i.to_string(),
                    )
                };
                eprintln!(
                    "Vault {}: hot index {}, recovery index {}, delay {}",
                    v.vault_address,
                    index(&v.hot_address),
                    index(&v.recovery_address),
                    v.delay_blocks
                );
            }
        }
        Commands::NewAddress { scheme, label } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, keystore, network) = open_hd_wallet(&dir, &passphrase)?;
            let key_scheme: KeyScheme = scheme.into();
            let addr = keystore.derive_next_address_for_hrp(key_scheme, label, network.hrp())?;
            let kp = keystore.get_keypair(&addr.to_string())?;
            let (mnemonic, _) = storage
                .load_hd_mnemonic()?
                .ok_or_else(|| anyhow!("Missing HD mnemonic"))?;
            storage.store_keypair(&addr.to_string(), &kp)?;
            storage.store_hd_mnemonic(&mnemonic, keystore.next_hd_index())?;

            let tier = match key_scheme {
                KeyScheme::MlDsa65 => "v0 ML-DSA-65",
                KeyScheme::MlDsa87 => "v1 ML-DSA-87",
                KeyScheme::SlhDsa256sColdVault => "v2 SLH-DSA-256s Cold Vault",
            };
            println!("{} ({}, index #{})", addr, tier, kp.hd_index.unwrap_or(0));
        }
        Commands::CreateVault {
            delay_blocks,
            label,
        } => {
            if delay_blocks == 0 {
                return Err(anyhow!("--delay-blocks must be >= 1"));
            }
            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, keystore, network) = open_hd_wallet(&dir, &passphrase)?;

            let hot_addr = keystore.derive_next_address_for_hrp(
                KeyScheme::MlDsa87,
                Some(format!("{}-hot", label)),
                network.hrp(),
            )?;
            let rec_addr = keystore.derive_next_address_for_hrp(
                KeyScheme::SlhDsa256sColdVault,
                Some(format!("{}-recovery", label)),
                network.hrp(),
            )?;
            let vault =
                store_vault(&storage, &keystore, network, &hot_addr, &rec_addr, delay_blocks, label)?;
            let hot_index = keystore.get_keypair(&vault.hot_address)?.hd_index.unwrap_or(0);
            let recovery_index =
                keystore.get_keypair(&vault.recovery_address)?.hd_index.unwrap_or(0);

            println!("Created v3 Timelocked Recovery Vault");
            println!("  Vault Address  : {}", vault.vault_address);
            println!("  ScriptPubKey   : {}", vault.script_pubkey_hex);
            println!("  Delay Blocks   : {}", delay_blocks);
            println!("  Hot Key (v1)   : {} (index #{})", hot_addr, hot_index);
            println!(
                "  Recovery (v2)  : {} (index #{}, 0-delay emergency sweep)",
                rec_addr, recovery_index
            );
            println!();
            println!("WRITE THIS DOWN WITH YOUR RECOVERY PHRASE. The phrase alone cannot find the vault:");
            println!(
                "  restore-vault --hot-index {} --recovery-index {} --delay-blocks {}",
                hot_index, recovery_index, delay_blocks
            );
        }
        Commands::List => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let mut storage = WalletStorage::open(&dir)?;
            storage.unlock(&passphrase)?;
            let mut addrs = storage.list_addresses()?;
            addrs.sort();
            println!("Stored Post-Quantum Addresses ({}):", addrs.len());
            for addr in addrs {
                let kp = storage.load_keypair(&addr)?;
                println!(
                    "  {}  scheme={:?}  hd_index={:?}  label={:?}",
                    addr, kp.scheme, kp.hd_index, kp.label
                );
            }
            let vaults = storage.list_recovery_vaults()?;
            if !vaults.is_empty() {
                println!("\nv3 Timelocked Recovery Vaults ({}):", vaults.len());
                for v in vaults {
                    println!(
                        "  {}  delay={}blk  label={}  hot={}  recovery={}",
                        v.vault_address, v.delay_blocks, v.label, v.hot_address, v.recovery_address
                    );
                }
            }
            let htlcs = storage.list_htlc_records()?;
            if !htlcs.is_empty() {
                println!("\nv4 SHA-256 HTLC Atomic Swaps ({}):", htlcs.len());
                for h in htlcs {
                    println!(
                        "  {}  delay={}blk  hashlock={}  label={}",
                        h.htlc_address, h.refund_delay_blocks, h.hashlock_hex, h.label
                    );
                }
            }
        }
        Commands::Balance { min_conf } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, _keystore, network) = open_hd_wallet(&dir, &passphrase)?;
            let mut query_addrs = storage.list_addresses()?;
            let vaults = storage.list_recovery_vaults()?;
            let vault_set: std::collections::HashSet<String> =
                vaults.iter().map(|v| v.vault_address.clone()).collect();
            for v in &vaults {
                query_addrs.push(v.vault_address.clone());
            }

            let utxos = fetch_live_utxos(&cli.rpc_url, cli.api_key.as_deref(), &query_addrs)?;
            let mut regular_confirmed: u64 = 0;
            let mut regular_unconfirmed: u64 = 0;
            let mut vault_confirmed: u64 = 0;
            let mut vault_unconfirmed: u64 = 0;

            for u in &utxos {
                let is_vault = vault_set.contains(&u.address);
                if u.confirmations >= min_conf {
                    if is_vault {
                        vault_confirmed = vault_confirmed.saturating_add(u.value);
                    } else {
                        regular_confirmed = regular_confirmed.saturating_add(u.value);
                    }
                } else if is_vault {
                    vault_unconfirmed = vault_unconfirmed.saturating_add(u.value);
                } else {
                    regular_unconfirmed = regular_unconfirmed.saturating_add(u.value);
                }
            }

            let ticker = if matches!(network, NetworkArg::Mainnet) {
                "SNV"
            } else {
                "tSNV"
            };
            println!("Supernova Wallet Balance ({}):", network.name());
            println!(
                "  Spendable (conf >= {}) : {:.8} {}",
                min_conf,
                regular_confirmed as f64 / ATTO_PER_SNV as f64,
                ticker
            );
            if regular_unconfirmed > 0 {
                println!(
                    "  Unconfirmed            : {:.8} {}",
                    regular_unconfirmed as f64 / ATTO_PER_SNV as f64,
                    ticker
                );
            }
            if vault_confirmed > 0 || vault_unconfirmed > 0 {
                println!(
                    "  v3 Recovery Vaults     : {:.8} {} (unconfirmed: {:.8} {})",
                    vault_confirmed as f64 / ATTO_PER_SNV as f64,
                    ticker,
                    vault_unconfirmed as f64 / ATTO_PER_SNV as f64,
                    ticker
                );
            }
            println!(
                "  Total UTXOs            : {}",
                utxos.len()
            );
        }
        Commands::ListUnspent { min_conf } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, _keystore, network) = open_hd_wallet(&dir, &passphrase)?;
            let mut query_addrs = storage.list_addresses()?;
            let vaults = storage.list_recovery_vaults()?;
            let vault_set: std::collections::HashSet<String> =
                vaults.iter().map(|v| v.vault_address.clone()).collect();
            for v in &vaults {
                query_addrs.push(v.vault_address.clone());
            }

            let utxos: Vec<RpcUtxo> =
                fetch_live_utxos(&cli.rpc_url, cli.api_key.as_deref(), &query_addrs)?
                    .into_iter()
                    .filter(|u| u.confirmations >= min_conf)
                    .collect();
            let ticker = if matches!(network, NetworkArg::Mainnet) {
                "SNV"
            } else {
                "tSNV"
            };
            println!("Live Unspent Outputs ({}):", utxos.len());
            for u in utxos {
                let kind = if vault_set.contains(&u.address) {
                    "v3-vault"
                } else {
                    "standard"
                };
                println!(
                    "  {}:{}  {:.8} {}  conf={}  height={}  type={}  addr={}",
                    u.txid,
                    u.vout,
                    u.value as f64 / ATTO_PER_SNV as f64,
                    ticker,
                    u.confirmations,
                    u.height,
                    kind,
                    u.address
                );
            }
        }
        Commands::Send {
            to,
            amount,
            fee_rate,
            min_conf,
            pay_again,
        } => {
            if !amount.is_finite() || amount <= 0.0 {
                return Err(anyhow!("--amount must be a positive finite SNV value"));
            }
            let amount_base = (amount * ATTO_PER_SNV as f64).round() as u64;
            if amount_base < 546 {
                return Err(anyhow!("Amount is below dust threshold (546 base units)"));
            }

            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, keystore, network) = open_hd_wallet(&dir, &passphrase)?;

            check_fee_rate(fee_rate)?;
            payment_script(&to, network)?;
            let recipient_addr = Address::from_str(&to)
                .map_err(|e| anyhow!("Invalid recipient address '{}': {}", to, e))?;

            let wallet_addrs = storage.list_addresses()?;
            if wallet_addrs.is_empty() {
                return Err(anyhow!("Wallet has no addresses; run `init` or `new-address`"));
            }
            let live_utxos = fetch_live_utxos(&cli.rpc_url, cli.api_key.as_deref(), &wallet_addrs)?;

            // An earlier payment that the node called failed may have been broadcast all the
            // same. Spending one of its coins again makes sure that only one can confirm.
            let unsettled = storage.load_unsettled_payment()?.filter(|_| !pay_again);
            if let Some(earlier) = &unsettled {
                let listed = live_utxos.iter().any(|u| {
                    u.vout == earlier.coin.1 && u.txid.eq_ignore_ascii_case(&hex::encode(earlier.coin.0))
                });
                if !listed {
                    return Err(anyhow!(
                        "Nothing was sent. An earlier payment of {:.8} SNV to {} (TxID {}) was \
                         reported as failed, but the coin it spends is gone. Either it was paid \
                         after all, or another payment used that coin. Look up the TxID, best on \
                         another node, then add --pay-again if a new payment is still wanted",
                        snv(earlier.amount),
                        earlier.recipient,
                        hex::encode(earlier.txid)
                    ));
                }
            }
            let mut spendable: Vec<Utxo> = Vec::new();
            for u in live_utxos {
                if u.confirmations < min_conf {
                    continue;
                }
                let owned = keystore
                    .get_keypair(&u.address)
                    .is_ok_and(|kp| hex::encode(kp.address.to_script_pubkey()) == u.script_pubkey
                        || hex::encode(kp.address.pubkey_hash()) == u.script_pubkey);
                if !owned {
                    continue;
                }
                spendable.push(Utxo {
                    txid: parse_txid(&u.txid)?,
                    vout: u.vout,
                    script_pubkey: hex::decode(&u.script_pubkey).unwrap_or_default(),
                    address: u.address,
                    value: u.value,
                    block_height: u.height,
                    confirmations: u.confirmations,
                    spendable: true,
                    solvable: true,
                    label: None,
                    is_coinbase: false,
                });
            }

            if spendable.is_empty() {
                return Err(anyhow!(
                    "No spendable UTXOs with confirmations >= {} found via {}",
                    min_conf,
                    cli.rpc_url
                ));
            }

            let cfg = BuilderConfig {
                fee_rate,
                ..BuilderConfig::default()
            };
            let keystore = Arc::new(keystore);
            let mut builder =
                TransactionBuilder::new(Arc::clone(&keystore), network.profile(), cfg);
            builder.add_output(recipient_addr, amount_base)?;
            if let Some(earlier) = &unsettled {
                builder.require_coin(earlier.coin.0, earlier.coin.1);
            }

            // Verify the chosen coins, and choose again if one turns out to be an immature
            // block reward, which only its own transaction reveals.
            let mut verified = std::collections::HashSet::new();
            loop {
                builder.select_coins(&spendable)?;
                let mut immature = false;
                for outpoint in builder.selected_outpoints() {
                    if !verified.insert(outpoint) {
                        continue;
                    }
                    let Some(coin) = spendable
                        .iter_mut()
                        .find(|c| (c.txid, c.vout) == outpoint)
                    else {
                        continue;
                    };
                    let claim = RpcUtxo {
                        address: coin.address.clone(),
                        txid: hex::encode(coin.txid),
                        vout: coin.vout,
                        value: coin.value,
                        height: coin.block_height,
                        confirmations: coin.confirmations,
                        script_pubkey: hex::encode(&coin.script_pubkey),
                    };
                    let (_, previous) =
                        verify_coin(&cli.rpc_url, cli.api_key.as_deref(), &claim)?;
                    coin.is_coinbase = previous.is_coinbase;
                    immature |= !coin.is_mature();
                }
                if !immature {
                    break;
                }
            }

            // Change goes to a new key, never to a vault key or an address already in use.
            // The key is stored before anything can pay it.
            let change_addr = keystore.derive_next_address_for_hrp(
                KeyScheme::MlDsa87,
                Some("change".to_string()),
                network.hrp(),
            )?;
            storage.store_keypair(
                &change_addr.to_string(),
                &keystore.get_keypair(&change_addr.to_string())?,
            )?;
            let (mnemonic, _) = storage
                .load_hd_mnemonic()?
                .ok_or_else(|| anyhow!("Missing HD mnemonic"))?;
            storage.store_hd_mnemonic(&mnemonic, keystore.next_hd_index())?;
            builder.set_change_address(change_addr);

            let signed_tx = builder.build_and_sign()?;
            let sent: u64 = signed_tx.outputs().iter().map(|o| o.value()).sum();
            let fee = builder.selected_value().saturating_sub(sent);
            if unsettled.is_none() {
                if let Some(coin) = builder.selected_outpoints().first() {
                    storage.store_unsettled_payment(&UnsettledPayment {
                        txid: signed_tx.hash(),
                        coin: *coin,
                        recipient: to.clone(),
                        amount: amount_base,
                    })?;
                }
            }
            let txid = broadcast(&cli.rpc_url, cli.api_key.as_deref(), &signed_tx).with_context(
                || {
                    format!(
                        "The node did not confirm that it sent the payment. It may go through \
                         all the same: look for TxID {}. Repeating this command is safe, because \
                         the new payment spends the same coin and only one of them can confirm",
                        hex::encode(signed_tx.hash())
                    )
                },
            )?;
            storage.clear_unsettled_payment()?;

            println!("Transaction broadcast successfully!");
            println!("  TxID      : {}", txid);
            println!("  Recipient : {}", to);
            println!("  Amount    : {:.8} SNV", snv(amount_base));
            println!("  Fee       : {:.8} SNV", snv(fee));
            println!("  Inputs    : {}", signed_tx.inputs().len());
            println!("  Outputs   : {}", signed_tx.outputs().len());
        }
        Commands::SpendVault {
            vault,
            to,
            fee_rate,
        } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, _keystore, network) = open_hd_wallet(&dir, &passphrase)?;
            build_and_broadcast_vault_spend(
                &cli.rpc_url,
                cli.api_key.as_deref(),
                &storage,
                network,
                &vault,
                &to,
                fee_rate,
                false,
            )?;
        }
        Commands::RecoverySweep {
            vault,
            to,
            fee_rate,
        } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, _keystore, network) = open_hd_wallet(&dir, &passphrase)?;
            build_and_broadcast_vault_spend(
                &cli.rpc_url,
                cli.api_key.as_deref(),
                &storage,
                network,
                &vault,
                &to,
                fee_rate,
                true,
            )?;
        }
        Commands::HtlcCreate {
            hashlock,
            preimage,
            generate_preimage,
            refund_delay,
            claim_address,
            claim_pubkey_hash,
            refund_address,
            refund_pubkey_hash,
            label,
        } => {
            if refund_delay == 0 {
                return Err(anyhow!("--refund-delay must be >= 1"));
            }
            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, keystore, network) = open_hd_wallet(&dir, &passphrase)?;

            let (resolved_hashlock, revealed_preimage): ([u8; 32], Option<[u8; 32]>) =
                match (hashlock, preimage, generate_preimage) {
                    (Some(h), None, false) => (parse_32_hex("hashlock", &h)?, None),
                    (None, Some(p), false) => {
                        let pre = parse_32_hex("preimage", &p)?;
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

            let (claim_pk_hash, local_claim_address) = resolve_htlc_party(
                &storage,
                &keystore,
                network,
                claim_address,
                claim_pubkey_hash,
                &format!("{}-claim", label),
            )?;
            let (refund_pk_hash, local_refund_address) = resolve_htlc_party(
                &storage,
                &keystore,
                network,
                refund_address,
                refund_pubkey_hash,
                &format!("{}-refund", label),
            )?;

            let desc = OutputDescriptor::p2pq_htlc_sha256(
                refund_delay,
                resolved_hashlock,
                claim_pk_hash,
                refund_pk_hash,
            )
            .map_err(|e| anyhow!("Failed to construct v4 HTLC descriptor: {}", e))?;
            let htlc_address = desc
                .to_bech32m(network.hrp())
                .map_err(|e| anyhow!("Failed to encode v4 HTLC address: {}", e))?;
            let script_hex = hex::encode(desc.to_script_pubkey());

            let record = HtlcRecord {
                htlc_address: htlc_address.clone(),
                script_pubkey_hex: script_hex.clone(),
                hashlock_hex: hex::encode(resolved_hashlock),
                refund_delay_blocks: refund_delay,
                claim_pubkey_hash_hex: hex::encode(claim_pk_hash),
                refund_pubkey_hash_hex: hex::encode(refund_pk_hash),
                local_claim_address: local_claim_address.clone(),
                local_refund_address: local_refund_address.clone(),
                label,
                created_at: unix_now(),
            };
            storage.store_htlc_record(&record)?;

            println!("Created v4 Consensus SHA-256 HTLC");
            println!("  HTLC Address       : {}", htlc_address);
            println!("  ScriptPubKey       : {}", script_hex);
            println!("  SHA-256 Hashlock   : {}", record.hashlock_hex);
            if let Some(pre) = revealed_preimage {
                println!("  Preimage (SECRET!) : {}", hex::encode(pre));
            }
            println!("  Refund Delay       : {} blocks", refund_delay);
            println!("  Claim PubKey Hash  : {}", record.claim_pubkey_hash_hex);
            if let Some(addr) = &local_claim_address {
                println!("  Local Claim Addr   : {}", addr);
            }
            println!("  Refund PubKey Hash : {}", record.refund_pubkey_hash_hex);
            if let Some(addr) = &local_refund_address {
                println!("  Local Refund Addr  : {}", addr);
            }
        }
        Commands::HtlcClaim {
            htlc,
            preimage,
            to,
            claim_address,
            refund_address,
            refund_pubkey_hash,
            fee_rate,
        } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, _keystore, network) = open_hd_wallet(&dir, &passphrase)?;
            check_fee_rate(fee_rate)?;
            let preimage_bytes = parse_32_hex("preimage", &preimage)?;
            let (hrp, desc) = OutputDescriptor::from_bech32m(&htlc)
                .map_err(|e| anyhow!("Invalid v4 HTLC address '{}': {}", htlc, e))?;
            if hrp != network.hrp() || desc.version != WitnessVersion::V4Htlc {
                return Err(anyhow!(
                    "Address '{}' is not a v4 SHA-256 HTLC for network '{}'",
                    htlc,
                    network.name()
                ));
            }
            let dest_script = payment_script(&to, network)?;
            let stored = storage.load_htlc_record(&htlc)?;

            let claim_addr = claim_address
                .or_else(|| stored.as_ref().and_then(|r| r.local_claim_address.clone()))
                .ok_or_else(|| {
                    anyhow!(
                        "Specify --claim-address (no local claim key recorded for HTLC '{}')",
                        htlc
                    )
                })?;
            let claim_kp = storage
                .load_keypair(&claim_addr)
                .with_context(|| format!("Missing local claim keypair for '{}'", claim_addr))?;

            let refund_pk_hash = if let Some(h) = refund_pubkey_hash {
                parse_32_hex("refund-pubkey-hash", &h)?
            } else if let Some(addr) = refund_address {
                pubkey_hash_from_address(&addr)?
            } else if let Some(rec) = &stored {
                parse_32_hex("stored refund_pubkey_hash", &rec.refund_pubkey_hash_hex)?
            } else {
                return Err(anyhow!(
                    "Specify --refund-address or --refund-pubkey-hash (no stored HTLC record found)"
                ));
            };

            let coins = fetch_verified_htlc_coins(
                &cli.rpc_url,
                cli.api_key.as_deref(),
                &htlc,
                &desc.to_script_pubkey(),
            )?;
            let signer = HtlcSigner {
                network: network.profile(),
                descriptor: &desc,
                signer_key: &claim_kp,
                mode: HtlcSpendMode::Claim {
                    preimage: preimage_bytes,
                    refund_pubkey_hash: refund_pk_hash,
                },
            };
            let spend = build_htlc_spend(coins, &signer, &dest_script, fee_rate)?;
            let txid = broadcast(&cli.rpc_url, cli.api_key.as_deref(), &spend.transaction)?;
            let amount: u64 = spend.transaction.outputs().iter().map(|o| o.value()).sum();

            println!("v4 SHA-256 HTLC Claim broadcast successfully!");
            println!("  TxID             : {}", txid);
            println!("  HTLC Address     : {}", htlc);
            println!("  Recipient        : {}", to);
            println!("  Revealed Preimage: {}", hex::encode(preimage_bytes));
            println!(
                "  SHA-256 Hashlock : {}",
                hex::encode(htlc_sha256_hashlock(&preimage_bytes))
            );
            println!("  Amount           : {:.8} SNV", snv(amount));
            println!("  Fee              : {:.8} SNV", snv(spend.fee));
        }
        Commands::HtlcRefund {
            htlc,
            to,
            hashlock,
            refund_address,
            claim_address,
            claim_pubkey_hash,
            fee_rate,
            skip_timelock_check,
        } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let (storage, _keystore, network) = open_hd_wallet(&dir, &passphrase)?;
            check_fee_rate(fee_rate)?;
            let (hrp, desc) = OutputDescriptor::from_bech32m(&htlc)
                .map_err(|e| anyhow!("Invalid v4 HTLC address '{}': {}", htlc, e))?;
            if hrp != network.hrp() || desc.version != WitnessVersion::V4Htlc {
                return Err(anyhow!(
                    "Address '{}' is not a v4 SHA-256 HTLC for network '{}'",
                    htlc,
                    network.name()
                ));
            }
            let delay_blocks = desc
                .htlc_refund_delay_blocks()
                .ok_or_else(|| anyhow!("Missing refund_delay_blocks on v4 HTLC descriptor"))?;
            let dest_script = payment_script(&to, network)?;
            let stored = storage.load_htlc_record(&htlc)?;

            let hashlock_bytes = if let Some(h) = hashlock {
                parse_32_hex("hashlock", &h)?
            } else if let Some(rec) = &stored {
                parse_32_hex("stored hashlock", &rec.hashlock_hex)?
            } else {
                return Err(anyhow!(
                    "Specify --hashlock (no stored HTLC record found for '{}')",
                    htlc
                ));
            };
            let refund_addr = refund_address
                .or_else(|| stored.as_ref().and_then(|r| r.local_refund_address.clone()))
                .ok_or_else(|| {
                    anyhow!(
                        "Specify --refund-address (no local refund key recorded for HTLC '{}')",
                        htlc
                    )
                })?;
            let refund_kp = storage
                .load_keypair(&refund_addr)
                .with_context(|| format!("Missing local refund keypair for '{}'", refund_addr))?;

            let claim_pk_hash = if let Some(h) = claim_pubkey_hash {
                parse_32_hex("claim-pubkey-hash", &h)?
            } else if let Some(addr) = claim_address {
                pubkey_hash_from_address(&addr)?
            } else if let Some(rec) = &stored {
                parse_32_hex("stored claim_pubkey_hash", &rec.claim_pubkey_hash_hex)?
            } else {
                return Err(anyhow!(
                    "Specify --claim-address or --claim-pubkey-hash (no stored HTLC record found)"
                ));
            };

            let tip_height = rpc_call(&cli.rpc_url, cli.api_key.as_deref(), "getblockcount", json!([]))?
                .as_u64()
                .ok_or_else(|| anyhow!("Invalid getblockcount response"))?;
            let coins = fetch_verified_htlc_coins(
                &cli.rpc_url,
                cli.api_key.as_deref(),
                &htlc,
                &desc.to_script_pubkey(),
            )?;
            if !skip_timelock_check {
                for c in &coins {
                    let unlock = c.confirm_height.saturating_add(u64::from(delay_blocks));
                    if tip_height < unlock {
                        return Err(anyhow!(
                            "HTLC coin {}:{} is still timelocked until height {} (current tip {}, confirmed at {}, delay {} blocks)",
                            hex::encode(c.txid),
                            c.vout,
                            unlock,
                            tip_height,
                            c.confirm_height,
                            delay_blocks
                        ));
                    }
                }
            }

            let signer = HtlcSigner {
                network: network.profile(),
                descriptor: &desc,
                signer_key: &refund_kp,
                mode: HtlcSpendMode::Refund {
                    hashlock: hashlock_bytes,
                    claim_pubkey_hash: claim_pk_hash,
                },
            };
            let spend = build_htlc_spend(coins, &signer, &dest_script, fee_rate)?;
            let txid = broadcast(&cli.rpc_url, cli.api_key.as_deref(), &spend.transaction)?;
            let amount: u64 = spend.transaction.outputs().iter().map(|o| o.value()).sum();

            println!("v4 SHA-256 HTLC Refund broadcast successfully!");
            println!("  TxID             : {}", txid);
            println!("  HTLC Address     : {}", htlc);
            println!("  Recipient        : {}", to);
            println!("  SHA-256 Hashlock : {}", hex::encode(hashlock_bytes));
            println!("  Amount           : {:.8} SNV", snv(amount));
            println!("  Fee              : {:.8} SNV", snv(spend.fee));
        }
        Commands::HtlcExtractPreimage { txid, raw_tx } => {
            let raw_bytes = match (txid, raw_tx) {
                (Some(id), None) => {
                    let val = rpc_call(
                        &cli.rpc_url,
                        cli.api_key.as_deref(),
                        "getrawtransaction",
                        json!([id]),
                    )?;
                    let hex_str = val
                        .as_str()
                        .ok_or_else(|| anyhow!("Invalid getrawtransaction response"))?;
                    hex::decode(hex_str.trim_start_matches("0x"))
                        .context("Node returned non-hex raw transaction")?
                }
                (None, Some(raw)) => hex::decode(raw.trim_start_matches("0x"))
                    .context("Invalid hex passed to --raw-tx")?,
                _ => return Err(anyhow!("Specify exactly one of --txid or --raw-tx")),
            };
            let preimages = extract_htlc_preimages_from_raw_tx(&raw_bytes)?;
            if preimages.is_empty() {
                println!("No v4 HTLC claim preimages found in transaction.");
            } else {
                for (idx, pre) in preimages.iter().enumerate() {
                    println!("Preimage #{}:", idx + 1);
                    println!("  Preimage         : {}", hex::encode(pre));
                    println!(
                        "  SHA-256 Hashlock : {}",
                        hex::encode(htlc_sha256_hashlock(pre))
                    );
                }
            }
        }
        Commands::Backup { output } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let mut storage = WalletStorage::open(&dir)?;
            storage.unlock(&passphrase)?;
            storage.flush()?;
            drop(storage);

            let dst = expand_dir(&output);
            if is_inside(&dst, &dir)? {
                return Err(anyhow!(
                    "Backup destination {} is inside the wallet directory; choose another path",
                    dst.display()
                ));
            }
            copy_dir_secure(&dir, &dst)?;
            println!("Encrypted wallet backed up cleanly:");
            println!("  Source      : {}", dir.display());
            println!("  Destination : {}", dst.display());
        }
        Commands::Decode { target } => {
            let desc = if let Ok((hrp, d)) = OutputDescriptor::from_bech32m(&target) {
                println!("Format  : Bech32m (HRP: {})", hrp);
                d
            } else {
                let raw = hex::decode(target.trim_start_matches("0x"))
                    .context("Target is neither a valid Bech32m address nor hex script_pubkey")?;
                println!("Format  : Raw script_pubkey ({} bytes)", raw.len());
                OutputDescriptor::from_script_pubkey(&raw)
                    .map_err(|e| anyhow!("Failed to decode OutputDescriptor: {}", e))?
            };
            println!("Version : v{}", desc.version.to_byte());
            if desc.version == WitnessVersion::V4Htlc {
                if let Some(delay) = desc.htlc_refund_delay_blocks() {
                    println!("Delay   : {} blocks (v4 SHA-256 HTLC)", delay);
                }
                if let Some(commit) = desc.htlc_commitment_bytes() {
                    println!("Commit  : {}", hex::encode(commit));
                }
            }
            println!("Detail  : {:?}", desc);
            println!("Script  : {}", hex::encode(desc.to_script_pubkey()));
        }
        Commands::ReleaseKeygen { out_dir } => {
            let out_path = expand_dir(&out_dir);
            let generated =
                wallet::quantum_wallet::release_signing::generate_release_keypair(&out_path)?;
            println!("Generated offline NIST FIPS 204 ML-DSA-87 release signing keypair");
            println!(
                "  Secret key (0600, KEEP OFFLINE): {}",
                generated.secret_path.display()
            );
            println!(
                "  Public key (publish/pin)       : {}",
                generated.public_path.display()
            );
            println!("  SHA3-512 Key Fingerprint       : {}", generated.fingerprint);
        }
        Commands::ReleaseSign {
            key,
            file,
            tag,
            out,
        } => {
            let key_path = expand_dir(&key);
            let file_path = expand_dir(&file);
            let out_path = match out {
                Some(p) => expand_dir(&p),
                None => PathBuf::from(format!("{}.mldsa87.sig", file_path.display())),
            };
            let envelope = wallet::quantum_wallet::release_signing::sign_release_artifact(
                &key_path,
                &file_path,
                &tag,
            )?;
            let serialized = serde_json::to_string_pretty(&envelope)?;
            std::fs::write(&out_path, format!("{}\n", serialized))
                .with_context(|| format!("Failed to write signature {}", out_path.display()))?;
            println!("Signed release artifact with NIST FIPS 204 ML-DSA-87");
            println!("  Tag              : {}", envelope.tag);
            println!("  Artifact         : {}", file_path.display());
            println!("  Artifact SHA-256 : {}", envelope.artifact_sha256);
            println!("  Key Fingerprint  : {}", envelope.pubkey_fingerprint);
            println!("  Signature File   : {}", out_path.display());
        }
        Commands::ReleaseVerify {
            pubkey,
            file,
            sig,
            tag,
        } => {
            let pubkey_path = expand_dir(&pubkey);
            let file_path = expand_dir(&file);
            let sig_path = expand_dir(&sig);
            let verified = wallet::quantum_wallet::release_signing::verify_release_artifact(
                &pubkey_path,
                &file_path,
                &sig_path,
                &tag,
            )?;
            println!("Verified OK (NIST FIPS 204 ML-DSA-87)");
            println!("  Tag              : {}", verified.tag);
            println!("  Artifact         : {}", verified.artifact_name);
            println!("  Artifact SHA-256 : {}", verified.artifact_sha256);
            println!("  Key Fingerprint  : {}", verified.pubkey_fingerprint);
        }
    }

    Ok(())
}

fn parse_32_hex(label: &str, value: &str) -> Result<[u8; 32]> {
    let bytes = hex::decode(value.trim().trim_start_matches("0x"))
        .with_context(|| format!("Invalid hex for --{}", label))?;
    if bytes.len() != 32 {
        return Err(anyhow!(
            "--{} must be exactly 32 bytes (64 hex chars), got {} bytes",
            label,
            bytes.len()
        ));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

fn pubkey_hash_from_address(addr: &str) -> Result<[u8; 32]> {
    let (_, desc) = OutputDescriptor::from_bech32m(addr)
        .map_err(|e| anyhow!("Invalid Supernova address '{}': {}", addr, e))?;
    match desc.version {
        WitnessVersion::V0MlDsa65
        | WitnessVersion::V1MlDsa87
        | WitnessVersion::V2SlhDsa256sVault => {
            if desc.program.len() != 32 {
                return Err(anyhow!("Address '{}' has non-32-byte key hash", addr));
            }
            let mut out = [0u8; 32];
            out.copy_from_slice(&desc.program);
            Ok(out)
        }
        other => Err(anyhow!(
            "HTLC party address '{}' must be a standard v0/v1/v2 key address, got {:?}",
            addr,
            other
        )),
    }
}

fn resolve_htlc_party(
    storage: &WalletStorage,
    keystore: &Keystore,
    network: NetworkArg,
    address_opt: Option<String>,
    hash_opt: Option<String>,
    auto_label: &str,
) -> Result<([u8; 32], Option<String>)> {
    match (address_opt, hash_opt) {
        (Some(_), Some(_)) => Err(anyhow!(
            "Specify either an address or a pubkey-hash for {}, not both",
            auto_label
        )),
        (None, Some(h)) => Ok((parse_32_hex("pubkey-hash", &h)?, None)),
        (Some(addr), None) => {
            let pk_hash = pubkey_hash_from_address(&addr)?;
            let owned = storage.load_keypair(&addr).is_ok();
            Ok((pk_hash, if owned { Some(addr) } else { None }))
        }
        (None, None) => {
            let addr = keystore.derive_next_address_for_hrp(
                KeyScheme::MlDsa87,
                Some(auto_label.to_string()),
                network.hrp(),
            )?;
            let kp = keystore.get_keypair(&addr.to_string())?;
            let (mnemonic, _) = storage
                .load_hd_mnemonic()?
                .ok_or_else(|| anyhow!("Missing HD mnemonic"))?;
            storage.store_keypair(&addr.to_string(), &kp)?;
            storage.store_hd_mnemonic(&mnemonic, keystore.next_hd_index())?;
            Ok((*addr.pubkey_hash(), Some(addr.to_string())))
        }
    }
}

fn fetch_verified_htlc_coins(
    rpc_url: &str,
    api_key: Option<&str>,
    htlc_addr: &str,
    expected_script: &[u8],
) -> Result<Vec<HtlcCoin>> {
    let utxos = fetch_live_utxos(rpc_url, api_key, &[htlc_addr.to_string()])?;
    if utxos.is_empty() {
        return Err(anyhow!(
            "No live unspent UTXOs found for v4 HTLC {}",
            htlc_addr
        ));
    }
    let mut coins = Vec::with_capacity(utxos.len());
    for u in &utxos {
        let (txid, verified) = verify_coin(rpc_url, api_key, u)?;
        if verified.output.script_pubkey() != expected_script {
            return Err(anyhow!("{}:{} does not belong to this v4 HTLC", u.txid, u.vout));
        }
        if verified.is_coinbase && u.confirmations < COINBASE_MATURITY {
            return Err(anyhow!(
                "HTLC coin {}:{} is an immature coinbase output ({}/{} confirmations)",
                u.txid,
                u.vout,
                u.confirmations,
                COINBASE_MATURITY
            ));
        }
        coins.push(HtlcCoin {
            txid,
            vout: u.vout,
            value: verified.output.value(),
            confirm_height: u.height,
        });
    }
    Ok(coins)
}
