//! Live on-chain end-to-end verification tool for `v3` Timelocked Recovery Vaults.
//!
//! Exercises all three security guarantees against a live testnet `supernova-node`:
//! 1. Premature hot ML-DSA-87 spend (including forged `utxo_confirm_height = 0`) is REJECTED.
//! 2. Immediate 0-delay offline SLH-DSA-256s `RecoverySweep` is ACCEPTED & CONFIRMED.
//! 3. Hot ML-DSA-87 spend after `delay_blocks` elapses is ACCEPTED & CONFIRMED.

use clap::Parser;
use rand::RngCore;
use serde::Deserialize;
use serde_json::{json, Value};
use supernova_core::consensus::capabilities::NetworkProfile;
use supernova_core::crypto::quantum::{MLDSAPrivateKey, MLDSASecurityLevel, SlhDsaVaultKeyPair};
use supernova_core::types::transaction::{
    SignatureSchemeType, Transaction, TransactionInput, TransactionOutput,
};
use supernova_core::types::witness_program::{
    vault_hot_sighash, vault_recovery_sighash, OutputDescriptor, VaultSpendPath, VaultSpendWitness,
};
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(name = "test-v3-vault", about = "Live testnet v3 Recovery Vault verifier")]
struct Cli {
    #[arg(long, default_value = "http://127.0.0.1:8332")]
    rpc_url: String,
    #[arg(long, env = "SUPERNOVA_API_KEY", hide_env_values = true)]
    api_key: String,
}

#[derive(Debug, Deserialize)]
struct JsonRpcResponse {
    result: Option<Value>,
    error: Option<JsonRpcErrorObj>,
}

#[derive(Debug, Deserialize)]
struct JsonRpcErrorObj {
    code: i32,
    message: String,
}

async fn rpc(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let resp = client
        .post(url)
        .bearer_auth(api_key)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
        .send()
        .await
        .map_err(|e| format!("HTTP error ({method}): {e}"))?;
    if resp.status().is_redirection() {
        return Err(format!(
            "{url} answered with a redirect (HTTP {}), which is not followed; pass the final --rpc-url",
            resp.status()
        ));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| format!("Body error ({method}): {e}"))?;
    let parsed: JsonRpcResponse =
        serde_json::from_str(&body).map_err(|e| format!("JSON error ({method}): {e} ({body})"))?;
    if let Some(err) = parsed.error {
        return Err(format!("RPC {} ({method}): {}", err.code, err.message));
    }
    Ok(parsed.result.unwrap_or(Value::Null))
}

fn find_vout_for_script(raw_tx_hex: &str, expected_script: &[u8]) -> Result<(u32, u64), String> {
    let bytes = hex::decode(raw_tx_hex).map_err(|e| format!("raw tx hex decode: {e}"))?;
    let tx: Transaction = bincode::deserialize(&bytes).map_err(|e| format!("tx decode: {e}"))?;
    for (idx, out) in tx.outputs().iter().enumerate() {
        if out.script_pubkey() == expected_script {
            return Ok((idx as u32, out.value()));
        }
    }
    Err("Matching v3 vault output not found in funding transaction".to_string())
}

fn decode_txid(hex_str: &str) -> Result<[u8; 32], String> {
    let bytes = hex::decode(hex_str).map_err(|e| format!("txid hex: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| "txid must be 32 bytes".to_string())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        // The API key is meant for the configured server only.
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    let mut seed_hot = [0u8; 32];
    let mut seed_rec = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut seed_hot);
    rand::rngs::OsRng.fill_bytes(&mut seed_rec);

    let hot_kp = MLDSAPrivateKey::from_seed(&seed_hot, MLDSASecurityLevel::Level5);
    let rec_kp = SlhDsaVaultKeyPair::from_seed(&seed_rec);
    let hot_pk = hot_kp.public_key().bytes.clone();
    let rec_pk = rec_kp.public_key.clone();

    let delay_blocks: u32 = 2;
    let vault_desc = OutputDescriptor::p2pq_recovery_vault(delay_blocks, &hot_pk, &rec_pk)
        .map_err(|e| format!("vault descriptor: {e}"))?;
    let vault_addr = vault_desc
        .to_bech32m("nova")
        .map_err(|e| format!("vault bech32m: {e}"))?;
    let vault_script = vault_desc.to_script_pubkey();

    let dest_desc = OutputDescriptor::p2pq_mldsa87(&hot_pk)
        .map_err(|e| format!("dest descriptor: {e}"))?;
    let cold_dest_desc = OutputDescriptor::p2pq_slhdsa_cold_vault(&rec_pk)
        .map_err(|e| format!("cold dest descriptor: {e}"))?;

    println!("=== Live v3 Timelocked Recovery Vault Verification ===");
    println!("v3 Vault Bech32m address (delay={delay_blocks} blocks): {vault_addr}");

    // 1. Fund Vault A (hot timelock test) and Vault B (0-delay SLH-DSA recovery sweep test)
    let fund_a_txid_str = rpc(&client, &cli.rpc_url, &cli.api_key, "sendtoaddress", json!([vault_addr, 2.0, "v3 vault A"]))
        .await?
        .as_str()
        .ok_or("missing fund_a txid")?
        .to_string();
    println!("[1/5] Funded Vault A (2.0 NOVA): txid={fund_a_txid_str}");

    // Confirm Vault A in 1 block so Vault B uses a clean UTXO too
    let blk_fund_a = rpc(&client, &cli.rpc_url, &cli.api_key, "generate", json!([1])).await?;
    let confirm_height_a = rpc(&client, &cli.rpc_url, &cli.api_key, "getblockcount", json!([]))
        .await?
        .as_u64()
        .ok_or("missing height")?;
    println!("      Vault A confirmed at height #{confirm_height_a} ({blk_fund_a})");

    let fund_b_txid_str = rpc(&client, &cli.rpc_url, &cli.api_key, "sendtoaddress", json!([vault_addr, 2.0, "v3 vault B"]))
        .await?
        .as_str()
        .ok_or("missing fund_b txid")?
        .to_string();
    println!("[2/5] Funded Vault B (2.0 NOVA): txid={fund_b_txid_str}");
    let blk_fund_b = rpc(&client, &cli.rpc_url, &cli.api_key, "generate", json!([1])).await?;
    let confirm_height_b = rpc(&client, &cli.rpc_url, &cli.api_key, "getblockcount", json!([]))
        .await?
        .as_u64()
        .ok_or("missing height")?;
    println!("      Vault B confirmed at height #{confirm_height_b} ({blk_fund_b})");

    let raw_a = rpc(&client, &cli.rpc_url, &cli.api_key, "getrawtransaction", json!([fund_a_txid_str, false]))
        .await?
        .as_str()
        .ok_or("missing raw_a")?
        .to_string();
    let raw_b = rpc(&client, &cli.rpc_url, &cli.api_key, "getrawtransaction", json!([fund_b_txid_str, false]))
        .await?
        .as_str()
        .ok_or("missing raw_b")?
        .to_string();

    let (vout_a, val_a) = find_vout_for_script(&raw_a, &vault_script)?;
    let (vout_b, val_b) = find_vout_for_script(&raw_b, &vault_script)?;
    let spent_a = [TransactionOutput::new(val_a, vault_script.clone())];
    let spent_b = [TransactionOutput::new(val_b, vault_script.clone())];
    let chain = rpc(&client, &cli.rpc_url, &cli.api_key, "getblockchaininfo", json!([])).await?;
    let chain = chain["chain"].as_str().ok_or("missing chain name")?;
    // Like the node, treat every private chain as a regtest network.
    let network = NetworkProfile::from_chain_id(chain).unwrap_or(NetworkProfile::Regtest);
    let txid_a = decode_txid(&fund_a_txid_str)?;
    let txid_b = decode_txid(&fund_b_txid_str)?;

    // 2. Test PREMATURE hot ML-DSA-87 spend of Vault B (confirm_height_b, current height = confirm_height_b,
    //    delay = 2, even with forged utxo_confirm_height = 0!) -> MUST FAIL CLOSED!
    let mut premature_hot_tx = Transaction::new(
        2,
        vec![TransactionInput::new(txid_b, vout_b, vec![], 0xffff_ffff)],
        vec![TransactionOutput::new(val_b - 5_000_000, dest_desc.to_script_pubkey())],
        0,
    );
    let premature_sig = hot_kp
        .sign(&vault_hot_sighash(&premature_hot_tx.signature_hash(network, &spent_b)?))
        .map_err(|e| format!("hot sign: {e}"))?;
    let premature_witness = VaultSpendWitness {
        path: VaultSpendPath::HotTimelockedSpend {
            utxo_confirm_height: 0, // Attempt forged height 0!
        },
        hot_pubkey: hot_pk.clone(),
        recovery_pubkey: rec_pk.clone(),
        signer_scheme: SignatureSchemeType::Dilithium,
        signer_security_level: 5,
        signature: premature_sig.bytes,
    };
    premature_hot_tx.inputs_mut()[0].set_witness(vec![premature_witness.encode()?]);
    let premature_hex = hex::encode(bincode::serialize(&premature_hot_tx)?);

    match rpc(&client, &cli.rpc_url, &cli.api_key, "sendrawtransaction", json!([premature_hex])).await {
        Ok(val) => {
            return Err(format!("SECURITY FAILURE: premature hot spend was accepted: {val}").into());
        }
        Err(err) => {
            println!("[3/5] PASS — Premature hot spend (with forged height=0) REJECTED as required: {err}");
        }
    }

    // 3. Test 0-DELAY offline SLH-DSA-256s RecoverySweep of Vault B IMMEDIATELY at height confirm_height_b!
    let mut rec_tx = Transaction::new(
        2,
        vec![TransactionInput::new(txid_b, vout_b, vec![], 0xffff_ffff)],
        vec![TransactionOutput::new(val_b - 15_000_000, cold_dest_desc.to_script_pubkey())],
        0,
    );
    let rec_sighash = vault_recovery_sighash(&rec_tx.signature_hash(network, &spent_b)?);
    let rec_sig = rec_kp
        .sign(&rec_sighash)
        .map_err(|e| format!("slh-dsa sign: {e}"))?;
    let rec_witness = VaultSpendWitness {
        path: VaultSpendPath::RecoverySweep,
        hot_pubkey: hot_pk.clone(),
        recovery_pubkey: rec_pk.clone(),
        signer_scheme: SignatureSchemeType::SlhDsaVault,
        signer_security_level: 5,
        signature: rec_sig,
    };
    rec_tx.inputs_mut()[0].set_witness(vec![rec_witness.encode()?]);
    let rec_hex = hex::encode(bincode::serialize(&rec_tx)?);

    let rec_txid = rpc(&client, &cli.rpc_url, &cli.api_key, "sendrawtransaction", json!([rec_hex])).await?;
    let rec_blk = rpc(&client, &cli.rpc_url, &cli.api_key, "generate", json!([1])).await?;
    let height_after_rec = rpc(&client, &cli.rpc_url, &cli.api_key, "getblockcount", json!([]))
        .await?
        .as_u64()
        .ok_or("missing height")?;
    println!(
        "[4/5] PASS — 0-delay SLH-DSA-256s RecoverySweep ACCEPTED & CONFIRMED at height #{height_after_rec}! txid={rec_txid} block={rec_blk}"
    );

    // 4. Test MATURED hot ML-DSA-87 spend of Vault A (now current height >= confirm_height_a + 2!)
    let mut hot_tx = Transaction::new(
        2,
        vec![TransactionInput::new(txid_a, vout_a, vec![], 0xffff_ffff)],
        vec![TransactionOutput::new(val_a - 5_000_000, dest_desc.to_script_pubkey())],
        0,
    );
    let hot_sig = hot_kp
        .sign(&vault_hot_sighash(&hot_tx.signature_hash(network, &spent_a)?))
        .map_err(|e| format!("hot sign: {e}"))?;
    let hot_witness = VaultSpendWitness {
        path: VaultSpendPath::HotTimelockedSpend {
            utxo_confirm_height: confirm_height_a,
        },
        hot_pubkey: hot_pk,
        recovery_pubkey: rec_pk,
        signer_scheme: SignatureSchemeType::Dilithium,
        signer_security_level: 5,
        signature: hot_sig.bytes,
    };
    hot_tx.inputs_mut()[0].set_witness(vec![hot_witness.encode()?]);
    let hot_hex = hex::encode(bincode::serialize(&hot_tx)?);

    let hot_txid = rpc(&client, &cli.rpc_url, &cli.api_key, "sendrawtransaction", json!([hot_hex])).await?;
    let hot_blk = rpc(&client, &cli.rpc_url, &cli.api_key, "generate", json!([1])).await?;
    let height_after_hot = rpc(&client, &cli.rpc_url, &cli.api_key, "getblockcount", json!([]))
        .await?
        .as_u64()
        .ok_or("missing height")?;
    println!(
        "[5/5] PASS — Timelocked hot ML-DSA-87 spend ACCEPTED & CONFIRMED at height #{height_after_hot} (confirm_height={confirm_height_a}, delay={delay_blocks})! txid={hot_txid} block={hot_blk}"
    );

    println!("=== ALL v3 RECOVERY VAULT LIVE CHECKS PASSED ===");
    Ok(())
}
