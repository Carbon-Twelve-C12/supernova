// Coinbase Transaction Construction for Supernova Mining
// Handles block rewards, environmental treasury allocation, and quantum signatures

use supernova_core::types::transaction::{Transaction, TransactionInput, TransactionOutput};
use thiserror::Error;
use wallet::quantum_wallet::Address;

#[derive(Error, Debug)]
pub enum CoinbaseError {
    #[error("Invalid block height: {0}")]
    InvalidBlockHeight(u64),
    
    #[error("Invalid reward amount: {0}")]
    InvalidReward(u64),
    
    #[error("Address error: {0}")]
    AddressError(String),
    
    #[error("Treasury allocation error: {0}")]
    TreasuryError(String),
}

/// Block reward schedule for Supernova
/// Similar to Bitcoin's halving schedule
const INITIAL_BLOCK_REWARD: u64 = 50_00000000; // 50 NOVA (in attonovas)
const HALVING_INTERVAL: u64 = 420_000; // Blocks between halvings (50 NOVA start -> 42M total)

/// Mandatory coinbase treasury allocation percentage.
/// Fair-launch policy: 0% mandatory protocol tax (100% of block rewards go to miners).
const TREASURY_PERCENTAGE: f64 = 0.0;

/// Build coinbase transaction for a new block
///
/// # Arguments
/// * `block_height` - Height of the block being mined
/// * `reward_address` - Address to receive miner reward
/// * `total_fees` - Sum of transaction fees in the block
/// * `treasury_address` - Address for environmental treasury
///
/// # Returns
/// * `Transaction` - Fully constructed coinbase transaction
pub fn build_coinbase_transaction(
    block_height: u64,
    reward_address: &Address,
    total_fees: u64,
    treasury_address: &Address,
) -> Result<Transaction, CoinbaseError> {
    // Calculate block reward based on halving schedule
    let base_reward = calculate_block_reward(block_height);
    
    // Total available = base reward + fees
    let total_reward = base_reward.checked_add(total_fees)
        .ok_or(CoinbaseError::InvalidReward(base_reward))?;
    
    // Calculate treasury allocation
    let treasury_amount = (total_reward as f64 * TREASURY_PERCENTAGE) as u64;
    let miner_amount = total_reward.saturating_sub(treasury_amount);
    
    // Create coinbase input with BIP-34 block height and BIP-141 32-byte witness nonce
    let coinbase_script = create_coinbase_script(block_height, reward_address.hrp());
    let coinbase_input = TransactionInput::new_with_witness(
        [0u8; 32],
        0xFFFFFFFF,
        coinbase_script,
        0xFFFFFFFF,
        vec![vec![0u8; 32]],
    );
    
    // Create outputs using canonical versioned witness scripts (v1 ML-DSA-87 by default)
    let mut outputs = Vec::new();
    
    // Output 1: Miner reward
    outputs.push(TransactionOutput::new(
        miner_amount,
        reward_address.to_script_pubkey(),
    ));
    
    // Output 2: Environmental treasury (0% mandatory protocol tax -> never emitted)
    if treasury_amount > 0 {
        outputs.push(TransactionOutput::new(
            treasury_amount,
            treasury_address.to_script_pubkey(),
        ));
    }
    
    // Build SegWit v2 coinbase transaction so archival witness pruning preserves txids
    let transaction = Transaction::new(
        2, // version 2 (SegWit)
        vec![coinbase_input],
        outputs,
        0, // locktime
    );
    
    Ok(transaction)
}

/// Calculate block reward based on height (with halving)
fn calculate_block_reward(block_height: u64) -> u64 {
    let halvings = block_height / HALVING_INTERVAL;
    
    // Maximum 64 halvings (after which reward is 0)
    if halvings >= 64 {
        return 0;
    }
    
    // Right shift is equivalent to dividing by 2^halvings
    INITIAL_BLOCK_REWARD >> halvings
}

/// Create coinbase script with canonical BIP-34 block height and network tag.
///
/// The payout script is the same on every network, so the tag is what keeps a testnet and a
/// mainnet coinbase from having the same txid (which would let spends be replayed).
fn create_coinbase_script(block_height: u64, network: &str) -> Vec<u8> {
    use supernova_core::types::coinbase::{encode_height, MAX_COINBASE_SCRIPT_LEN};

    // BIP-34: Canonical minimal little-endian push encoding of block height
    let mut script = encode_height(block_height);

    // Add identifying text, keeping total script length within MAX_COINBASE_SCRIPT_LEN (100 bytes)
    let text = format!("Supernova v1.0 - Quantum-Resistant, Carbon-Negative [{network}]");
    let remaining = MAX_COINBASE_SCRIPT_LEN.saturating_sub(script.len());
    let text_bytes = text.as_bytes();
    script.extend_from_slice(&text_bytes[..text_bytes.len().min(remaining)]);

    script
}

/// Validate coinbase transaction
pub fn validate_coinbase(
    transaction: &Transaction,
    block_height: u64,
    total_fees: u64,
) -> Result<(), CoinbaseError> {
    // Must have exactly 1 input
    if transaction.inputs().len() != 1 {
        return Err(CoinbaseError::InvalidReward(transaction.inputs().len() as u64));
    }
    
    // First input must be canonical coinbase (zero prev_tx_hash and 0xFFFFFFFF index)
    let input = &transaction.inputs()[0];
    if input.prev_tx_hash() != [0u8; 32] || input.prev_output_index() != 0xFFFFFFFF {
        return Err(CoinbaseError::InvalidBlockHeight(block_height));
    }

    // BIP-34: Non-genesis coinbases MUST commit to their exact block height.
    if block_height > 0
        && supernova_core::types::coinbase::extract_height(transaction) != Some(block_height)
    {
        return Err(CoinbaseError::InvalidBlockHeight(block_height));
    }
    
    // Calculate expected reward
    let expected_reward = calculate_block_reward(block_height).checked_add(total_fees)
        .ok_or(CoinbaseError::InvalidReward(block_height))?;
    
    // Checked sum of outputs (prevents u64 overflow wraparound)
    let actual_reward: u64 = transaction
        .outputs()
        .iter()
        .try_fold(0u64, |acc, o| acc.checked_add(o.value()))
        .ok_or(CoinbaseError::InvalidReward(u64::MAX))?;
    
    // Actual should not exceed expected
    if actual_reward > expected_reward {
        return Err(CoinbaseError::InvalidReward(actual_reward));
    }
    
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    
    /// The same keys give the same payout script on every network, so without a network tag
    /// a testnet coinbase and a mainnet coinbase can share a txid, and a testnet spend of
    /// one is then a valid mainnet spend of the other.
    #[test]
    fn coinbase_txid_differs_between_networks() {
        let coinbase = |hrp| {
            let to = Address::from_public_key_with_version_and_hrp(&[7u8; 2592], 1, hrp).unwrap();
            build_coinbase_transaction(5, &to, 0, &to).unwrap()
        };
        let (main, test) = (coinbase("nova"), coinbase("tnova"));
        assert_eq!(main.outputs()[0].script_pubkey(), test.outputs()[0].script_pubkey());
        assert_ne!(main.hash(), test.hash());
    }

    #[test]
    fn test_initial_block_reward() {
        let reward = calculate_block_reward(0);
        assert_eq!(reward, 50_00000000); // 50 NOVA
    }
    
    #[test]
    fn test_first_halving() {
        let reward = calculate_block_reward(420_000);
        assert_eq!(reward, 25_00000000); // 25 NOVA
    }

    #[test]
    fn test_second_halving() {
        let reward = calculate_block_reward(840_000);
        assert_eq!(reward, 12_50000000); // 12.5 NOVA
    }

    #[test]
    fn test_reward_after_64_halvings() {
        let reward = calculate_block_reward(64 * 420_000);
        assert_eq!(reward, 0); // Subsidy exhausted
    }
    
    #[test]
    fn test_coinbase_script_generation() {
        let script = create_coinbase_script(12345, "nova");
        
        // Should contain height
        assert!(script.len() > 2);
        
        // Should contain identifying text
        let script_str = String::from_utf8_lossy(&script);
        assert!(script_str.contains("Supernova"));
    }
    
    #[test]
    fn test_treasury_allocation() {
        use wallet::quantum_wallet::keystore::KeyPair;

        let miner_keypair = KeyPair::generate(None).unwrap();
        let treasury_keypair = KeyPair::generate(None).unwrap();

        let coinbase = build_coinbase_transaction(
            100,
            &miner_keypair.address,
            1_00000000, // 1 NOVA in fees
            &treasury_keypair.address,
        )
        .unwrap();

        // Fair-launch 0% mandatory coinbase tax: 100% of block reward + fees go to miner.
        assert_eq!(coinbase.outputs().len(), 1);
        let total = 50_00000000 + 1_00000000; // 51 NOVA total
        assert_eq!(coinbase.outputs()[0].value(), total);
    }
    
    #[test]
    fn test_coinbase_validation() {
        use wallet::quantum_wallet::keystore::KeyPair;
        
        let miner_keypair = KeyPair::generate(None).unwrap();
        let treasury_keypair = KeyPair::generate(None).unwrap();
        
        let coinbase = build_coinbase_transaction(
            100,
            &miner_keypair.address,
            0,
            &treasury_keypair.address,
        ).unwrap();
        
        // Should validate correctly at matching height and fail at mismatched height
        assert!(validate_coinbase(&coinbase, 100, 0).is_ok());
        assert!(validate_coinbase(&coinbase, 101, 0).is_err());
    }
}

