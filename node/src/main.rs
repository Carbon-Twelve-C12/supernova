// Supernova Node Binary
// Main entry point for the Supernova blockchain node

// Enforce panic-free code in production
#![warn(clippy::unwrap_used)]
#![warn(clippy::expect_used)]
#![warn(clippy::panic)]
#![warn(clippy::unimplemented)]
#![warn(clippy::todo)]
#![warn(clippy::unreachable)]
#![warn(clippy::indexing_slicing)]

use clap::{Parser, Subcommand};
use node::config::NodeConfig;
use node::Node;
use node::shutdown::{ShutdownCoordinator, ShutdownConfig, ShutdownSignal, register_signal_handlers};
use std::sync::Arc;
use tokio::signal;
use tracing::{error, info, warn};

/// Command-line arguments
#[derive(Parser, Debug)]
#[command(author, version, about = "Supernova blockchain node", long_about = None)]
struct Args {
    /// Start with animation
    #[arg(long)]
    with_animation: bool,

    /// Configuration file path. When omitted, searches the legacy default
    /// locations (`./config.toml`, `./config/node.toml`, `.supernova/node.toml`)
    /// and auto-creates `./config.toml` if none are present. When supplied,
    /// the named file is required — passing a missing path errors out instead
    /// of silently falling back to a search.
    #[arg(short, long)]
    config: Option<String>,

    /// Enable debug logging
    #[arg(short, long)]
    debug: bool,

    /// Subcommand to run
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Generate a secure API key for authentication
    GenerateApiKey {
        /// Number of bytes for the key (default: 32)
        #[arg(short, long, default_value = "32")]
        bytes: usize,
    },
}

/// Generate a cryptographically secure API key
fn generate_api_key(bytes: usize) {
    use rand::RngCore;

    // Validate byte count
    if bytes < 16 {
        eprintln!("Error: API key must be at least 16 bytes (128 bits) for security");
        std::process::exit(1);
    }
    if bytes > 64 {
        eprintln!("Error: API key cannot exceed 64 bytes");
        std::process::exit(1);
    }

    // Generate random bytes
    let mut key_bytes = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut key_bytes);

    // Encode as hex (more portable than base64 for config files)
    let api_key = hex::encode(&key_bytes);

    println!("Generated secure API key ({} bytes / {} bits):", bytes, bytes * 8);
    println!();
    println!("  {}", api_key);
    println!();
    println!("Add this to your config.toml:");
    println!();
    println!("  [api]");
    println!("  enable_auth = true");
    println!("  api_keys = [\"{}\"]", api_key);
    println!();
    println!("IMPORTANT: Keep this key secure and never commit it to version control.");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Parse command-line arguments
    let args = Args::parse();

    // Handle subcommands that don't require full node startup
    if let Some(command) = &args.command {
        match command {
            Commands::GenerateApiKey { bytes } => {
                generate_api_key(*bytes);
                return Ok(());
            }
        }
    }

    // Initialize logging
    use tracing_subscriber::EnvFilter;
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| {
            // Fall back to default if RUST_LOG not set
            let log_level = if args.debug { "debug" } else { "info" };
            EnvFilter::new(log_level)
        });
    
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    // Show animation if requested
    if args.with_animation {
        if let Err(e) = supernova_core::util::ascii_art::testnet_startup_animation() {
            eprintln!("Failed to display startup animation: {}", e);
        }
    }

    // Load configuration. `args.config` is what the operator passed via
    // `-c`/`--config`; `None` triggers the legacy multi-path search.
    let config = NodeConfig::load(args.config.as_deref()).unwrap_or_else(|e| {
        eprintln!("Failed to load configuration: {}", e);
        std::process::exit(1);
    });

    // Validate early, fail fast (also runs during load, but keep explicit here for clarity)
    if let Err(e) = config.validate() {
        eprintln!("Configuration error: {e}");
        std::process::exit(1);
    }

    // Install the Prometheus metrics recorder and scrape endpoint when the
    // operator has enabled metrics. Without this, every counter!/gauge!/
    // histogram! call across the node routes to the metrics crate's no-op
    // default recorder and nothing is recorded or exported.
    // SECURITY (W2-08): Bind to loopback (127.0.0.1) by default so unauthenticated
    // node telemetry is never exposed to the public internet. Operators scraping
    // remotely should proxy or tunnel to localhost.
    if config.node.metrics_enabled {
        let metrics_addr = std::net::SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            config.node.metrics_port,
        );
        match node::metrics::init_metrics_with_endpoint(metrics_addr) {
            Ok(()) => info!("Prometheus metrics endpoint listening on {}", metrics_addr),
            Err(e) => error!("Failed to start Prometheus metrics endpoint: {}", e),
        }
    } else {
        info!("Metrics disabled (node.metrics_enabled = false)");
    }

    // Check if this is a testnet deployment
    let is_testnet =
        config.node.network_name.to_lowercase().contains("test") || config.testnet.enabled;

    // Display logo and info
    if is_testnet {
        info!("Starting Supernova Testnet node...");
        if !args.with_animation {
            if let Err(e) = supernova_core::util::ascii_art::display_logo() {
                eprintln!("Failed to display logo: {}", e);
            }
        }
        info!("Network: {}", config.node.network_name);
        info!("Chain ID: {}", config.node.chain_id);
        if config.testnet.enable_faucet {
            info!(
                "Faucet: Enabled (amount: {} NOVA)",
                config.testnet.faucet_amount as f64 / 100_000_000.0
            );
        }
    } else {
        info!("Starting Supernova node...");
        info!("Network: {}", config.node.network_name);
        info!("Chain ID: {}", config.node.chain_id);
    }
    
    // Create and start node
    let node = match Node::new(config.clone()).await {
        Ok(n) => Arc::new(n),
        Err(e) => {
            error!("Failed to create node: {}", e);
            return Err(e.into());
        }
    };
    
    // Start the node
    node.start().await?;

    // Start API server if configured (check if bind_address and port are set)
    let api_server_handle = if !config.api.bind_address.is_empty() && config.api.port > 0 {
        info!(
            "Starting API server on {}:{}",
            config.api.bind_address, config.api.port
        );
        // Pass the operator's full ApiConfig through so auth keys, CORS
        // origins, and the bind interface actually reach the server.
        let api_server = match node::api::create_api_server(
            Arc::clone(&node),
            config.api.clone(),
        ) {
            Ok(server) => server,
            Err(e) => {
                error!("Failed to build API server: {}", e);
                return Ok(());
            }
        };

        // Start the API server and get the server handle
        match api_server.start().await {
            Ok(server) => {
                info!("API server started on port {}", config.api.port);
                // Spawn the server to run in the background
                let handle = tokio::spawn(server);
                Some(handle)
            }
            Err(e) => {
                error!("Failed to start API server: {}", e);
                None
            }
        }
    } else {
        info!("API server disabled or not configured");
        None
    };

    info!("Node started successfully");
    info!("Press Ctrl+C to stop the node");

    // Create shutdown coordinator
    let shutdown_config = ShutdownConfig {
        max_shutdown_time: std::time::Duration::from_secs(30),
        component_timeout: std::time::Duration::from_secs(5),
        persist_state: true,
        status_file_path: std::path::PathBuf::from("./data/shutdown_status.json"),
        force_after_timeout: true,
    };
    let shutdown_coordinator = Arc::new(ShutdownCoordinator::new(
        Arc::clone(&node),
        shutdown_config,
    ));

    // Register signal handlers
    let mut shutdown_rx = register_signal_handlers();

    // Wait for shutdown signal
    tokio::select! {
        _ = signal::ctrl_c() => {
            info!("Shutdown signal received (Ctrl+C)");
            shutdown_coordinator.request_shutdown(ShutdownSignal::User).await;
        }
        signal = shutdown_rx.recv() => {
            if let Some(sig) = signal {
                info!("Shutdown signal received: {:?}", sig);
                shutdown_coordinator.request_shutdown(sig).await;
            }
        }
    }

    // Stop the API server if running
    if let Some(handle) = api_server_handle {
        handle.abort();
    }

    // Perform graceful shutdown
    info!("Initiating graceful shutdown...");
    match shutdown_coordinator.shutdown(ShutdownSignal::User).await {
        Ok(()) => {
            info!("Node stopped successfully");
        }
        Err(e) => {
            error!("Shutdown failed: {}", e);
            std::process::exit(1);
        }
    }

    // If the shutdown was triggered by the admin API's `restart` endpoint
    // (as opposed to `shutdown`), exit with a distinct code so a process
    // supervisor (systemd, Docker, Kubernetes) configured to restart on
    // that code brings the node back up.
    if node::shutdown::admin_restart_requested() {
        info!("Restart requested via admin API; exiting with restart code");
        std::process::exit(node::shutdown::ADMIN_RESTART_EXIT_CODE);
    }

    Ok(())
}
