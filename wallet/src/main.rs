//! Supernova Post-Quantum HD Wallet CLI
//!
//! Uses finalized NIST FIPS 204 ML-DSA (65/87) and NIST FIPS 205 SLH-DSA-SHAKE-256s
//! with deterministic 24-word BIP39 HD derivation and Argon2id (64 MiB) + AES-256-GCM
//! encrypted sled persistence (`wallet::quantum_wallet`).

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
use supernova_core::types::witness_program::OutputDescriptor;
use wallet::quantum_wallet::{KeyScheme, Keystore, WalletStorage};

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
    name = "wallet",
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

        /// Optional BIP39 passphrase (empty by default)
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

    /// List all stored post-quantum addresses in this encrypted wallet
    List,

    /// Decode any Supernova Bech32m address or hex script_pubkey (v0-v3 & reserved soft-forks)
    Decode {
        /// Bech32m address (`nova1...` / `tnova1...`) or hex-encoded script_pubkey
        target: String,
    },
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

fn open_hd_wallet(
    dir: &PathBuf,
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
            anyhow!("Wallet directory has no BIP39 HD seed; run `wallet init` or `wallet restore` first")
        })?;
    let mut keystore = Keystore::new();
    keystore
        .initialize_from_mnemonic(passphrase, &mnemonic, "")
        .context("Failed to rehydrate PQ HD keystore from persisted mnemonic")?;
    keystore.set_next_hd_index(next_idx);
    Ok((storage, keystore, network))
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

            let (mnemonic, _) = storage
                .load_hd_mnemonic()?
                .ok_or_else(|| anyhow!("Missing HD mnemonic"))?;
            storage.store_keypair(&hot_addr.to_string(), &hot_kp)?;
            storage.store_keypair(&rec_addr.to_string(), &rec_kp)?;
            storage.store_hd_mnemonic(&mnemonic, keystore.next_hd_index())?;

            println!("Created v3 Timelocked Recovery Vault");
            println!("  Vault Address  : {}", vault_bech32);
            println!("  ScriptPubKey   : {}", hex::encode(vault_desc.to_script_pubkey()));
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
