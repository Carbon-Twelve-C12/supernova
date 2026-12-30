//! Fair-launch Genesis Block Ceremony Miner
//!
//! Mines a deterministic genesis block and prints copy-paste-ready Rust
//! constants for `node/src/blockchain/genesis.rs`.
//!
//! Example (mainnet launch ceremony):
//! ```bash
//! cargo run --release --package supernova-node --bin mine_genesis -- \
//!   --network mainnet \
//!   --timestamp 1767225600 \
//!   --message "2026-XX-XX Public Headline Proof of Fair Launch"
//! ```

use node::blockchain::genesis::{
    mine_genesis_block, MAINNET_ACTIVATION_DELAY_SECS, MAINNET_GENESIS_DIFFICULTY_BITS,
    MAINNET_GENESIS_REWARD, MAINNET_GENESIS_VERSION, TESTNET_GENESIS_COINBASE_MESSAGE,
    TESTNET_GENESIS_DIFFICULTY_BITS, TESTNET_GENESIS_REWARD, TESTNET_GENESIS_TIMESTAMP,
    TESTNET_GENESIS_VERSION,
};
use std::time::{SystemTime, UNIX_EPOCH};

fn parse_hex_u32(raw: &str) -> Result<u32, String> {
    let trimmed = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")).unwrap_or(raw);
    u32::from_str_radix(trimmed, 16)
        .map_err(|e| format!("Invalid hex difficulty bits '{}': {}", raw, e))
}

fn format_byte_array(bytes: &[u8; 32]) -> String {
    let mut out = String::from("[\n");
    for chunk in bytes.chunks(8) {
        out.push_str("    ");
        for (idx, b) in chunk.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("0x{:02x}", b));
        }
        out.push_str(",\n");
    }
    out.push(']');
    out
}

fn main() {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    let mut network = String::from("testnet");
    let mut timestamp_override: Option<u64> = None;
    let mut activation_delay_override: Option<u64> = None;
    let mut bits_override: Option<u32> = None;
    let mut message_override: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--network" => {
                if let Some(val) = args.next() {
                    network = val;
                } else {
                    eprintln!("Error: --network requires a value (mainnet|testnet|regtest)");
                    std::process::exit(2);
                }
            }
            "--timestamp" => {
                let raw = match args.next() {
                    Some(v) => v,
                    None => {
                        eprintln!("Error: --timestamp requires a UNIX timestamp");
                        std::process::exit(2);
                    }
                };
                match raw.parse::<u64>() {
                    Ok(ts) => timestamp_override = Some(ts),
                    Err(e) => {
                        eprintln!("Error: invalid --timestamp '{}': {}", raw, e);
                        std::process::exit(2);
                    }
                }
            }
            "--activation-delay-hours" => {
                let raw = match args.next() {
                    Some(v) => v,
                    None => {
                        eprintln!("Error: --activation-delay-hours requires an integer hour count");
                        std::process::exit(2);
                    }
                };
                match raw.parse::<u64>() {
                    Ok(h) => activation_delay_override = Some(h.saturating_mul(3600)),
                    Err(e) => {
                        eprintln!("Error: invalid --activation-delay-hours '{}': {}", raw, e);
                        std::process::exit(2);
                    }
                }
            }
            "--bits" => {
                let raw = match args.next() {
                    Some(v) => v,
                    None => {
                        eprintln!("Error: --bits requires a compact target hex value (e.g. 0x1d00ffff)");
                        std::process::exit(2);
                    }
                };
                match parse_hex_u32(&raw) {
                    Ok(b) => bits_override = Some(b),
                    Err(e) => {
                        eprintln!("Error: {}", e);
                        std::process::exit(2);
                    }
                }
            }
            "--message" => {
                if let Some(val) = args.next() {
                    message_override = Some(val);
                } else {
                    eprintln!("Error: --message requires a coinbase attestation string");
                    std::process::exit(2);
                }
            }
            "--help" | "-h" => {
                println!(
                    "Usage: mine_genesis [--network mainnet|testnet|regtest] [--timestamp <unix>] [--bits <0xhex>] [--message \"<text>\"]"
                );
                return;
            }
            other => {
                eprintln!("Error: unknown argument '{}'", other);
                std::process::exit(2);
            }
        }
    }

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let (prefix, default_ts, default_bits, version, reward, default_msg) = match network.as_str() {
        "mainnet" | "supernova-mainnet" => (
            "MAINNET",
            now_unix,
            MAINNET_GENESIS_DIFFICULTY_BITS,
            MAINNET_GENESIS_VERSION,
            MAINNET_GENESIS_REWARD,
            "Supernova Mainnet Fair Launch",
        ),
        "regtest" => (
            "REGTEST",
            now_unix,
            0x207fffff,
            1,
            MAINNET_GENESIS_REWARD,
            "Genesis block for Supernova regtest",
        ),
        _ => (
            "TESTNET",
            TESTNET_GENESIS_TIMESTAMP,
            TESTNET_GENESIS_DIFFICULTY_BITS,
            TESTNET_GENESIS_VERSION,
            TESTNET_GENESIS_REWARD,
            std::str::from_utf8(TESTNET_GENESIS_COINBASE_MESSAGE).unwrap_or_default(),
        ),
    };

    let timestamp = timestamp_override.unwrap_or(default_ts);
    let difficulty_bits = bits_override.unwrap_or(default_bits);
    let message = message_override.unwrap_or_else(|| default_msg.to_string());

    println!("=== Supernova {} Genesis Ceremony Miner ===", prefix);
    println!("  Timestamp       : {}", timestamp);
    println!("  Difficulty Bits : 0x{:08x}", difficulty_bits);
    println!("  Coinbase Msg    : {}", message);
    println!("Mining genesis block...\n");

    match mine_genesis_block(
        timestamp,
        difficulty_bits,
        message.as_bytes(),
        version,
        reward,
    ) {
        Ok((_block, nonce, merkle_root, hash)) => {
            println!("✓ Genesis block mined and validated!\n");
            println!("pub const {}_GENESIS_TIMESTAMP: u64 = {};", prefix, timestamp);
            if prefix == "MAINNET" {
                let delay = activation_delay_override.unwrap_or(MAINNET_ACTIVATION_DELAY_SECS);
                let activation_ts = timestamp.saturating_add(delay);
                println!(
                    "pub const MAINNET_MINING_ACTIVATION_TIMESTAMP: u64 = {}; // +{}h pre-published binary window",
                    activation_ts,
                    delay / 3600
                );
            }
            println!(
                "pub const {}_GENESIS_DIFFICULTY_BITS: u32 = 0x{:08x};",
                prefix, difficulty_bits
            );
            println!(
                "pub const {}_GENESIS_COINBASE_MESSAGE: &[u8] = b\"{}\";",
                prefix,
                message.escape_default()
            );
            println!("pub const {}_GENESIS_NONCE: u32 = {};", prefix, nonce);
            println!(
                "// Hex: {}\npub const {}_GENESIS_MERKLE_ROOT: [u8; 32] = {};",
                hex::encode(merkle_root),
                prefix,
                format_byte_array(&merkle_root)
            );
            println!(
                "// Hex: {}\npub const {}_GENESIS_HASH: [u8; 32] = {};",
                hex::encode(hash),
                prefix,
                format_byte_array(&hash)
            );
        }
        Err(e) => {
            eprintln!("✗ Failed to mine genesis block: {}", e);
            std::process::exit(1);
        }
    }
}
