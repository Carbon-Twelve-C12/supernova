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
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use supernova_core::types::transaction::{
    SignatureSchemeType, Transaction, TransactionInput, TransactionOutput,
};
use supernova_core::types::witness_program::{
    vault_hot_sighash, vault_recovery_sighash, OutputDescriptor, VaultSpendPath, VaultSpendWitness,
};
use wallet::quantum_wallet::storage::RecoveryVaultRecord;
use wallet::quantum_wallet::{
    Address, BuilderConfig, KeyScheme, Keystore, TransactionBuilder, Utxo, WalletStorage,
};

const ATTO_PER_SNV: u64 = 100_000_000;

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
    #[arg(long, env = "SUPERNOVA_WALLET_PASSPHRASE")]
    passphrase: Option<String>,

    /// Supernova node JSON-RPC endpoint URL (or set SUPERNOVA_RPC_URL)
    #[arg(long, env = "SUPERNOVA_RPC_URL", default_value = "http://127.0.0.1:8332")]
    rpc_url: String,

    /// Supernova node Bearer API key (or set SUPERNOVA_API_KEY)
    #[arg(long, env = "SUPERNOVA_API_KEY")]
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
        /// 12- or 24-word English BIP39 mnemonic phrase
        #[arg(long)]
        mnemonic: String,

        /// Optional BIP39 passphrase (encrypted and persisted cleanly inside the wallet)
        #[arg(long, default_value = "")]
        bip39_passphrase: String,

        /// Number of sequential addresses to derive immediately upon restore
        #[arg(long, default_value_t = 3)]
        count: u32,

        /// Signature scheme to derive
        #[arg(long, value_enum, default_value = "mldsa87")]
        scheme: SchemeArg,
    },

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

    /// Create an encrypted filesystem backup copy of the wallet directory (`0700`/`0600`)
    Backup {
        /// Destination backup directory path (must not already exist)
        #[arg(long)]
        output: String,
    },

    /// Decode any Supernova Bech32m address or hex script_pubkey (v0-v3 & reserved soft-forks)
    Decode {
        /// Bech32m address (`nova1...` / `tnova1...`) or hex-encoded script_pubkey
        target: String,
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

fn rpc_call(rpc_url: &str, api_key: Option<&str>, method: &str, params: Value) -> Result<Value> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("Failed to initialize HTTP RPC client")?;

    let mut req = client.post(rpc_url).json(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    }));
    if let Some(key) = api_key {
        if !key.trim().is_empty() {
            req = req.header("Authorization", format!("Bearer {}", key.trim()));
        }
    }

    let resp = req
        .send()
        .with_context(|| format!("Failed to reach Supernova RPC at {}", rpc_url))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .with_context(|| format!("Non-JSON response from {} (HTTP {})", rpc_url, status))?;
    if let Some(err) = body.get("error").filter(|v| !v.is_null()) {
        return Err(anyhow!("RPC '{}' error: {}", method, err));
    }
    body.get("result")
        .cloned()
        .ok_or_else(|| anyhow!("RPC '{}' returned no result (HTTP {})", method, status))
}

fn fetch_live_utxos(rpc_url: &str, api_key: Option<&str>, addresses: &[String]) -> Result<Vec<RpcUtxo>> {
    if addresses.is_empty() {
        return Ok(Vec::new());
    }
    let mut all = Vec::new();
    for chunk in addresses.chunks(128) {
        let val = rpc_call(rpc_url, api_key, "getaddressutxos", json!([chunk]))?;
        let batch: Vec<RpcUtxo> =
            serde_json::from_value(val).context("Failed to parse getaddressutxos response")?;
        all.extend(batch);
    }
    Ok(all)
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
        if let Ok(kp) = storage.load_keypair(&addr) {
            let _ = keystore.load_keypair(addr, kp);
        }
    }

    Ok((storage, keystore, network))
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

    let expected_prefix = format!("{}1", network.hrp());
    if !to_addr.to_ascii_lowercase().starts_with(&expected_prefix) {
        return Err(anyhow!(
            "Destination '{}' does not match wallet network HRP '{}1...'",
            to_addr,
            network.hrp()
        ));
    }
    let dest_script = OutputDescriptor::from_bech32m(to_addr)
        .map(|(_, d)| d.to_script_pubkey())
        .or_else(|_| Address::from_str(to_addr).map(|a| a.to_script_pubkey()))
        .map_err(|e| anyhow!("Invalid destination address '{}': {}", to_addr, e))?;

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

    let mut spendable_utxos = Vec::new();
    for u in vault_utxos {
        if !is_recovery_sweep {
            let unlock_height = u.height.saturating_add(u64::from(vault.delay_blocks));
            if tip_height < unlock_height {
                return Err(anyhow!(
                    "Vault UTXO {}:{} is timelocked until height {} (current tip is {}; {} blocks remaining). Use `recovery-sweep` for 0-delay emergency sweep.",
                    u.txid,
                    u.vout,
                    unlock_height,
                    tip_height,
                    unlock_height.saturating_sub(tip_height)
                ));
            }
        }
        spendable_utxos.push(u);
    }

    let total_in: u64 = spendable_utxos
        .iter()
        .try_fold(0u64, |acc, u| acc.checked_add(u.value))
        .ok_or_else(|| anyhow!("Vault input sum overflow"))?;

    let signing_scheme = if is_recovery_sweep {
        rec_kp.scheme
    } else {
        hot_kp.scheme
    };
    let est_vbytes =
        TransactionBuilder::estimate_transaction_vbytes_for_scheme(spendable_utxos.len(), 1, signing_scheme);
    let fee = (est_vbytes as u64).saturating_mul(fee_rate).max(10_000);
    if total_in <= fee + 546 {
        return Err(anyhow!(
            "Vault balance ({:.8} SNV) is too small to cover fee ({:.8} SNV) + dust",
            total_in as f64 / ATTO_PER_SNV as f64,
            fee as f64 / ATTO_PER_SNV as f64
        ));
    }
    let send_value = total_in - fee;

    let mut tx_inputs = Vec::with_capacity(spendable_utxos.len());
    for u in &spendable_utxos {
        let txid_bytes = hex::decode(&u.txid).context("Invalid UTXO txid hex")?;
        if txid_bytes.len() != 32 {
            return Err(anyhow!("Invalid UTXO txid length"));
        }
        let mut txid = [0u8; 32];
        txid.copy_from_slice(&txid_bytes);
        tx_inputs.push(TransactionInput::new(txid, u.vout, vec![], 0xffff_ffff));
    }
    let tx_outputs = vec![TransactionOutput::new(send_value, dest_script)];
    let mut tx = Transaction::new(2, tx_inputs, tx_outputs, 0);
    let tx_sighash = tx.signature_hash();

    let (signer_kp, signer_scheme, signer_level, msg_hash) = if is_recovery_sweep {
        (
            &rec_kp,
            SignatureSchemeType::SlhDsaVault,
            5u8,
            vault_recovery_sighash(&tx_sighash),
        )
    } else {
        (
            &hot_kp,
            SignatureSchemeType::Dilithium,
            5u8,
            vault_hot_sighash(&tx_sighash),
        )
    };

    let signature = signer_kp
        .sign(&msg_hash)
        .map_err(|e| anyhow!("Failed to sign v3 vault spend: {}", e))?;

    for (idx, u) in spendable_utxos.iter().enumerate() {
        let path = if is_recovery_sweep {
            VaultSpendPath::RecoverySweep
        } else {
            VaultSpendPath::HotTimelockedSpend {
                utxo_confirm_height: u.height,
            }
        };
        let witness = VaultSpendWitness {
            path,
            hot_pubkey: hot_kp.public_key.clone(),
            recovery_pubkey: rec_kp.public_key.clone(),
            signer_scheme,
            signer_security_level: signer_level,
            signature: signature.clone(),
        };
        let encoded = witness
            .encode()
            .map_err(|e| anyhow!("Failed to encode VaultSpendWitness: {}", e))?;
        if let Some(inp) = tx.inputs_mut().get_mut(idx) {
            inp.set_witness(vec![encoded]);
        }
    }

    let raw_hex = hex::encode(bincode::serialize(&tx).context("Failed to serialize vault tx")?);
    let broadcast_res = rpc_call(rpc_url, api_key, "sendrawtransaction", json!([raw_hex]))?;
    let txid = broadcast_res
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| hex::encode(tx.hash()));

    println!(
        "{} broadcast successfully!",
        if is_recovery_sweep {
            "v3 RecoverySweep (0-delay SLH-DSA-256s)"
        } else {
            "v3 HotTimelockedSpend (ML-DSA-87)"
        }
    );
    println!("  TxID        : {}", txid);
    println!("  Vault       : {}", vault.vault_address);
    println!("  Destination : {}", to_addr);
    println!("  Amount      : {:.8} SNV", send_value as f64 / ATTO_PER_SNV as f64);
    println!("  Fee         : {:.8} SNV", fee as f64 / ATTO_PER_SNV as f64);
    println!("  Inputs      : {}", spendable_utxos.len());
    Ok(())
}

fn main() -> Result<()> {
    env_logger::init();
    let cli = Cli::parse();
    let dir = expand_dir(&cli.wallet_dir);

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
        } => {
            let passphrase = require_passphrase(cli.passphrase)?;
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

            let key_scheme: KeyScheme = scheme.into();
            let mut derived = Vec::new();
            for i in 0..count {
                let addr = keystore.derive_next_address_for_hrp(
                    key_scheme,
                    Some(format!("restored-{}", i)),
                    cli.network.hrp(),
                )?;
                let kp = keystore.get_keypair(&addr.to_string())?;
                storage.store_keypair(&addr.to_string(), &kp)?;
                derived.push(addr.to_string());
            }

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
            storage.store_hd_bip39_passphrase(&bip39_passphrase)?;

            println!(
                "Restored {} deterministic {:?} address(es) into {}",
                derived.len(),
                key_scheme,
                dir.display()
            );
            for (idx, addr) in derived.iter().enumerate() {
                println!("  [{}] {}", idx, addr);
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
            let hot_kp = keystore.get_keypair(&hot_addr.to_string())?;

            let rec_addr = keystore.derive_next_address_for_hrp(
                KeyScheme::SlhDsa256sColdVault,
                Some(format!("{}-recovery", label)),
                network.hrp(),
            )?;
            let rec_kp = keystore.get_keypair(&rec_addr.to_string())?;

            let vault_desc = OutputDescriptor::p2pq_recovery_vault(
                delay_blocks,
                &hot_kp.public_key,
                &rec_kp.public_key,
            )
            .map_err(|e| anyhow!("Failed to construct v3 Recovery Vault descriptor: {}", e))?;
            let vault_bech32 = vault_desc
                .to_bech32m(network.hrp())
                .map_err(|e| anyhow!("Failed to encode v3 Recovery Vault address: {}", e))?;
            let script_hex = hex::encode(vault_desc.to_script_pubkey());

            let (mnemonic, _) = storage
                .load_hd_mnemonic()?
                .ok_or_else(|| anyhow!("Missing HD mnemonic"))?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            storage.store_keypair(&hot_addr.to_string(), &hot_kp)?;
            storage.store_keypair(&rec_addr.to_string(), &rec_kp)?;
            storage.store_recovery_vault(&RecoveryVaultRecord {
                vault_address: vault_bech32.clone(),
                script_pubkey_hex: script_hex.clone(),
                delay_blocks,
                hot_address: hot_addr.to_string(),
                recovery_address: rec_addr.to_string(),
                label: label.clone(),
                created_at: now,
            })?;
            storage.store_hd_mnemonic(&mnemonic, keystore.next_hd_index())?;

            println!("Created v3 Timelocked Recovery Vault");
            println!("  Vault Address  : {}", vault_bech32);
            println!("  ScriptPubKey   : {}", script_hex);
            println!("  Delay Blocks   : {}", delay_blocks);
            println!("  Hot Key (v1)   : {} (index #{})", hot_addr, hot_kp.hd_index.unwrap_or(0));
            println!(
                "  Recovery (v2)  : {} (index #{}, 0-delay emergency sweep)",
                rec_addr,
                rec_kp.hd_index.unwrap_or(0)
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

            let expected_prefix = format!("{}1", network.hrp());
            if !to.to_ascii_lowercase().starts_with(&expected_prefix) {
                return Err(anyhow!(
                    "Recipient '{}' does not match wallet network HRP '{}1...'",
                    to,
                    network.hrp()
                ));
            }
            let recipient_addr = Address::from_str(&to)
                .map_err(|e| anyhow!("Invalid recipient address '{}': {}", to, e))?;

            let wallet_addrs = storage.list_addresses()?;
            if wallet_addrs.is_empty() {
                return Err(anyhow!("Wallet has no addresses; run `init` or `new-address`"));
            }
            let live_utxos = fetch_live_utxos(&cli.rpc_url, cli.api_key.as_deref(), &wallet_addrs)?;
            let mut spendable: Vec<Utxo> = Vec::new();
            for u in live_utxos {
                if u.confirmations < min_conf {
                    continue;
                }
                let txid_bytes = hex::decode(&u.txid).context("Invalid UTXO txid hex")?;
                if txid_bytes.len() != 32 {
                    continue;
                }
                let mut txid = [0u8; 32];
                txid.copy_from_slice(&txid_bytes);
                let spk = hex::decode(&u.script_pubkey).unwrap_or_default();
                spendable.push(Utxo {
                    txid,
                    vout: u.vout,
                    address: u.address,
                    value: u.value,
                    script_pubkey: spk,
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

            let change_addr_str = wallet_addrs
                .first()
                .cloned()
                .ok_or_else(|| anyhow!("No change address available"))?;
            let change_addr = Address::from_str(&change_addr_str)
                .map_err(|e| anyhow!("Invalid change address: {}", e))?;

            let cfg = BuilderConfig {
                fee_rate,
                ..BuilderConfig::default()
            };
            let mut builder = TransactionBuilder::new(Arc::new(keystore), cfg);
            builder.add_output(recipient_addr, amount_base)?;
            builder.set_change_address(change_addr);
            builder.select_coins(&spendable)?;
            let signed_tx = builder.build_and_sign()?;

            let raw_hex =
                hex::encode(bincode::serialize(&signed_tx).context("Failed to serialize tx")?);
            let res = rpc_call(&cli.rpc_url, cli.api_key.as_deref(), "sendrawtransaction", json!([raw_hex]))?;
            let txid = res
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| hex::encode(signed_tx.hash()));

            println!("Transaction broadcast successfully!");
            println!("  TxID      : {}", txid);
            println!("  Recipient : {}", to);
            println!("  Amount    : {:.8} SNV", amount_base as f64 / ATTO_PER_SNV as f64);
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
        Commands::Backup { output } => {
            let passphrase = require_passphrase(cli.passphrase)?;
            let mut storage = WalletStorage::open(&dir)?;
            storage.unlock(&passphrase)?;
            storage.flush()?;
            drop(storage);

            let dst = expand_dir(&output);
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
            println!("Detail  : {:?}", desc);
            println!("Script  : {}", hex::encode(desc.to_script_pubkey()));
        }
    }

    Ok(())
}
