//! Fair-Launch Coinbase & Optional Treasury Script Validation Tests
//!
//! Verifies Supernova's fair-launch consensus policy:
//! * `TREASURY_ALLOCATION_PERCENT == 0` (0% mandatory coinbase tax — 100% of
//!   block rewards go directly to the mining validator),
//! * `BlockTemplate` constructs a single-output full-reward coinbase paying
//!   the full consensus block subsidy to the miner,
//! * `BlockTemplate::validate_coinbase_treasury` accepts fair-launch single-output
//!   coinbases, rejects empty coinbases, and still rejects inflated coinbases
//!   whose total outputs exceed `expected_reward`,
//! * The preserved P2WSH treasury script helpers strictly validate 34-byte
//!   SegWit v0 scripts and reject legacy ASCII placeholders or cross-network scripts.

use async_trait::async_trait;
use miner::mining::template::{BlockTemplate, MempoolInterface, TreasuryAllocationConfig};
use supernova_core::config::NetworkType;
use supernova_core::governance::{
    treasury_script_pubkey, validate_treasury_script, MAINNET_TREASURY_PENDING_GENESIS,
    TREASURY_ALLOCATION_PERCENT, TREASURY_SCRIPT_LEN,
};
use supernova_core::types::transaction::{
    Transaction, TransactionInput, TransactionOutput,
};

struct EmptyMempool;

#[async_trait]
impl MempoolInterface for EmptyMempool {
    async fn get_transactions(&self, _max_size: usize) -> Vec<Transaction> {
        Vec::new()
    }
}

fn coinbase_input() -> TransactionInput {
    TransactionInput::new([0u8; 32], 0xffffffff, vec![], 0)
}

#[test]
fn treasury_allocation_constant_matches_fair_launch_zero_tax() {
    assert_eq!(
        TREASURY_ALLOCATION_PERCENT, 0,
        "fair-launch mainnet mandates 0% protocol coinbase tax",
    );
    assert_eq!(
        TreasuryAllocationConfig::TREASURY_ALLOCATION_PERCENT,
        TREASURY_ALLOCATION_PERCENT,
        "miner and governance must use the same percent constant",
    );
    assert_eq!(TreasuryAllocationConfig::MIN_TREASURY_OUTPUT, 1000);
}

#[tokio::test]
async fn miner_builds_fair_launch_full_reward_coinbase() {
    let reward_script = vec![0xAA, 0xBB, 0xCC];
    let template = BlockTemplate::new(
        1,
        [0u8; 32],
        u32::MAX,
        reward_script.clone(),
        &EmptyMempool,
        1,
        None,
        NetworkType::Regtest,
    )
    .await;

    let block = template.create_block();
    let coinbase = &block.transactions()[0];
    let outputs = coinbase.outputs();
    assert_eq!(
        outputs.len(),
        1,
        "fair-launch coinbase pays 100% of block reward to miner in a single output",
    );

    let expected_subsidy = supernova_core::types::block_subsidy(1);
    assert_eq!(outputs[0].amount(), expected_subsidy);
    assert_eq!(outputs[0].pub_key_script, reward_script);
    assert!(
        BlockTemplate::validate_coinbase_treasury(coinbase, expected_subsidy, NetworkType::Regtest)
            .is_ok(),
    );
}

#[test]
fn validator_accepts_full_miner_reward_coinbase() {
    let reward = 5_000_000_000u64;
    let coinbase = Transaction::new(
        1,
        vec![coinbase_input()],
        vec![TransactionOutput::new(reward, vec![0x01, 0x02, 0x03])],
        0,
    );
    assert!(
        BlockTemplate::validate_coinbase_treasury(&coinbase, reward, NetworkType::Mainnet).is_ok(),
    );
}

#[test]
fn validator_rejects_empty_coinbase() {
    let coinbase = Transaction::new(1, vec![coinbase_input()], vec![], 0);
    let err = BlockTemplate::validate_coinbase_treasury(&coinbase, 5_000_000_000, NetworkType::Mainnet)
        .expect_err("empty coinbase must be rejected");
    assert!(err.contains("no outputs"), "unexpected error: {}", err);
}

#[test]
fn validator_rejects_inflated_total() {
    // Total outputs exceed the advertised reward — classic value creation.
    let reward = 5_000_000_000u64;
    let coinbase = Transaction::new(
        1,
        vec![coinbase_input()],
        vec![
            TransactionOutput::new(reward, vec![0x01, 0x02, 0x03]),
            TransactionOutput::new(1, vec![0x04, 0x05, 0x06]),
        ],
        0,
    );
    let err = BlockTemplate::validate_coinbase_treasury(&coinbase, reward, NetworkType::Mainnet)
        .expect_err("inflation must be rejected");
    assert!(
        err.contains("exceed expected reward"),
        "unexpected error: {}",
        err
    );
}

#[test]
fn validator_tolerates_dust_rewards() {
    let dust_reward = 500u64;
    let coinbase = Transaction::new(
        1,
        vec![coinbase_input()],
        vec![TransactionOutput::new(dust_reward, vec![0xAA])],
        0,
    );
    assert!(
        BlockTemplate::validate_coinbase_treasury(&coinbase, dust_reward, NetworkType::Testnet)
            .is_ok(),
    );
}

#[test]
fn p2wsh_treasury_script_helpers_remain_strict() {
    let testnet = treasury_script_pubkey(NetworkType::Testnet);
    assert_eq!(testnet.len(), TREASURY_SCRIPT_LEN);
    assert_eq!(testnet[0], 0x00);
    assert_eq!(testnet[1], 0x20);
    assert!(validate_treasury_script(&testnet, NetworkType::Testnet).is_ok());
    assert!(validate_treasury_script(&testnet, NetworkType::Regtest).is_err());
    assert!(validate_treasury_script(b"TREASURY_PLACEHOLDER_ADDRESS", NetworkType::Testnet).is_err());
}

#[test]
fn mainnet_pending_sentinel_script_is_distinct() {
    let mainnet = treasury_script_pubkey(NetworkType::Mainnet);
    assert_eq!(&mainnet[2..], &MAINNET_TREASURY_PENDING_GENESIS);
    assert_ne!(mainnet, treasury_script_pubkey(NetworkType::Testnet));
    assert_ne!(mainnet, treasury_script_pubkey(NetworkType::Regtest));
}
