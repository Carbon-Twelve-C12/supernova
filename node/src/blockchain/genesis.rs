//! Hardcoded Genesis Block Constants for Supernova Networks
//!
//! This module contains the immutable genesis block parameters for both
//! testnet and mainnet. All nodes on a network MUST use identical genesis
//! constants so every node starts from the exact same block 0 hash.
//!
//! # Fair-Launch Mainnet Genesis Ceremony
//!
//! Mainnet genesis constants start at explicit pre-ceremony sentinels
//! (`MAINNET_GENESIS_NONCE = 0`, `MAINNET_GENESIS_HASH = [0u8; 32]`).
//! Calling [`create_mainnet_genesis_block`] before the ceremony fails closed
//! with an explicit error — a mainnet node will NEVER silently mine a random
//! runtime genesis block.
//!
//! At launch, run the ceremony binary with a public, verifiable day-of headline:
//! ```bash
//! cargo run --release --package supernova-node --bin mine_genesis -- \
//!   --network mainnet \
//!   --timestamp <UNIX_LAUNCH_TIME> \
//!   --message "<PUBLIC_HEADLINE_PROOF_OF_NO_PREMINE>"
//! ```
//! and paste the printed `MAINNET_GENESIS_*` constants into this module.

use supernova_core::types::{Block, BlockHeader, Transaction, TransactionInput, TransactionOutput};

/// Default pre-published binary window between locking Block 0 and opening Block 1 mining (72 hours).
pub const MAINNET_ACTIVATION_DELAY_SECS: u64 = 72 * 3600;

/// Mainnet Genesis Block Constants (immutable once locked at launch ceremony)
///
/// Pre-ceremony sentinels (`NONCE = 0`, `HASH = [0u8; 32]`) intentionally fail
/// closed in [`create_mainnet_genesis_block`] until the mainnet launch ceremony
/// locks the real timestamp, activation timestamp, headline message, nonce,
/// merkle root, and hash.
pub const MAINNET_GENESIS_TIMESTAMP: u64 = 0;
/// Consensus floor for Block 1's timestamp (`MAINNET_GENESIS_TIMESTAMP + 72h`).
/// Allows signed `v1.0.0` binaries and Block 0 to be published 72 hours before
/// mining opens so independent miners start simultaneously (ADR-0012).
pub const MAINNET_MINING_ACTIVATION_TIMESTAMP: u64 = 0;
/// Starting mainnet difficulty (~268M SHA3-512 hashes/block; harder than `0x1d7fffff` floor).
pub const MAINNET_GENESIS_DIFFICULTY_BITS: u32 = 0x1d0fffff;
pub const MAINNET_GENESIS_VERSION: u32 = 1;
pub const MAINNET_GENESIS_REWARD: u64 = 0; // Unspendable 0 SNV genesis output (0% premine)
pub const MAINNET_GENESIS_COINBASE_MESSAGE: &[u8] =
    b"Supernova Mainnet Fair Launch - Pending Genesis Ceremony";
pub const MAINNET_GENESIS_NONCE: u32 = 0;
pub const MAINNET_GENESIS_MERKLE_ROOT: [u8; 32] = [0u8; 32];
pub const MAINNET_GENESIS_HASH: [u8; 32] = [0u8; 32];

/// Returns `true` once the mainnet genesis ceremony constants have been locked.
pub fn is_mainnet_genesis_configured() -> bool {
    MAINNET_GENESIS_TIMESTAMP != 0
        && MAINNET_MINING_ACTIVATION_TIMESTAMP != 0
        && MAINNET_MINING_ACTIVATION_TIMESTAMP
            .checked_sub(MAINNET_GENESIS_TIMESTAMP)
            .is_some()
        && MAINNET_GENESIS_NONCE != 0
        && MAINNET_GENESIS_MERKLE_ROOT != [0u8; 32]
        && MAINNET_GENESIS_HASH != [0u8; 32]
}

/// Deterministically mine a genesis block for launch ceremonies or tests.
///
/// Uses an empty coinbase output script (`vec![]`), matching Bitcoin-style
/// fair-launch unspendable genesis outputs (0% premine).
pub fn mine_genesis_block(
    timestamp: u64,
    difficulty_bits: u32,
    coinbase_message: &[u8],
    version: u32,
    reward: u64,
) -> Result<(Block, u32, [u8; 32], [u8; 32]), String> {
    let coinbase_input = TransactionInput::new_coinbase(coinbase_message.to_vec());
    // 0-value genesis output uses canonical unspendable OP_RETURN (`0x6a`) so it satisfies
    // `Transaction::validate_basic()`; non-zero legacy testnet genesis keeps empty script.
    let genesis_script = if reward == 0 { vec![0x6a] } else { vec![] };
    let genesis_output = TransactionOutput::new(reward, genesis_script);
    let coinbase_tx = Transaction::new(2, vec![coinbase_input], vec![genesis_output], 0);

    let placeholder_header = BlockHeader::new(
        version,
        [0u8; 32],
        [0u8; 32],
        timestamp,
        difficulty_bits,
        0,
    );
    let placeholder_block = Block::new(placeholder_header, vec![coinbase_tx.clone()]);
    let merkle_root = placeholder_block.calculate_merkle_root();

    for nonce in 0u32..=u32::MAX {
        let header = BlockHeader::new(
            version,
            [0u8; 32],
            merkle_root,
            timestamp,
            difficulty_bits,
            nonce,
        );
        if header.meets_target() {
            let hash = header.hash();
            let block = Block::new(header, vec![coinbase_tx]);
            if !block.validate() {
                return Err("Mined genesis candidate failed full block validation".to_string());
            }
            return Ok((block, nonce, merkle_root, hash));
        }
    }

    Err("Exhausted 32-bit nonce space without meeting difficulty target; increment timestamp and retry".to_string())
}

/// Create the hardcoded mainnet genesis block.
///
/// Fails closed if the mainnet genesis ceremony constants have not yet been
/// locked in `node/src/blockchain/genesis.rs`.
pub fn create_mainnet_genesis_block() -> Result<Block, String> {
    if !is_mainnet_genesis_configured() {
        return Err(
            "Mainnet genesis block is not yet finalized (pre-ceremony sentinel). \
             Run `cargo run --release --package supernova-node --bin mine_genesis -- \
             --network mainnet --timestamp <UNIX_TIME> --message \"<PUBLIC_HEADLINE>\"` \
             and lock the resulting constants in node/src/blockchain/genesis.rs \
             (see docs/GENESIS_COORDINATION.md)."
                .to_string(),
        );
    }

    let coinbase_input = TransactionInput::new_coinbase(MAINNET_GENESIS_COINBASE_MESSAGE.to_vec());
    let genesis_script = if MAINNET_GENESIS_REWARD == 0 { vec![0x6a] } else { vec![] };
    let genesis_output = TransactionOutput::new(MAINNET_GENESIS_REWARD, genesis_script);
    let coinbase_tx = Transaction::new(2, vec![coinbase_input], vec![genesis_output], 0);

    let genesis_header = BlockHeader::new(
        MAINNET_GENESIS_VERSION,
        [0u8; 32],
        MAINNET_GENESIS_MERKLE_ROOT,
        MAINNET_GENESIS_TIMESTAMP,
        MAINNET_GENESIS_DIFFICULTY_BITS,
        MAINNET_GENESIS_NONCE,
    );

    let block = Block::new(genesis_header, vec![coinbase_tx]);

    let actual_hash = block.header.hash();
    if actual_hash != MAINNET_GENESIS_HASH {
        return Err(format!(
            "Mainnet genesis block hash mismatch! Expected: {}, Got: {}.",
            hex::encode(MAINNET_GENESIS_HASH),
            hex::encode(actual_hash)
        ));
    }

    if !block.header.meets_target() {
        return Err("Mainnet genesis block does not meet target difficulty!".to_string());
    }

    if !block.validate() {
        return Err("Mainnet genesis block validation failed!".to_string());
    }

    tracing::info!(
        "Loaded hardcoded mainnet genesis block: {}",
        hex::encode(&actual_hash[..8])
    );

    Ok(block)
}

/// Testnet Genesis Block Constants
/// These values are IMMUTABLE and define the testnet's origin.
///
/// The chain was restarted on 2026-12-30 for Testnet v2 (ADR-0012 LWMA-1 per-block difficulty,
/// 0 SNV unspendable genesis output, and consensus v4 SHA-256 HTLC atomic swaps).
/// Data of the earlier testnet cannot be used with this genesis block.

pub const TESTNET_GENESIS_TIMESTAMP: u64 = 1_798_588_800; // December 30, 2026 00:00:00 UTC
pub const TESTNET_GENESIS_DIFFICULTY_BITS: u32 = 0x1e0fffff;
pub const TESTNET_GENESIS_VERSION: u32 = 1;
pub const TESTNET_GENESIS_REWARD: u64 = 0; // Unspendable 0 SNV genesis output (0% premine)

pub const TESTNET_GENESIS_COINBASE_MESSAGE: &[u8] =
    b"Supernova testnet v2 2026-12-30: LWMA-1 + v4 HTLC";

/// Pre-mined nonce (NIST FIPS 202 SHA3-512 PoW).
pub const TESTNET_GENESIS_NONCE: u32 = 472_326;

/// Pre-calculated merkle root.
///
/// `Block::calculate_merkle_root()` of a block containing the single
/// genesis coinbase tx — note that `MerkleTree::new` SHA-256-hashes
/// its inputs, so this is `SHA256(tx.hash())` for a single-tx block,
/// not `tx.hash()` itself. The diagnostic helper uses the canonical
/// path so this constant always matches what consensus computes.
/// Hex: 5067fdee15aed94091251b07f1d041c52b3917d56649855ee97c8337d255e895
pub const TESTNET_GENESIS_MERKLE_ROOT: [u8; 32] = [
    0x50, 0x67, 0xfd, 0xee, 0x15, 0xae, 0xd9, 0x40,
    0x91, 0x25, 0x1b, 0x07, 0xf1, 0xd0, 0x41, 0xc5,
    0x2b, 0x39, 0x17, 0xd5, 0x66, 0x49, 0x85, 0x5e,
    0xe9, 0x7c, 0x83, 0x37, 0xd2, 0x55, 0xe8, 0x95,
];

/// Expected genesis block hash (NIST FIPS 202 SHA3-512 PoW).
///
/// `BlockHeader::hash()` of the genesis header constructed with the
/// constants above. Meets the testnet difficulty floor
/// (`TESTNET_GENESIS_DIFFICULTY_BITS = 0x1e0fffff`) at nonce 472326.
/// Hex: 0c755face646fa0e9a897814076028ed357bd30b6ad81a451ade134148020000
pub const TESTNET_GENESIS_HASH: [u8; 32] = [
    0x0c, 0x75, 0x5f, 0xac, 0xe6, 0x46, 0xfa, 0x0e,
    0x9a, 0x89, 0x78, 0x14, 0x07, 0x60, 0x28, 0xed,
    0x35, 0x7b, 0xd3, 0x0b, 0x6a, 0xd8, 0x1a, 0x45,
    0x1a, 0xde, 0x13, 0x41, 0x48, 0x02, 0x00, 0x00,
];

/// Create the hardcoded testnet genesis block
/// This returns the exact same genesis block on every call
pub fn create_testnet_genesis_block() -> Result<Block, String> {
    // CRITICAL: Genesis constants MUST be hardcoded for production testnet
    // If nonce is 0, genesis wasn't properly initialized - this is a deployment error
    if TESTNET_GENESIS_NONCE == 0 {
        tracing::error!("CRITICAL: Genesis constants not set! This indicates incorrect deployment.");
        tracing::error!("For production testnet, genesis MUST be hardcoded in genesis.rs");
        tracing::error!("Mining genesis at runtime will cause network fragmentation!");
        return Err(
            "Genesis not hardcoded! Production testnet requires hardcoded genesis constants. \
             See docs/GENESIS_COORDINATION.md for proper deployment.".to_string()
        );
    }
    
    // Create the coinbase transaction with fixed parameters
    let coinbase_input = TransactionInput::new_coinbase(TESTNET_GENESIS_COINBASE_MESSAGE.to_vec());
    let genesis_script = if TESTNET_GENESIS_REWARD == 0 {
        vec![0x6a]
    } else {
        vec![]
    };
    let genesis_output = TransactionOutput::new(TESTNET_GENESIS_REWARD, genesis_script);
    let coinbase_tx = Transaction::new(2, vec![coinbase_input], vec![genesis_output], 0);
    
    // Create genesis header with hardcoded parameters
    let genesis_header = BlockHeader::new(
        TESTNET_GENESIS_VERSION,
        [0u8; 32], // prev_block_hash (all zeros for genesis)
        TESTNET_GENESIS_MERKLE_ROOT,
        TESTNET_GENESIS_TIMESTAMP,
        TESTNET_GENESIS_DIFFICULTY_BITS,
        TESTNET_GENESIS_NONCE,
    );
    
    // Create the block
    let block = Block::new(genesis_header, vec![coinbase_tx]);
    
    // Validate the hardcoded genesis block
    let actual_hash = block.header.hash();
    if actual_hash != TESTNET_GENESIS_HASH {
        return Err(format!(
            "Genesis block hash mismatch! Expected: {}, Got: {}. This indicates corrupted genesis constants.",
            hex::encode(&TESTNET_GENESIS_HASH),
            hex::encode(&actual_hash)
        ));
    }

    if !block.header.meets_target() {
        return Err("Genesis block does not meet target difficulty! Genesis constants are invalid.".to_string());
    }

    if !block.validate() {
        return Err(format!(
            "Genesis block validation failed (pow={}, merkle={}, txs={}, computed_merkle={}, header_merkle={})",
            block.verify_proof_of_work(),
            block.verify_merkle_root(),
            block.validate_transactions(),
            hex::encode(block.calculate_merkle_root()),
            hex::encode(block.header.merkle_root)
        ));
    }
    
    tracing::info!(
        "Loaded hardcoded testnet genesis block: {}",
        hex::encode(&actual_hash[..8])
    );
    
    Ok(block)
}

// NOTE: Runtime genesis mining was intentionally removed. The genesis block is
// pre-mined and hardcoded above (see `create_testnet_genesis_block`). Mining
// genesis at node startup would cause network fragmentation. To regenerate the
// constants when the coinbase shape or hashing codec changes, use the
// `#[ignore]`'d `diagnose_genesis_values` test below (or the `mine_genesis` bin).

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_genesis_constants() {
        // Ensure timestamp is reasonable
        assert!(TESTNET_GENESIS_TIMESTAMP > 1700000000); // After Nov 2023
        assert!(TESTNET_GENESIS_TIMESTAMP < 2000000000); // Before 2033

        // Genesis must sit at the testnet difficulty floor (#2.2).
        assert_eq!(TESTNET_GENESIS_DIFFICULTY_BITS, 0x1e0fffff);
    }

    /// Diagnostic helper: re-mines the genesis block, finding a nonce
    /// that satisfies the testnet difficulty target. Prints the values
    /// that `TESTNET_GENESIS_NONCE`, `TESTNET_GENESIS_MERKLE_ROOT`, and
    /// `TESTNET_GENESIS_HASH` should be set to. Run with
    /// `cargo test diagnose_genesis_values -- --nocapture` after any
    /// change to `Transaction::hash` or the coinbase shape; copy the
    /// output back into the constants above.
    ///
    /// `#[ignore]` so it doesn't run on every test invocation — it's a
    /// developer tool, not a regression check.
    #[test]
    #[ignore = "developer tool: re-mines genesis. Run explicitly when constants need regen."]
    fn diagnose_genesis_values() {
        let coinbase_input =
            TransactionInput::new_coinbase(TESTNET_GENESIS_COINBASE_MESSAGE.to_vec());
        let genesis_script = if TESTNET_GENESIS_REWARD == 0 {
            vec![0x6a]
        } else {
            vec![]
        };
        let genesis_output = TransactionOutput::new(TESTNET_GENESIS_REWARD, genesis_script);
        let coinbase_tx = Transaction::new(2, vec![coinbase_input], vec![genesis_output], 0);

        // Use the canonical merkle-root path so the constant we print
        // matches what `Block::calculate_merkle_root()` will compute
        // at validation time. `MerkleTree::new` SHA-256-hashes its
        // inputs (so the single-tx root is `SHA256(tx.hash())`, not
        // `tx.hash()` directly) — easy to get wrong without going
        // through the canonical helper.
        let placeholder_header = BlockHeader::new(
            TESTNET_GENESIS_VERSION,
            [0u8; 32],
            [0u8; 32],
            TESTNET_GENESIS_TIMESTAMP,
            TESTNET_GENESIS_DIFFICULTY_BITS,
            0,
        );
        let placeholder_block = Block::new(placeholder_header, vec![coinbase_tx.clone()]);
        let actual_merkle = placeholder_block.calculate_merkle_root();

        // Mine the genesis: iterate nonce until the header hash meets
        // the difficulty target. Testnet difficulty 0x207fffff is
        // trivially easy and a valid nonce appears within the first
        // few thousand attempts.
        let mut mined: Option<(u32, [u8; 32])> = None;
        for nonce in 0u32..u32::MAX {
            let header = BlockHeader::new(
                TESTNET_GENESIS_VERSION,
                [0u8; 32],
                actual_merkle,
                TESTNET_GENESIS_TIMESTAMP,
                TESTNET_GENESIS_DIFFICULTY_BITS,
                nonce,
            );
            if header.meets_target() {
                mined = Some((nonce, header.hash()));
                break;
            }
        }

        let (nonce, hash) = mined.expect("testnet difficulty is easy; a nonce must exist");

        println!("=== Genesis diagnostic values ===");
        println!("TESTNET_GENESIS_NONCE       = {};", nonce);
        println!("TESTNET_GENESIS_MERKLE_ROOT = {:?};", actual_merkle);
        println!("TESTNET_GENESIS_HASH        = {:?};", hash);
        println!("merkle (hex): {}", hex::encode(actual_merkle));
        println!("hash   (hex): {}", hex::encode(hash));
        println!("nonce: {}", nonce);
    }
    
    #[test]
    fn test_create_genesis() {
        // Verify hardcoded genesis is set
        assert_ne!(TESTNET_GENESIS_NONCE, 0, "Genesis nonce must be hardcoded (not 0)");
        
        // Create genesis and verify it succeeds
        let genesis = create_testnet_genesis_block();
        assert!(
            genesis.is_ok(),
            "Genesis creation should succeed: {:?}",
            genesis.as_ref().err()
        );
        
        let block = genesis.expect("Genesis block creation failed");
        
        // Verify block structure
        assert!(block.validate(), "Genesis block should be valid");
        assert_eq!(block.header.prev_block_hash, [0u8; 32], "Genesis prev_hash must be zero");
        assert_eq!(block.transactions().len(), 1, "Genesis must have exactly 1 transaction");
        assert!(block.transactions()[0].is_coinbase(), "Genesis tx must be coinbase");
        
        // Verify hash matches hardcoded value
        let actual_hash = block.header.hash();
        assert_eq!(actual_hash, TESTNET_GENESIS_HASH, "Genesis hash must match hardcoded value");
    }
    
    #[test]
    fn test_genesis_determinism() {
        // Verify creating genesis multiple times produces identical results
        let genesis1 = create_testnet_genesis_block().expect("First genesis creation failed");
        let genesis2 = create_testnet_genesis_block().expect("Second genesis creation failed");
        
        let hash1 = genesis1.header.hash();
        let hash2 = genesis2.header.hash();
        
        assert_eq!(hash1, hash2, "Genesis block must be deterministic");
        assert_eq!(hash1, TESTNET_GENESIS_HASH, "Genesis hash must match constant");
    }
    
    #[test]
    fn test_genesis_constants_valid() {
        // Ensure all genesis constants are properly set (not default values)
        assert_ne!(TESTNET_GENESIS_NONCE, 0, "Nonce must be set");
        assert_ne!(TESTNET_GENESIS_MERKLE_ROOT, [0u8; 32], "Merkle root must be set");
        assert_ne!(TESTNET_GENESIS_HASH, [0u8; 32], "Hash must be set");
        
        // Verify timestamp is in reasonable range
        assert!(TESTNET_GENESIS_TIMESTAMP > 1700000000, "Timestamp too old");
        assert!(TESTNET_GENESIS_TIMESTAMP < 2000000000, "Timestamp too far in future");
        
        // Verify difficulty sits at the testnet floor (#2.2).
        assert_eq!(TESTNET_GENESIS_DIFFICULTY_BITS, 0x1e0fffff, "Must use testnet floor difficulty");
    }

    #[test]
    fn test_mainnet_genesis_fails_closed_before_ceremony() {
        if !is_mainnet_genesis_configured() {
            let err = create_mainnet_genesis_block()
                .expect_err("pre-ceremony mainnet genesis must fail closed");
            assert!(
                err.contains("pre-ceremony sentinel"),
                "unexpected mainnet genesis error: {}",
                err
            );
        } else {
            let block = create_mainnet_genesis_block()
                .expect("configured mainnet genesis must validate cleanly");
            assert!(block.validate());
            assert_eq!(block.header.hash(), MAINNET_GENESIS_HASH);
        }
    }

    #[test]
    fn test_mine_genesis_block_produces_valid_block() {
        let (block, nonce, merkle_root, hash) = mine_genesis_block(
            1767225600,
            0x207fffff,
            b"Supernova fair launch test genesis",
            1,
            MAINNET_GENESIS_REWARD,
        )
        .expect("easy-target genesis mining must succeed");

        assert!(block.validate());
        assert_eq!(block.header.nonce, nonce);
        assert_eq!(block.header.merkle_root, merkle_root);
        assert_eq!(block.header.hash(), hash);
        assert_eq!(block.header.prev_block_hash, [0u8; 32]);
        assert_eq!(block.transactions().len(), 1);
        assert!(block.transactions()[0].is_coinbase());
        assert_eq!(block.transactions()[0].outputs()[0].pub_key_script, vec![0x6a]);
        assert_eq!(block.transactions()[0].outputs()[0].value(), 0);
    }
}

