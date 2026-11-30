use supernova_core::types::{Block, BlockHeader, Transaction, TransactionInput, TransactionOutput};
use chrono::Utc;

pub mod genesis;
pub mod checkpoint;
pub mod invalidation;

/// Create the genesis block for a given chain ID.
///
/// - `"mainnet"` / `"supernova-mainnet"` use hardcoded immutable mainnet
///   genesis constants (failing closed prior to the genesis ceremony rather
///   than ever mining a random runtime genesis).
/// - `"testnet"` / `"supernova-testnet"` use the hardcoded testnet genesis.
/// - Local devnet/regtest chains dynamically mine a fast genesis block.
pub fn create_genesis_block(chain_id: &str) -> Result<Block, String> {
    if chain_id == "mainnet" || chain_id == "supernova-mainnet" {
        tracing::info!("Loading hardcoded mainnet genesis block for {}", chain_id);
        return genesis::create_mainnet_genesis_block();
    }

    // Use hardcoded testnet genesis for network consensus
    if chain_id == "testnet" || chain_id == "supernova-testnet" {
        tracing::info!("Using hardcoded testnet genesis block for network consensus");
        return genesis::create_testnet_genesis_block();
    }

    // Dynamic genesis for local devnet / regtest testing only
    let coinbase_script = format!("Genesis block for Supernova {}", chain_id).into_bytes();
    let coinbase_input = TransactionInput::new_coinbase(coinbase_script);

    // Create output with initial supply (50 NOVA)
    let initial_reward = 50_000_000_00; // 50 NOVA in base units
    let genesis_output = TransactionOutput::new(
        initial_reward,
        vec![], // Empty script for genesis
    );

    let coinbase_tx = Transaction::new(
        2, // version
        vec![coinbase_input],
        vec![genesis_output],
        0, // locktime
    );

    let timestamp = Utc::now().timestamp() as u64;
    let difficulty_bits = 0x207fffff; // Easy difficulty for local devnet / regtest

    let genesis_header = BlockHeader::new(
        1,         // version
        [0u8; 32], // prev_block_hash (all zeros for genesis)
        [0u8; 32], // merkle_root (will be calculated)
        timestamp,
        difficulty_bits,
        0, // nonce
    );

    // Create the block
    let mut block = Block::new(genesis_header, vec![coinbase_tx]);

    // Calculate and set merkle root
    let merkle_root = block.calculate_merkle_root();
    block.header.merkle_root = merkle_root;

    // Mine the genesis block (find valid nonce)
    let mut nonce = 0u32;
    let mut attempts = 0u64;
    
    loop {
        block.header.nonce = nonce;
        
        // Use BlockHeader::meets_target() which does correct big-endian comparison
        if block.header.meets_target() {
            tracing::info!("Genesis block mined: nonce={}, attempts={}", nonce, attempts);
            break;
        }
        
        nonce = nonce.wrapping_add(1);
        attempts += 1;
        
        // Safety limit for testnet genesis (should find nonce quickly with easy difficulty)
        if attempts > 100_000 {
            let target = block.header.target();
            let hash = block.header.hash();
            tracing::error!(
                "Genesis mining failed after {} attempts. Target: {}, Last hash: {}",
                attempts,
                hex::encode(&target),
                hex::encode(&hash)
            );
            return Err("Genesis block mining exceeded attempt limit".to_string());
        }
    }

    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_genesis_block() {
        let genesis = create_genesis_block("testnet").expect("Genesis creation should succeed");
        assert!(genesis.validate());
        assert_eq!(genesis.header.prev_block_hash, [0u8; 32]);
        assert_eq!(genesis.transactions().len(), 1);
        assert!(genesis.transactions()[0].is_coinbase());
    }

    #[test]
    fn test_mainnet_chain_ids_use_hardcoded_mainnet_genesis() {
        for chain_id in ["mainnet", "supernova-mainnet"] {
            let res = create_genesis_block(chain_id);
            if genesis::is_mainnet_genesis_configured() {
                let block = res.expect("configured mainnet genesis must succeed");
                assert_eq!(block.header.hash(), genesis::MAINNET_GENESIS_HASH);
            } else {
                let err = res.expect_err("unconfigured mainnet genesis must fail closed");
                assert!(err.contains("pre-ceremony sentinel"));
            }
        }
    }
}
