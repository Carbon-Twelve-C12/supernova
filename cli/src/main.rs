// supernova CLI Client
// This binary provides a command-line interface for interacting with the supernova blockchain

mod commands;
mod config;
mod rpc;
mod wallet;

use anyhow::Result;
use clap::{Parser, Subcommand};
use colored::*;
use env_logger::Env;
use serde_json::json;

fn print_banner() {
    let banner = r#"
    ╔═══════════════════════════════════════════════════════════════╗
    ║                                                               ║
    ║   ███████╗██╗   ██╗██████╗ ███████╗██████╗ ███╗   ██╗ ██████╗██╗   ██╗ █████╗  ║
    ║   ██╔════╝██║   ██║██╔══██╗██╔════╝██╔══██╗████╗  ██║██╔═══██╗██║   ██║██╔══██╗ ║
    ║   ███████╗██║   ██║██████╔╝█████╗  ██████╔╝██╔██╗ ██║██║   ██║██║   ██║███████║ ║
    ║   ╚════██║██║   ██║██╔═══╝ ██╔══╝  ██╔══██╗██║╚██╗██║██║   ██║╚██╗ ██╔╝██╔══██║ ║
    ║   ███████║╚██████╔╝██║     ███████╗██║  ██║██║ ╚████║╚██████╔╝ ╚████╔╝ ██║  ██║ ║
    ║   ╚══════╝ ╚═════╝ ╚═╝     ╚══════╝╚═╝  ╚═╝╚═╝  ╚═══╝ ╚═════╝   ╚═══╝  ╚═╝  ╚═╝ ║
    ║                                                               ║
    ║             🌍 Carbon-Negative Blockchain 🌍                  ║
    ║             ⚡ Quantum-Resistant Security ⚡                  ║
    ║             🚀 Lightning-Fast Transactions 🚀                 ║
    ║                                                               ║
    ╚═══════════════════════════════════════════════════════════════╝
    "#;

    println!("{}", banner.bright_cyan().bold());
    println!(
        "{}",
        "    CLI v1.0.0 - Command-line interface for the Supernova blockchain".bright_white()
    );
    println!();
}

#[derive(Parser)]
#[command(name = "supernova-cli")]
#[command(about = "Supernova blockchain CLI", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    #[arg(short, long, default_value = "http://localhost:8332")]
    rpc_url: String,

    #[arg(short = 'u', long)]
    rpc_user: Option<String>,

    #[arg(short = 'p', long)]
    rpc_password: Option<String>,

    /// Bearer API key for authenticated JSON-RPC (required on mainnet)
    #[arg(long, env = "SUPERNOVA_API_KEY", hide_env_values = true)]
    api_key: Option<String>,

    #[arg(short, long)]
    debug: bool,

    #[arg(short, long)]
    network: Option<String>,

    #[arg(short, long)]
    format: Option<String>,

    #[arg(long)]
    no_banner: bool,
}

#[derive(Subcommand)]
enum Commands {
    /// Get blockchain information
    GetBlockchainInfo,

    /// Get network information
    GetNetworkInfo,

    /// Get mining information
    GetMiningInfo,

    /// Get peer information
    GetPeerInfo,

    /// Get block by height
    GetBlock {
        #[arg(value_name = "HEIGHT")]
        height: u64,
    },

    /// Get transaction by ID
    GetTransaction {
        #[arg(value_name = "TXID")]
        txid: String,
    },

    /// Generate new address
    GetNewAddress,

    /// Get wallet balance
    GetBalance,

    /// Send transaction
    SendToAddress {
        #[arg(value_name = "ADDRESS")]
        address: String,

        #[arg(value_name = "AMOUNT")]
        amount: f64,
    },

    /// Create a v2 SLH-DSA-SHAKE-256s Cold Vault address (zero lattice assumptions)
    CreateColdVault {
        #[arg(long)]
        label: Option<String>,
    },

    /// Create a v3 Timelocked Recovery Vault (ML-DSA-87 hot + 0-delay SLH-DSA-256s recovery)
    CreateRecoveryVault {
        #[arg(value_name = "DELAY_BLOCKS", default_value_t = 576)]
        delay_blocks: u32,

        #[arg(long)]
        label: Option<String>,
    },

    /// Decode any Supernova Bech32m address or hex script_pubkey (v0-v3)
    DecodeDescriptor {
        #[arg(value_name = "ADDRESS_OR_SCRIPT_HEX")]
        target: String,
    },

    /// Rescan canonical blockchain for wallet UTXOs
    RescanWallet,

    /// Atomic swap operations
    #[command(subcommand)]
    Swap(commands::swap::SwapCommand),
}

#[derive(Subcommand)]
enum BlockchainCommands {
    /// Show blockchain status
    Status,
    /// List connected peers
    Peers,
    /// Show mempool information
    Mempool,
    /// Show environmental metrics
    Environmental,
}

#[derive(Subcommand)]
enum WalletCommands {
    /// Create a new wallet
    Create {
        /// Wallet name
        name: Option<String>,
    },
    /// Import wallet from mnemonic
    Import {
        /// Wallet name
        name: Option<String>,
    },
    /// List all wallets
    List,
    /// Check balance
    Balance {
        /// Address to check
        address: Option<String>,
    },
    /// Generate new address
    NewAddress {
        /// Wallet name
        wallet: Option<String>,
    },
    /// Export private keys (dangerous!)
    Export {
        /// Wallet name
        wallet: String,
    },
}

#[derive(Subcommand)]
enum TransactionCommands {
    /// Send SNV
    Send {
        /// Recipient address
        to: String,
        /// Amount to send
        amount: f64,
    },
    /// Get transaction details
    Get {
        /// Transaction ID
        txid: String,
    },
    /// Show transaction history
    History {
        /// Address to check
        address: Option<String>,
    },
}

#[derive(Subcommand)]
enum MiningCommands {
    /// Show mining status
    Status,
    /// Start mining
    Start {
        /// Number of threads
        #[arg(short, long)]
        threads: Option<u32>,
    },
    /// Stop mining
    Stop,
    /// Run mining benchmark
    Benchmark,
}

#[derive(Subcommand)]
enum ConfigCommands {
    /// Show current configuration
    Show,
    /// Set configuration value
    Set {
        /// Configuration key
        key: String,
        /// Configuration value
        value: String,
    },
    /// Reset to defaults
    Reset,
    /// Interactive configuration
    Interactive,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // Display banner unless in JSON mode or explicitly disabled
    if !cli.no_banner && cli.format.as_deref() != Some("json") {
        print_banner();
    }

    // Initialize logger
    // SECURITY: Debug mode is off by default. When enabled, verbose logging
    // may include sensitive information. Only use for development/troubleshooting.
    let env = if cli.debug {
        #[cfg(not(debug_assertions))]
        eprintln!(
            "{} Debug mode enabled. Verbose logging may include sensitive information.",
            "⚠".yellow().bold()
        );
        Env::default().default_filter_or("debug")
    } else {
        Env::default().default_filter_or("info")
    };
    env_logger::init_from_env(env);

    // Load configuration
    let mut config = config::Config::load()?;

    // Override with CLI arguments
    config.rpc_url = cli.rpc_url;
    if let Some(network) = cli.network {
        config.network = network;
    }
    if let Some(format) = cli.format {
        config.output_format = match format.to_lowercase().as_str() {
            "json" => config::OutputFormat::Json,
            "table" => config::OutputFormat::Table,
            "text" => config::OutputFormat::Text,
            _ => {
                eprintln!(
                    "{} Invalid format: {}. Using default.",
                    "✗".red().bold(),
                    format
                );
                config.output_format
            }
        };
    }
    if cli.debug {
        config.debug = true;
    }

    // Wire all commands to live node JSON-RPC via RpcClient with Bearer API key support
    let rpc_client = rpc::RpcClient::new_with_auth(
        config.rpc_url.clone(),
        config.timeout,
        cli.api_key.or(cli.rpc_password),
    )?;

    let result: serde_json::Value = match cli.command {
        Commands::GetBlockchainInfo => rpc_client.call("getblockchaininfo", json!([])).await?,
        Commands::GetNetworkInfo => rpc_client.call("getnetworkinfo", json!([])).await?,
        Commands::GetMiningInfo => rpc_client.call("getmininginfo", json!([])).await?,
        Commands::GetPeerInfo => rpc_client.call("getpeerinfo", json!([])).await?,
        Commands::GetBlock { height } => {
            let block_hash: String = rpc_client.call("getblockhash", json!([height])).await?;
            rpc_client.call("getblock", json!([block_hash, 1])).await?
        }
        Commands::GetTransaction { txid } => {
            rpc_client
                .call("getrawtransaction", json!([txid, true]))
                .await?
        }
        Commands::GetNewAddress => rpc_client.call("getnewaddress", json!([])).await?,
        Commands::GetBalance => rpc_client.call("getbalance", json!([])).await?,
        Commands::SendToAddress { address, amount } => {
            if !amount.is_finite() || amount <= 0.0 || amount > 42_000_000.0 {
                return Err("Amount must be a finite positive value within the 42M SNV cap".into());
            }
            rpc_client
                .call("sendtoaddress", json!([address, amount]))
                .await?
        }
        Commands::CreateColdVault { label } => {
            rpc_client
                .call("createcoldvault", json!([label]))
                .await?
        }
        Commands::CreateRecoveryVault {
            delay_blocks,
            label,
        } => {
            rpc_client
                .call("createrecoveryvault", json!([delay_blocks, label]))
                .await?
        }
        Commands::DecodeDescriptor { target } => {
            rpc_client
                .call("decodeoutputdescriptor", json!([target]))
                .await?
        }
        Commands::RescanWallet => rpc_client.call("rescanwallet", json!([])).await?,
        Commands::Swap(cmd) => {
            commands::swap::execute(commands::swap::SwapCmd { command: cmd }, &config).await?;
            return Ok(());
        }
    };

    println!("{}", serde_json::to_string_pretty(&result)?);

    Ok(())
}
