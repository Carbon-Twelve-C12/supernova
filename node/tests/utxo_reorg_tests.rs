//! UTXO Reorganization Tests
//!
//! Comprehensive test suite for chain reorganization UTXO handling.
//! These tests verify that UTXOs are correctly restored and removed during reorgs
//! under real PoW, merkle-root, difficulty, value-conservation, and PQC signature rules.

use node::storage::{persistence::ChainState, BlockchainDB};
use std::sync::{Arc, OnceLock};
use supernova_core::consensus::capabilities::NetworkProfile;
use supernova_core::consensus::chain_params::ChainParams;
use supernova_core::crypto::quantum::{QuantumKeyPair, QuantumParameters, QuantumScheme};
use supernova_core::types::block::Block;
use supernova_core::types::transaction::{
    SignatureSchemeType, Transaction, TransactionInput, TransactionOutput, TransactionSignatureData,
};
use supernova_core::types::witness_program::OutputDescriptor;
use tempfile::tempdir;

const REGTEST_BITS: u32 = 0x207f_ffff;
const COINBASE_REWARD: u64 = 5_000_000_000;

/// Cached ML-DSA-65 owner keypair and the output script it controls.
fn test_owner() -> &'static (QuantumKeyPair, Vec<u8>) {
    static OWNER: OnceLock<(QuantumKeyPair, Vec<u8>)> = OnceLock::new();
    OWNER.get_or_init(|| {
        let kp = QuantumKeyPair::generate(QuantumParameters {
            scheme: QuantumScheme::Dilithium,
            security_level: 3,
        })
        .expect("test keypair");
        let script = OutputDescriptor::p2pq_mldsa65(&kp.public_key).unwrap().to_script_pubkey();
        (kp, script)
    })
}

/// Mine a regtest block until it satisfies PoW, then verify full structural validation once.
fn mine(mut block: Block) -> Block {
    while !block.verify_proof_of_work() {
        block.increment_nonce();
    }
    assert!(
        block.validate(),
        "mined regtest block failed full consensus structural validation"
    );
    block
}

/// Build a coinbase transaction with canonical BIP-34 `height` and a unique `tag`
/// paying `COINBASE_REWARD` to `test_owner()`.
fn unique_coinbase(height: u64, tag: u64) -> Transaction {
    let (_, owner_script) = test_owner();
    let mut script = supernova_core::types::coinbase::encode_height(height);
    script.extend_from_slice(&tag.to_le_bytes());
    let input = TransactionInput::new([0u8; 32], 0xffff_ffff, script, 0xffff_ffff);
    let output = TransactionOutput::new(COINBASE_REWARD, owner_script.clone());
    Transaction::new(1, vec![input], vec![output], 0)
}

/// Build a validly mined regtest block containing `transactions` (first must be coinbase).
/// Automatically attaches the canonical BIP-141 SegWit witness commitment to the coinbase
/// whenever any non-coinbase transaction carries PQ signatures or witnesses.
fn mined_block(prev_hash: [u8; 32], mut transactions: Vec<Transaction>) -> Block {
    let provisional = Block::new_with_params(1, prev_hash, transactions.clone(), REGTEST_BITS);
    let block = if provisional.has_witness_transactions() {
        let witness_nonce = [0u8; 32];
        let commitment_script = provisional.witness_commitment_script(&witness_nonce);
        let old_cb = &transactions[0];
        let old_in = &old_cb.inputs()[0];
        let mut new_outputs = old_cb.outputs().to_vec();
        new_outputs.push(TransactionOutput::new(0, commitment_script));
        let new_cb = Transaction::new(
            2,
            vec![TransactionInput::new_with_witness(
                old_in.prev_tx_hash(),
                old_in.prev_output_index(),
                old_in.script_sig().to_vec(),
                old_in.sequence(),
                vec![witness_nonce.to_vec()],
            )],
            new_outputs,
            old_cb.lock_time(),
        );
        transactions[0] = new_cb;
        Block::new_with_params(2, prev_hash, transactions, REGTEST_BITS)
    } else {
        provisional
    };
    mine(block)
}

/// Create a validly signed transaction spending `(prev_tx_hash, prev_vout)`, which pays
/// `prev_value` to the test owner.
fn create_signed_spend(
    prev_tx_hash: [u8; 32],
    prev_vout: u32,
    prev_value: u64,
    output_value: u64,
) -> Transaction {
    let (owner, owner_script) = test_owner();
    let input = TransactionInput::new(prev_tx_hash, prev_vout, vec![], 0xffff_ffff);
    let output = TransactionOutput::new(output_value, owner_script.clone());
    let mut tx = Transaction::new(2, vec![input], vec![output], 0);
    let spent = [TransactionOutput::new(prev_value, owner_script.clone())];
    let message = tx.signature_hash(NetworkProfile::Regtest, &spent).expect("sighash");
    let sig = owner.sign(&message).expect("sign test tx");
    tx.set_signature_data(TransactionSignatureData {
        scheme: SignatureSchemeType::Dilithium,
        security_level: owner.parameters.security_level,
        data: sig,
        public_key: owner.public_key.clone(),
    });
    tx
}

/// Seed a valid shared prefix `g0(height 0) <- a1(height 1)` in `db` and return
/// `(ChainState, a1_block)` ready for height >= 2 extensions and reorgs off `a1`.
///
/// Height 0 carries the testnet genesis checkpoint, which other blocks fail, so tests
/// fork off height 1 or deeper.
fn setup_regtest_chain() -> Result<(tempfile::TempDir, Arc<BlockchainDB>, ChainState, Block), Box<dyn std::error::Error>> {
    let temp_dir = tempdir()?;
    let db = Arc::new(BlockchainDB::new(temp_dir.path())?);

    let mut g0 = mined_block([0u8; 32], vec![unique_coinbase(0, 10_000)]);
    g0.set_height(0);
    let g0 = mine(g0);
    let g0_hash = g0.hash();
    db.store_block(&g0_hash, &bincode::serialize(&g0)?)?;

    let mut a1 = mined_block(g0_hash, vec![unique_coinbase(1, 10_001)]);
    a1.set_height(1);
    let a1 = mine(a1);
    let a1_hash = a1.hash();
    db.store_block(&a1_hash, &bincode::serialize(&a1)?)?;

    // Persist a1's coinbase output into the UTXO set so spending tests can spend it.
    let a1_cb = &a1.transactions()[0];
    db.store_utxo(
        &a1_cb.hash(),
        0,
        &bincode::serialize(&a1_cb.outputs()[0])?,
    )?;

    db.store_block_height_index(0, &g0_hash)?;
    db.store_block_height_index(1, &a1_hash)?;
    db.set_metadata(b"genesis_hash", &g0_hash)?;
    db.set_metadata(b"height", &1u64.to_be_bytes())?;
    db.set_metadata(b"best_hash", &a1_hash)?;

    let chain_state = ChainState::with_params(db.clone(), ChainParams::regtest())?;
    Ok((temp_dir, db, chain_state, a1))
}

#[tokio::test]
async fn test_simple_2_block_reorg() -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, db, mut chain_state, a1) = setup_regtest_chain()?;

    // Chain A: a1 -> a2 -> a3 (height 3)
    let a2 = mined_block(a1.hash(), vec![unique_coinbase(2, 102)]);
    let a3 = mined_block(a2.hash(), vec![unique_coinbase(3, 103)]);
    let a2_cb = a2.transactions()[0].hash();
    let a3_cb = a3.transactions()[0].hash();
    chain_state.add_block(&a2).await?;
    chain_state.add_block(&a3).await?;

    assert_eq!(chain_state.get_height(), 3);
    assert_eq!(chain_state.get_best_block_hash(), a3.hash());
    assert!(db.get_utxo(&a2_cb, 0)?.is_some());
    assert!(db.get_utxo(&a3_cb, 0)?.is_some());

    // Competing Chain B off a1: b2 -> b3 -> b4 (height 4, strictly more cumulative work)
    let b2 = mined_block(a1.hash(), vec![unique_coinbase(2, 202)]);
    let b3 = mined_block(b2.hash(), vec![unique_coinbase(3, 203)]);
    let b4 = mined_block(b3.hash(), vec![unique_coinbase(4, 204)]);
    let b2_cb = b2.transactions()[0].hash();
    let b4_cb = b4.transactions()[0].hash();
    chain_state.add_block(&b2).await?;
    chain_state.add_block(&b3).await?;
    chain_state.add_block(&b4).await?;

    assert_eq!(chain_state.get_height(), 4);
    assert_eq!(chain_state.get_best_block_hash(), b4.hash());

    // Verify UTXO set switched atomically
    assert!(db.get_utxo(&a2_cb, 0)?.is_none());
    assert!(db.get_utxo(&a3_cb, 0)?.is_none());
    assert!(db.get_utxo(&b2_cb, 0)?.is_some());
    assert!(db.get_utxo(&b4_cb, 0)?.is_some());

    Ok(())
}

#[tokio::test]
async fn test_5_block_reorg_with_spending() -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, db, mut chain_state, a1) = setup_regtest_chain()?;

    // Chain A: 5 blocks after a1 (heights 2..=6)
    let mut prev = a1.clone();
    let mut chain_a_cbs = Vec::new();
    for i in 0..5u64 {
        let block = mined_block(prev.hash(), vec![unique_coinbase(2 + i, 300 + i)]);
        chain_a_cbs.push(block.transactions()[0].hash());
        chain_state.add_block(&block).await?;
        prev = block;
    }
    assert_eq!(chain_state.get_height(), 6);

    // Competing Chain B: 6 blocks after a1 (heights 2..=7)
    let mut prev_b = a1.clone();
    let mut chain_b_cbs = Vec::new();
    for i in 0..6u64 {
        let block = mined_block(prev_b.hash(), vec![unique_coinbase(2 + i, 400 + i)]);
        chain_b_cbs.push(block.transactions()[0].hash());
        chain_state.add_block(&block).await?;
        prev_b = block;
    }

    assert_eq!(chain_state.get_height(), 7);
    assert_eq!(chain_state.get_best_block_hash(), prev_b.hash());
    for cb in &chain_a_cbs {
        assert!(db.get_utxo(cb, 0)?.is_none());
    }
    for cb in &chain_b_cbs {
        assert!(db.get_utxo(cb, 0)?.is_some());
    }

    Ok(())
}

#[tokio::test]
async fn test_reorg_coinbase_handling() -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, db, mut chain_state, a1) = setup_regtest_chain()?;

    // Build 3 blocks on Chain A
    let mut prev = a1.clone();
    let mut a_cbs = Vec::new();
    for i in 0..3u64 {
        let block = mined_block(prev.hash(), vec![unique_coinbase(2 + i, 500 + i)]);
        a_cbs.push(block.transactions()[0].hash());
        chain_state.add_block(&block).await?;
        prev = block;
    }

    // Competing Chain B (4 blocks off a1) replaces Chain A coinbases
    let mut prev_b = a1.clone();
    let mut b_cbs = Vec::new();
    for i in 0..4u64 {
        let block = mined_block(prev_b.hash(), vec![unique_coinbase(2 + i, 600 + i)]);
        b_cbs.push(block.transactions()[0].hash());
        chain_state.add_block(&block).await?;
        prev_b = block;
    }

    assert_eq!(chain_state.get_height(), 5);
    for cb in &a_cbs {
        assert!(db.get_utxo(cb, 0)?.is_none(), "old coinbase must be unwound");
    }
    for cb in &b_cbs {
        assert!(db.get_utxo(cb, 0)?.is_some(), "new coinbase must exist");
    }

    Ok(())
}

#[tokio::test]
async fn test_deep_reorg() -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, db, mut chain_state, a1) = setup_regtest_chain()?;

    // Build a 6-block Chain A
    let mut prev = a1.clone();
    let mut a_cbs = Vec::new();
    for i in 0..6u64 {
        let block = mined_block(prev.hash(), vec![unique_coinbase(2 + i, 700 + i)]);
        a_cbs.push(block.transactions()[0].hash());
        chain_state.add_block(&block).await?;
        prev = block;
    }
    assert_eq!(chain_state.get_height(), 7);

    // Competing 7-block Chain B off a1 (fork distance = 6, right at the consensus ceiling)
    let mut prev_b = a1.clone();
    let mut b_cbs = Vec::new();
    for i in 0..7u64 {
        let block = mined_block(prev_b.hash(), vec![unique_coinbase(2 + i, 800 + i)]);
        b_cbs.push(block.transactions()[0].hash());
        chain_state.add_block(&block).await?;
        prev_b = block;
    }

    assert_eq!(chain_state.get_height(), 8);
    assert_eq!(chain_state.get_best_block_hash(), prev_b.hash());
    for cb in &a_cbs {
        assert!(db.get_utxo(cb, 0)?.is_none());
    }
    for cb in &b_cbs {
        assert!(db.get_utxo(cb, 0)?.is_some());
    }

    Ok(())
}

#[tokio::test]
async fn test_reorg_prevents_double_spend() -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, db, mut chain_state, a1) = setup_regtest_chain()?;
    let a1_cb_hash = a1.transactions()[0].hash();

    // Chain A height 2: coinbase-only block a2 (a1's coinbase still unspent)
    let a2 = mined_block(a1.hash(), vec![unique_coinbase(2, 900)]);
    chain_state.add_block(&a2).await?;

    // Competing Chain B height 2: b2 spends a1's coinbase -> 4_800_000_000 (equal work, stored as fork)
    let spend_b = create_signed_spend(a1_cb_hash, 0, COINBASE_REWARD, 4_800_000_000);
    let spend_b_hash = spend_b.hash();
    let b2 = mined_block(a1.hash(), vec![unique_coinbase(2, 902), spend_b]);
    chain_state.add_block(&b2).await?;

    // Chain A height 3: a3 spends the SAME a1 coinbase -> 4_999_000_000 on main chain
    let spend_a = create_signed_spend(a1_cb_hash, 0, COINBASE_REWARD, 4_999_000_000);
    let spend_a_hash = spend_a.hash();
    let a3 = mined_block(a2.hash(), vec![unique_coinbase(3, 901), spend_a]);
    chain_state.add_block(&a3).await?;
    assert!(db.get_utxo(&a1_cb_hash, 0)?.is_none());
    assert!(db.get_utxo(&spend_a_hash, 0)?.is_some());

    // Chain B extends to height 4 (b3 -> b4), winning the reorg and unwinding a3/spend_a
    let b3 = mined_block(b2.hash(), vec![unique_coinbase(3, 903)]);
    let b4 = mined_block(b3.hash(), vec![unique_coinbase(4, 904)]);
    chain_state.add_block(&b3).await?;
    chain_state.add_block(&b4).await?;

    assert_eq!(chain_state.get_height(), 4);
    assert_eq!(chain_state.get_best_block_hash(), b4.hash());

    // Verify only spend_b exists; a1_cb remains spent and spend_a is unwound
    assert!(db.get_utxo(&a1_cb_hash, 0)?.is_none());
    assert!(db.get_utxo(&spend_a_hash, 0)?.is_none());
    let b_out = db.get_utxo(&spend_b_hash, 0)?.expect("spend_b output present");
    assert_eq!(b_out.value(), 4_800_000_000);

    // Attempting to double-spend a1_cb again on the winning branch must fail
    let double_spend = create_signed_spend(a1_cb_hash, 0, COINBASE_REWARD, 4_700_000_000);
    let b5_evil = mined_block(b4.hash(), vec![unique_coinbase(5, 905), double_spend]);
    assert!(chain_state.add_block(&b5_evil).await.is_err());

    Ok(())
}

#[tokio::test]
async fn test_get_output_from_disconnected_block() -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, db, mut chain_state, a1) = setup_regtest_chain()?;
    let a1_cb_hash = a1.transactions()[0].hash();

    // Chain A: a2 spends a1's coinbase, a3 extends
    let spend_a = create_signed_spend(a1_cb_hash, 0, COINBASE_REWARD, 4_990_000_000);
    let spend_a_hash = spend_a.hash();
    let a2 = mined_block(a1.hash(), vec![unique_coinbase(2, 1002), spend_a]);
    let a3 = mined_block(a2.hash(), vec![unique_coinbase(3, 1003)]);
    chain_state.add_block(&a2).await?;
    chain_state.add_block(&a3).await?;
    assert!(db.get_utxo(&a1_cb_hash, 0)?.is_none());

    // Competing Chain B does NOT spend a1's coinbase -> disconnecting a2 must restore a1's UTXO
    let b2 = mined_block(a1.hash(), vec![unique_coinbase(2, 1102)]);
    let b3 = mined_block(b2.hash(), vec![unique_coinbase(3, 1103)]);
    let b4 = mined_block(b3.hash(), vec![unique_coinbase(4, 1104)]);
    chain_state.add_block(&b2).await?;
    chain_state.add_block(&b3).await?;
    chain_state.add_block(&b4).await?;

    assert_eq!(chain_state.get_height(), 4);
    assert!(db.get_utxo(&spend_a_hash, 0)?.is_none());
    let restored = db
        .get_utxo(&a1_cb_hash, 0)?
        .expect("a1 coinbase UTXO must be restored when a2 is disconnected");
    assert_eq!(restored.value(), COINBASE_REWARD);

    Ok(())
}

#[tokio::test]
async fn test_empty_block_reorg() -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, db, mut chain_state, a1) = setup_regtest_chain()?;

    // Chain A: single coinbase-only block a2
    let a2 = mined_block(a1.hash(), vec![unique_coinbase(2, 1202)]);
    let a2_cb = a2.transactions()[0].hash();
    chain_state.add_block(&a2).await?;
    assert_eq!(chain_state.get_height(), 2);

    // Chain B: two coinbase-only blocks b2 -> b3
    let b2 = mined_block(a1.hash(), vec![unique_coinbase(2, 1203)]);
    let b3 = mined_block(b2.hash(), vec![unique_coinbase(3, 1204)]);
    let b3_cb = b3.transactions()[0].hash();
    chain_state.add_block(&b2).await?;
    chain_state.add_block(&b3).await?;

    assert_eq!(chain_state.get_height(), 3);
    assert!(db.get_utxo(&a2_cb, 0)?.is_none());
    assert!(db.get_utxo(&b3_cb, 0)?.is_some());

    Ok(())
}

#[tokio::test]
async fn test_transaction_chain_reorg() -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, db, mut chain_state, a1) = setup_regtest_chain()?;
    let a1_cb_hash = a1.transactions()[0].hash();

    // Block a2 spends a1's coinbase
    let spend1 = create_signed_spend(a1_cb_hash, 0, COINBASE_REWARD, 4_990_000_000);
    let spend1_hash = spend1.hash();
    let a2 = mined_block(a1.hash(), vec![unique_coinbase(2, 1302), spend1]);
    chain_state.add_block(&a2).await?;

    // Block a3 spends spend1's output (chained spend across blocks)
    let spend2 = create_signed_spend(spend1_hash, 0, 4_990_000_000, 4_980_000_000);
    let spend2_hash = spend2.hash();
    let a3 = mined_block(a2.hash(), vec![unique_coinbase(3, 1303), spend2]);
    chain_state.add_block(&a3).await?;
    assert_eq!(chain_state.get_height(), 3);
    assert!(db.get_utxo(&spend2_hash, 0)?.is_some());

    // Competing 3-block Chain B off a1 unwinds both spend2 and spend1 and restores a1's coinbase
    let b2 = mined_block(a1.hash(), vec![unique_coinbase(2, 1402)]);
    let b3 = mined_block(b2.hash(), vec![unique_coinbase(3, 1403)]);
    let b4 = mined_block(b3.hash(), vec![unique_coinbase(4, 1404)]);
    chain_state.add_block(&b2).await?;
    chain_state.add_block(&b3).await?;
    chain_state.add_block(&b4).await?;

    assert_eq!(chain_state.get_height(), 4);
    assert!(db.get_utxo(&spend2_hash, 0)?.is_none());
    assert!(db.get_utxo(&spend1_hash, 0)?.is_none());
    assert!(db.get_utxo(&a1_cb_hash, 0)?.is_some());

    Ok(())
}

#[tokio::test]
async fn test_reorg_preserves_wallet_balance() -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, db, mut chain_state, a1) = setup_regtest_chain()?;

    // Chain A: 3 blocks after a1
    let mut prev = a1.clone();
    let mut a_cbs = Vec::new();
    for i in 0..3u64 {
        let block = mined_block(prev.hash(), vec![unique_coinbase(2 + i, 1500 + i)]);
        a_cbs.push(block.transactions()[0].hash());
        chain_state.add_block(&block).await?;
        prev = block;
    }

    // Chain B: 4 blocks after a1 -> expected active coinbase UTXOs = a1 + 4 b-blocks = 5 * COINBASE_REWARD
    let mut prev_b = a1.clone();
    let mut b_cbs = Vec::new();
    for i in 0..4u64 {
        let block = mined_block(prev_b.hash(), vec![unique_coinbase(2 + i, 1600 + i)]);
        b_cbs.push(block.transactions()[0].hash());
        chain_state.add_block(&block).await?;
        prev_b = block;
    }

    let mut active_balance = db.get_utxo(&a1.transactions()[0].hash(), 0)?.map_or(0, |o| o.value());
    for cb in &b_cbs {
        active_balance += db.get_utxo(cb, 0)?.map_or(0, |o| o.value());
    }
    for cb in &a_cbs {
        assert!(db.get_utxo(cb, 0)?.is_none());
    }
    assert_eq!(active_balance, 5 * COINBASE_REWARD);

    Ok(())
}

#[tokio::test]
async fn test_unrequested_cheap_fork_far_below_the_tip_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, _db, mut chain_state, a1) = setup_regtest_chain()?;

    // Advance Chain A 102 blocks past a1.
    let mut prev = a1.clone();
    for i in 0..102u64 {
        let block = mined_block(prev.hash(), vec![unique_coinbase(2 + i, 1700 + i)]);
        chain_state.add_block(&block).await?;
        prev = block;
    }
    let tip_before = chain_state.get_best_block_hash();
    assert_eq!(chain_state.get_height(), 103);

    // Nobody asked for this block, and its branch has far less work, so it is not worth storing.
    // A heavier branch wins at any depth: `most_work_wins_at_any_depth` in persistence.rs.
    let deep_fork_block = mined_block(a1.hash(), vec![unique_coinbase(2, 1900)]);
    let result = chain_state.add_block(&deep_fork_block).await;
    assert!(result.is_err(), "a cheap fork far below the tip must be refused");
    assert_eq!(chain_state.get_height(), 103);
    assert_eq!(chain_state.get_best_block_hash(), tip_before);

    Ok(())
}
