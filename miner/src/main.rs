//! Standalone multi-threaded SHA3-512 PoW CPU miner (`supernova-miner`).
//!
//! Connects to a `supernova-node` JSON-RPC endpoint using BIP-22
//! `getblocktemplate` and `submitblock`, mines over partitioned nonce ranges
//! across OS worker threads, and submits consensus-valid blocks carrying full
//! BIP-141 post-quantum witness commitments.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bincode::Options;
use clap::Parser;
use serde::Deserialize;
use serde_json::{json, Value};
use supernova_core::consensus::difficulty_retarget::{decode_target, RetargetParams};
use supernova_core::types::block::{Block, BlockHeader, MAX_BLOCK_SIZE, MAX_BLOCK_WEIGHT};
use supernova_core::types::transaction::Transaction;
use supernova_core::types::units::block_subsidy;
use supernova_core::types::witness_program::OutputDescriptor;
use tracing::{error, info, warn};

#[derive(Parser, Debug)]
#[command(
    name = "supernova-miner",
    version,
    about = "Standalone SHA3-512 PoW CPU miner for Supernova (getblocktemplate + submitblock)"
)]
struct Cli {
    /// Supernova node JSON-RPC URL
    #[arg(long, env = "SUPERNOVA_RPC_URL", default_value = "http://127.0.0.1:8332")]
    rpc_url: String,

    /// Bearer API key for authenticated JSON-RPC
    #[arg(long, env = "SUPERNOVA_API_KEY", hide_env_values = true)]
    api_key: Option<String>,

    /// Optional Bech32 post-quantum payout address (nova1q...)
    #[arg(long, env = "SUPERNOVA_COINBASE_ADDRESS")]
    address: Option<String>,

    /// Number of CPU worker threads (defaults to logical cores)
    #[arg(long, short = 't')]
    threads: Option<usize>,

    /// Optional maximum number of blocks to mine before exiting (0 = unlimited)
    #[arg(long, default_value_t = 0)]
    max_blocks: u64,

    /// Seconds before refreshing a stale template if no block is found
    #[arg(long, default_value_t = 30)]
    template_refresh_secs: u64,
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

#[derive(Debug, Deserialize)]
struct BlockTemplateRpc {
    version: u32,
    previousblockhash: String,
    merkleroot: String,
    curtime: u64,
    bits: String,
    height: u64,
    payoutaddress: Option<String>,
    coinbasetxn: CoinbaseTxnRpc,
    #[serde(default)]
    transactions: Vec<TemplateTxRpc>,
}

#[derive(Debug, Deserialize)]
struct CoinbaseTxnRpc {
    data: String,
}

#[derive(Debug, Deserialize)]
struct TemplateTxRpc {
    data: String,
}

/// A template holds up to 16 MiB of transactions as hex, plus their descriptions.
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// No network started before its date here: the testnet genesis block, and for mainnet the
/// month in which its genesis block was still to be made.
const EARLIEST_TESTNET_START: u64 = 1_797_984_000;
const EARLIEST_MAINNET_START: u64 = 1_796_083_200;

/// The start of a text that a server chose, short enough to log every few seconds.
fn excerpt(text: &str) -> String {
    const MAX_CHARS: usize = 256;
    match text.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    }
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(12).collect()
}

fn http_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        // The API key and solved blocks are meant for the configured server only.
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

async fn rpc_call(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let mut req = client.post(url).json(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    }));
    if let Some(key) = api_key {
        if !key.trim().is_empty() {
            req = req.bearer_auth(key.trim());
        }
    }

    let mut resp = req
        .send()
        .await
        .map_err(|e| format!("RPC transport error ({method}): {e}"))?;
    let status = resp.status();
    if status.is_redirection() {
        let target = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
            .unwrap_or_default();
        return Err(format!(
            "{url} answered with a redirect to {:?} (HTTP {status}), which is not followed. \
             If you trust that address, pass it as --rpc-url",
            excerpt(&target)
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed to read RPC response ({method}): {e}"))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(format!("RPC response too large ({method})"));
        }
        body.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&body);

    if !status.is_success() {
        return Err(format!("RPC HTTP {status} ({method}): {}", excerpt(&body)));
    }

    let parsed: JsonRpcResponse = serde_json::from_str(&body)
        .map_err(|e| format!("Invalid JSON-RPC response ({method}): {e}"))?;
    if let Some(err) = parsed.error {
        return Err(format!(
            "RPC error {} ({method}): {}",
            err.code,
            excerpt(&err.message)
        ));
    }

    Ok(parsed.result.unwrap_or(Value::Null))
}

fn decode_hash32(hex_str: &str, label: &str) -> Result<[u8; 32], String> {
    let bytes = hex::decode(hex_str).map_err(|e| format!("Invalid {label} hex: {e}"))?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| format!("Invalid {label} length: expected 32 bytes"))?;
    Ok(arr)
}

/// Decode a hex transaction of a template and take its size off `room`, the bytes that are
/// left for the block.
fn decode_transaction(data: &str, label: &str, room: &mut usize) -> Result<Transaction, String> {
    *room = room
        .checked_sub(data.len() / 2)
        .ok_or_else(|| format!("{label} does not fit in a block"))?;
    let bytes = hex::decode(data).map_err(|e| format!("Invalid {label} hex: {e}"))?;
    // The encoding of `bincode::deserialize`, which has no limit.
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .allow_trailing_bytes()
        .with_limit(MAX_BLOCK_SIZE as u64)
        .deserialize(&bytes)
        .map_err(|e| format!("Failed to deserialize {label}: {e}"))
}

fn build_candidate_block(tpl: &BlockTemplateRpc) -> Result<Block, String> {
    let prev_hash = decode_hash32(&tpl.previousblockhash, "previousblockhash")?;
    let merkle_root = decode_hash32(&tpl.merkleroot, "merkleroot")?;
    let bits = u32::from_str_radix(&tpl.bits, 16)
        .map_err(|e| format!("Invalid bits hex '{}': {e}", tpl.bits))?;

    let mut room = MAX_BLOCK_SIZE;
    let coinbase = decode_transaction(&tpl.coinbasetxn.data, "coinbase", &mut room)?;

    let mut txs = Vec::with_capacity(1 + tpl.transactions.len());
    txs.push(coinbase);
    for (idx, item) in tpl.transactions.iter().enumerate() {
        txs.push(decode_transaction(
            &item.data,
            &format!("tx[{idx}]"),
            &mut room,
        )?);
    }

    let header = BlockHeader::new_with_height(
        tpl.version,
        prev_hash,
        merkle_root,
        tpl.curtime,
        bits,
        0,
        tpl.height,
    );
    Ok(Block::new(header, txs))
}

/// Check the consensus rules that need no knowledge of the chain. The network refuses a
/// block that breaks one of them, and the work on it would be lost.
fn check_block(block: &Block) -> Result<(), String> {
    let serialized =
        bincode::serialized_size(block).map_err(|e| format!("cannot measure the template: {e}"))?;
    if block.size() > MAX_BLOCK_SIZE
        || serialized > MAX_BLOCK_SIZE as u64
        || block.block_weight() > MAX_BLOCK_WEIGHT
    {
        return Err("the template is larger than a block may be".to_string());
    }
    if !block.validate_transactions() {
        return Err("the template has an invalid coinbase or transaction".to_string());
    }
    // The header must commit to these transactions and not to others.
    if !block.verify_merkle_root() {
        return Err("the merkle root of the template does not match its transactions".to_string());
    }
    if !block.verify_witness_commitment() {
        return Err("the template does not commit to the signatures it contains".to_string());
    }
    if block.height() > 0 {
        let cb_height = block
            .transactions()
            .first()
            .and_then(supernova_core::types::coinbase::extract_height);
        if cb_height != Some(block.height()) {
            return Err(format!(
                "coinbase height ({cb_height:?}) does not match template height {}",
                block.height()
            ));
        }
    }
    Ok(())
}

/// The greatest height a block with this header can have on the network that `hrp` names.
///
/// The height of a template is a claim: the block hash does not cover it, and a height that
/// is too great makes a coinbase that burns most of the reward look complete. The hash does
/// cover the time and the difficulty, and nodes refuse a block in which one is wrong.
///
/// A chain gets ahead of its schedule only while its difficulty is rising. A period that
/// was x times too fast (at most 4 times counts) gains less than ln(x) periods, and
/// multiplies the difficulty by x. The lead is therefore less than one period for every
/// doubling since the start.
fn greatest_height(header: &BlockHeader, hrp: &str) -> u64 {
    let (rules, start) = match hrp {
        "nova" => (RetargetParams::mainnet(), EARLIEST_MAINNET_START),
        "tnova" => (RetargetParams::testnet(), EARLIEST_TESTNET_START),
        // Regtest blocks can be made at any speed.
        _ => return u64::MAX,
    };
    let easiest = decode_target(rules.pow_limit_bits).bits();
    let doublings = easiest.saturating_sub(decode_target(header.bits()).bits()) as u64;
    let scheduled = header.timestamp().saturating_sub(start) / rules.target_block_time;
    // The three extra periods are for rounding, the current period, and inexact timestamps.
    scheduled.saturating_add(rules.interval.saturating_mul(doublings + 3))
}

/// Check that the block pays its whole reward to `address`, so that a dishonest node, or
/// anyone between the node and the miner, can neither redirect nor burn it.
///
/// Fees are not checked: the amounts that the transactions spend are not in the template.
fn check_payout(block: &Block, address: &str) -> Result<(), String> {
    let (hrp, payout) = OutputDescriptor::from_bech32m(address.trim())
        .map_err(|e| format!("invalid payout address: {e}"))?;
    let script = payout.to_script_pubkey();
    check_block(block)?;
    let coinbase = block.transactions().first().ok_or("the template has no coinbase")?;
    let mut paid = 0u64;
    // Outputs without value carry data, such as the witness commitment.
    for output in coinbase.outputs().iter().filter(|o| o.amount() > 0) {
        if output.script_pubkey() != script {
            return Err("the template does not pay its reward to the payout address".to_string());
        }
        paid = paid.saturating_add(output.amount());
    }
    let height = block.height().min(greatest_height(block.header(), &hrp));
    let subsidy = block_subsidy(height);
    if paid < subsidy {
        return Err(format!(
            "the template pays {paid} base units, but a block at height {height} earns {subsidy}"
        ));
    }
    Ok(())
}

/// Whether requests to `url` cross a network unencrypted.
fn is_plain_remote(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| {
        let host = url.host_str().unwrap_or_default();
        let ip = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>();
        url.scheme() == "http" && host != "localhost" && !ip.is_ok_and(|ip| ip.is_loopback())
    })
}

fn mine_header_parallel(
    base_header: BlockHeader,
    threads: usize,
    timeout: Duration,
    global_stop: Arc<AtomicBool>,
    round_abort: Arc<AtomicBool>,
) -> (Option<BlockHeader>, u64) {
    let found = Arc::new(AtomicBool::new(false));
    let winner: Arc<Mutex<Option<BlockHeader>>> = Arc::new(Mutex::new(None));
    let total_hashes = Arc::new(AtomicU64::new(0));
    let deadline = Instant::now() + timeout;

    let worker_count = threads.max(1);
    let stride = (u32::MAX as u64 / worker_count as u64).max(1);
    // Keep rolled timestamps strictly below the +2h consensus future ceiling
    let max_rolled_ts = base_header.timestamp.saturating_add(600);

    let mut handles = Vec::with_capacity(worker_count);
    for worker_id in 0..worker_count {
        let mut header = base_header.clone();
        let start_nonce = (worker_id as u64).saturating_mul(stride) as u32;
        let end_nonce = if worker_id + 1 == worker_count {
            u32::MAX
        } else {
            ((worker_id as u64 + 1).saturating_mul(stride).saturating_sub(1)) as u32
        };

        let found_cl = Arc::clone(&found);
        let winner_cl = Arc::clone(&winner);
        let hashes_cl = Arc::clone(&total_hashes);
        let stop_cl = Arc::clone(&global_stop);
        let abort_cl = Arc::clone(&round_abort);

        handles.push(std::thread::spawn(move || {
            let mut local_hashes: u64 = 0;
            let mut nonce = start_nonce;
            loop {
                if found_cl.load(Ordering::Relaxed)
                    || stop_cl.load(Ordering::Relaxed)
                    || abort_cl.load(Ordering::Relaxed)
                {
                    break;
                }
                header.nonce = nonce;
                local_hashes += 1;
                if header.meets_target() {
                    found_cl.store(true, Ordering::SeqCst);
                    if let Ok(mut guard) = winner_cl.lock() {
                        *guard = Some(header.clone());
                    }
                    break;
                }
                if local_hashes & 0x3FFF == 0 {
                    hashes_cl.fetch_add(0x4000, Ordering::Relaxed);
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                if nonce == end_nonce {
                    // 32-bit nonce slice exhausted before timeout: roll header timestamp forward
                    // (bounded well below +2h consensus limit) so fast rigs never re-hash identical work.
                    let now_unix = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    let next_ts = header.timestamp.max(now_unix).saturating_add(1);
                    if next_ts > max_rolled_ts {
                        break;
                    }
                    header.timestamp = next_ts;
                    nonce = start_nonce;
                    continue;
                }
                nonce = nonce.wrapping_add(1);
            }
            hashes_cl.fetch_add(local_hashes & 0x3FFF, Ordering::Relaxed);
        }));
    }

    for h in handles {
        let _ = h.join();
    }

    let solved = winner.lock().ok().and_then(|g| g.clone());
    (solved, total_hashes.load(Ordering::Relaxed))
}

/// What became of a solved block.
#[derive(Debug, PartialEq)]
enum Submission {
    Accepted,
    /// The node looked at the block and refused it.
    Rejected(String),
    /// The node never answered in time for the block to matter.
    Dropped(String),
}

/// Submit a solved block, and keep trying while the node is unreachable or busy.
///
/// The block is worth a whole reward until another one takes its place.
async fn submit_block(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
    block_hex: &str,
    (hash, previous): (&str, &str),
    stop: &AtomicBool,
    delay: Duration,
) -> Submission {
    // Attempts at a node that is up. One that is down has no other work for the miner.
    const MAX_ATTEMPTS: u32 = 20;
    let mut attempts = 0;
    let mut retried = false;
    loop {
        let refusal =
            match rpc_call(client, url, api_key, "submitblock", json!([block_hex])).await {
                Ok(Value::Null) => return Submission::Accepted,
                Ok(other) => Ok(excerpt(&other.to_string())),
                // The node itself answered; anything else says nothing about the block.
                Err(e) if e.starts_with("RPC error") => Ok(e),
                Err(e) => Err(e),
            };
        if let (Ok(reason), false) = (&refusal, retried) {
            return Submission::Rejected(reason.clone());
        }
        // An earlier attempt may have arrived although its answer did not.
        let tip = rpc_call(client, url, api_key, "getbestblockhash", json!([])).await;
        if let Ok(Value::String(tip)) = &tip {
            if tip.eq_ignore_ascii_case(hash) {
                return Submission::Accepted;
            }
            if !tip.eq_ignore_ascii_case(previous) {
                return Submission::Dropped("another block took its place".to_string());
            }
            attempts += 1;
        }
        let error = match refusal {
            Ok(reason) => return Submission::Rejected(reason),
            Err(e) => e,
        };
        if attempts >= MAX_ATTEMPTS || stop.load(Ordering::Relaxed) {
            return Submission::Dropped(error);
        }
        warn!("submitblock failed: {}. Trying again", error);
        retried = true;
        tokio::time::sleep(delay).await;
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();
    let cli = Cli::parse();
    let threads = cli.threads.unwrap_or_else(num_cpus::get).max(1);

    info!(
        "Starting supernova-miner (SHA3-512 PoW) -> {} using {} thread(s)",
        cli.rpc_url, threads
    );
    if let Some(ref addr) = cli.address {
        let lower = addr.trim().to_ascii_lowercase();
        if !(lower.starts_with("nova1")
            || lower.starts_with("tnova1")
            || lower.starts_with("rnova1"))
        {
            error!(
                "Invalid payout address '{}': expected Bech32m prefix nova1 (mainnet), tnova1 (testnet), or rnova1 (regtest)",
                addr
            );
            std::process::exit(1);
        }
        if let Err(e) = OutputDescriptor::from_bech32m(addr.trim()) {
            error!("Invalid payout address '{}': {}", addr, e);
            std::process::exit(1);
        }
        info!("Payout address: {}", addr);
    } else {
        warn!("No --address given: rewards go to whatever address the node chooses");
    }
    if is_plain_remote(&cli.rpc_url) {
        warn!(
            "{} is not encrypted: others on the network can read the API key and change templates",
            cli.rpc_url
        );
    }

    let client = match http_client() {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to initialize HTTP client: {}", e);
            std::process::exit(1);
        }
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_ctrlc = Arc::clone(&stop_flag);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            info!("Shutdown signal received, stopping miner...");
            stop_ctrlc.store(true, Ordering::SeqCst);
        }
    });

    let mut mined_count: u64 = 0;

    while !stop_flag.load(Ordering::Relaxed) {
        if cli.max_blocks > 0 && mined_count >= cli.max_blocks {
            info!("Reached target of {} mined block(s); exiting cleanly.", mined_count);
            break;
        }

        let gbt_params = match &cli.address {
            Some(addr) => json!([{ "address": addr }]),
            None => json!([]),
        };

        let tpl_val = match rpc_call(
            &client,
            &cli.rpc_url,
            cli.api_key.as_deref(),
            "getblocktemplate",
            gbt_params,
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                warn!("getblocktemplate failed: {} (retrying in 3s)", e);
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
        };

        let tpl: BlockTemplateRpc = match serde_json::from_value(tpl_val) {
            Ok(t) => t,
            Err(e) => {
                warn!(
                    "Failed to parse block template: {} (retrying in 3s)",
                    excerpt(&e.to_string())
                );
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
        };

        let mut candidate = match build_candidate_block(&tpl) {
            Ok(b) => b,
            Err(e) => {
                warn!(
                    "Failed to assemble candidate block: {} (retrying in 3s)",
                    excerpt(&e)
                );
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
        };

        let checked = match cli.address.as_deref() {
            Some(addr) => check_payout(&candidate, addr),
            None => check_block(&candidate),
        };
        if let Err(e) = checked {
            error!("Refusing to mine: {} (retrying in 3s)", e);
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }

        info!(
            "Mining height #{} (bits={}, txs={}, payout={})",
            tpl.height,
            excerpt(&tpl.bits),
            candidate.transactions().len(),
            excerpt(tpl.payoutaddress.as_deref().unwrap_or("node-wallet"))
        );

        let started = Instant::now();
        let header_for_mining = candidate.header().clone();
        let refresh = Duration::from_secs(cli.template_refresh_secs.max(5));
        let stop_for_round = Arc::clone(&stop_flag);
        let round_abort = Arc::new(AtomicBool::new(false));

        // Fast 2s chain-tip watcher: immediately aborts stale work if a peer solves this height.
        let watcher_abort = Arc::clone(&round_abort);
        let watcher_stop = Arc::clone(&stop_flag);
        let watcher_client = client.clone();
        let watcher_url = cli.rpc_url.clone();
        let watcher_key = cli.api_key.clone();
        let expected_prev = tpl.previousblockhash.clone();
        let watcher_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            interval.tick().await; // skip immediate tick
            while !watcher_abort.load(Ordering::Relaxed) && !watcher_stop.load(Ordering::Relaxed) {
                interval.tick().await;
                if let Ok(Value::String(tip_hash)) = rpc_call(
                    &watcher_client,
                    &watcher_url,
                    watcher_key.as_deref(),
                    "getbestblockhash",
                    json!([]),
                )
                .await
                {
                    if !tip_hash.eq_ignore_ascii_case(&expected_prev) {
                        info!(
                            "Chain tip advanced ({} -> {}); refreshing template immediately",
                            short_hash(&expected_prev),
                            short_hash(&tip_hash)
                        );
                        watcher_abort.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            }
        });

        let abort_for_round = Arc::clone(&round_abort);
        let (solved, hashes) = match tokio::task::spawn_blocking(move || {
            mine_header_parallel(
                header_for_mining,
                threads,
                refresh,
                stop_for_round,
                abort_for_round,
            )
        })
        .await
        {
            Ok(r) => r,
            Err(e) => {
                round_abort.store(true, Ordering::SeqCst);
                watcher_handle.abort();
                error!("Mining worker join error: {}", e);
                continue;
            }
        };
        round_abort.store(true, Ordering::SeqCst);
        watcher_handle.abort();

        let elapsed = started.elapsed().as_secs_f64().max(0.001);
        let hps = hashes as f64 / elapsed;

        if let Some(winning_header) = solved {
            let block_hash = hex::encode(winning_header.hash());
            let nonce = winning_header.nonce;
            let txs = candidate.transactions().to_vec();
            candidate = Block::new(winning_header, txs);

            info!(
                "Solved block #{} hash={} nonce={} ({:.1} kH/s)",
                tpl.height,
                block_hash,
                nonce,
                hps / 1000.0
            );

            let block_hex = match bincode::serialize(&candidate) {
                Ok(b) => hex::encode(b),
                Err(e) => {
                    error!("Failed to serialize solved block: {}", e);
                    continue;
                }
            };

            let submission = submit_block(
                &client,
                &cli.rpc_url,
                cli.api_key.as_deref(),
                &block_hex,
                (&block_hash, &tpl.previousblockhash),
                &stop_flag,
                Duration::from_secs(3),
            )
            .await;
            match submission {
                Submission::Accepted => {
                    mined_count += 1;
                    info!(
                        "Block #{} ACCEPTED by node! hash={} (total mined: {})",
                        tpl.height, block_hash, mined_count
                    );
                }
                Submission::Rejected(reason) => {
                    warn!("Block #{} rejected by node: {}", tpl.height, reason);
                }
                Submission::Dropped(reason) => {
                    warn!("Block #{} was not submitted: {}", tpl.height, reason);
                }
            }
        } else {
            info!(
                "No block found in {:.1}s ({:.1} kH/s) — refreshing template...",
                elapsed,
                hps / 1000.0
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use supernova_core::consensus::difficulty_retarget::required_bits;
    use supernova_core::types::transaction::{TransactionInput, TransactionOutput};

    const SNV: u64 = 100_000_000;

    fn address_on(hrp: &str, byte: u8) -> (String, Vec<u8>) {
        let script = [&[0x01, 0x20][..], &[byte; 32]].concat();
        let descriptor = OutputDescriptor::from_script_pubkey(&script).unwrap();
        (descriptor.to_bech32m(hrp).unwrap(), script)
    }

    fn address(byte: u8) -> (String, Vec<u8>) {
        address_on("tnova", byte)
    }

    fn template(outputs: Vec<TransactionOutput>) -> Block {
        let coinbase = Transaction::new(1, vec![TransactionInput::new_coinbase(vec![1])], outputs, 0);
        Block::new_with_params(1, [1; 32], vec![coinbase], 0x207f_ffff)
    }

    #[test]
    fn miner_refuses_templates_that_pay_someone_else() {
        let (mine, my_script) = address(1);
        let (_, other_script) = address(2);
        let pay = |value, script: &Vec<u8>| TransactionOutput::new(value, script.clone());
        let commitment = TransactionOutput::new(0, vec![0x6a, 0x24]);

        let honest = template(vec![pay(50 * SNV, &my_script), commitment.clone()]);
        assert_eq!(check_payout(&honest, &mine), Ok(()));
        for outputs in [
            vec![pay(50 * SNV, &other_script), commitment.clone()],
            vec![pay(50 * SNV, &my_script), pay(1, &other_script)],
            vec![commitment],
        ] {
            assert!(check_payout(&template(outputs), &mine).is_err());
        }

        // The header commits to another coinbase than the one shown.
        let theirs = template(vec![pay(50 * SNV, &other_script)]);
        let swapped = Block::new(theirs.header().clone(), honest.transactions().to_vec());
        assert!(check_payout(&swapped, &mine).is_err());
    }

    /// The block a node offers for `height`, built like `node/src/mining/template.rs` does.
    fn node_template(height: u64, reward: u64, script: &[u8], txs: Vec<Transaction>) -> Block {
        let mut script_sig = supernova_core::types::coinbase::encode_height(height);
        script_sig.extend_from_slice(b"Supernova");
        let input = TransactionInput::new_with_witness(
            [0; 32],
            u32::MAX,
            script_sig,
            u32::MAX,
            vec![vec![0; 32]],
        );
        let payout = TransactionOutput::new(reward, script.to_vec());
        let coinbase = Transaction::new(2, vec![input.clone()], vec![payout.clone()], 0);
        let mut all = vec![coinbase];
        all.extend(txs);
        let draft = Block::new_with_params(2, [1; 32], all.clone(), 0x1e0f_ffff);
        let commitment = TransactionOutput::new(0, draft.witness_commitment_script(&[0; 32]));
        all[0] = Transaction::new(2, vec![input], vec![payout, commitment], 0);
        let mut block = Block::new_with_params(2, [1; 32], all, 0x1e0f_ffff);
        block.set_height(height);
        block
    }

    /// The same block with another coinbase, and a header that commits to it.
    fn with_coinbase(block: &Block, coinbase: Transaction) -> Block {
        let mut txs = block.transactions().clone();
        txs[0] = coinbase;
        let mut changed = Block::new_with_params(2, [1; 32], txs, block.header().bits());
        changed.set_height(block.height());
        changed
    }

    fn signed_payment(witness_bytes: usize) -> Transaction {
        let mut input = TransactionInput::new([7; 32], 0, vec![], u32::MAX);
        input.set_witness(vec![vec![3; witness_bytes]]);
        Transaction::new(
            2,
            vec![input],
            vec![TransactionOutput::new(5, vec![1; 34])],
            0,
        )
    }

    #[test]
    fn honest_templates_are_accepted_on_every_network() {
        for hrp in ["nova", "tnova", "rnova"] {
            let (mine, script) = address_on(hrp, 1);
            for (reward, txs) in [
                (50 * SNV, vec![]),
                (50 * SNV + 1_234, vec![signed_payment(7_000)]),
            ] {
                let block = node_template(9, reward, &script, txs);
                assert_eq!(check_payout(&block, &mine), Ok(()), "{hrp}");
                assert_eq!(check_block(&block), Ok(()), "{hrp}");
            }
        }
        // Regtest reaches later reward periods within minutes, also with an old clock.
        let (mine, script) = address_on("rnova", 1);
        let mut late = node_template(420_000, 25 * SNV, &script, vec![]);
        late.header.set_timestamp(1);
        assert_eq!(check_payout(&late, &mine), Ok(()));
        // After the last halving a block earns nothing but fees.
        late = node_template(64 * 420_000, 7, &script, vec![]);
        assert_eq!(check_payout(&late, &mine), Ok(()));
    }

    #[test]
    fn miner_refuses_templates_that_burn_its_reward() {
        for hrp in ["nova", "tnova", "rnova"] {
            let (mine, script) = address_on(hrp, 1);
            for reward in [1, 50 * SNV - 1] {
                let block = node_template(9, reward, &script, vec![]);
                assert!(check_payout(&block, &mine).is_err(), "{hrp} {reward}");
            }
        }
        // A height is only a claim. A great one makes the reward look complete.
        for (hrp, least) in [("nova", 50), ("tnova", 12)] {
            let (mine, script) = address_on(hrp, 1);
            let mut block = node_template(9, least * SNV - 1, &script, vec![]);
            block.set_height(64 * 420_000);
            block
                .header
                .set_timestamp(EARLIEST_MAINNET_START + 90 * 86_400);
            assert!(check_payout(&block, &mine).is_err(), "{hrp}");
        }
    }

    /// Whatever the hash rate does, a real chain never exceeds the greatest height.
    #[test]
    fn real_chains_stay_below_the_greatest_height() {
        let rules = RetargetParams::mainnet();
        let work =
            |bits: u32| 2f64.powi(256) / decode_target(bits).to_string().parse::<f64>().unwrap();
        // Hash rates per second: constant, growing without pause, and in one late jump.
        let rates: [fn(u64) -> f64; 5] = [
            |_| 1e4,
            |_| 1e15,
            |_| 1e40,
            |period| 1e4 * 5f64.powi(period.min(90) as i32),
            |period| if period < 150 { 1e4 } else { 1e25 },
        ];
        for (case, rate) in rates.iter().enumerate() {
            let (mut bits, mut time) = (rules.pow_limit_bits, EARLIEST_MAINNET_START as f64);
            for period in 0..220 {
                let first = time;
                // Timestamps have to increase, though slowly.
                let spacing = (work(bits) / rate(period)).max(0.2);
                time += spacing * (rules.interval - 1) as f64;
                let height = period * rules.interval + rules.interval - 1;
                let header =
                    BlockHeader::new_with_height(2, [0; 32], [0; 32], time as u64, bits, 0, height);
                let greatest = greatest_height(&header, "nova");
                assert!(height <= greatest, "case {case}: {height} > {greatest}");
                time += spacing;
                bits = required_bits(
                    height + 1,
                    bits,
                    Some((first as u64, header.timestamp())),
                    &rules,
                );
            }
        }
    }

    /// The network refuses all of these, so mining them would be lost work.
    #[test]
    fn miner_refuses_templates_that_break_consensus() {
        let (mine, script) = address(1);
        let honest = node_template(9, 50 * SNV, &script, vec![signed_payment(7_000)]);
        assert_eq!(check_payout(&honest, &mine), Ok(()));
        let coinbase = &honest.transactions()[0];
        let rebuilt = |inputs: Vec<TransactionInput>, outputs: Vec<TransactionOutput>| {
            with_coinbase(&honest, Transaction::new(2, inputs, outputs, 0))
        };
        let (inputs, outputs) = (coinbase.inputs().to_vec(), coinbase.outputs().to_vec());

        let mut other_commitment = outputs.clone();
        let mut data = outputs[1].script_pubkey().to_vec();
        data[37] ^= 1;
        other_commitment[1] = TransactionOutput::new(0, data);
        let mut two_coinbases = honest.transactions().clone();
        two_coinbases.push(Transaction::new(
            2,
            vec![TransactionInput::new_coinbase(vec![2])],
            vec![TransactionOutput::new(1, script.clone())],
            0,
        ));
        let spend = TransactionInput::new_with_witness([9; 32], 0, vec![], 0, vec![vec![0; 32]]);
        let sized = |count, witness| {
            let payments = (0..count).map(|_| signed_payment(witness)).collect();
            node_template(9, 50 * SNV, &script, payments)
        };
        for (what, block) in [
            (
                "no commitment",
                rebuilt(inputs.clone(), outputs[..1].to_vec()),
            ),
            (
                "wrong commitment",
                rebuilt(inputs.clone(), other_commitment),
            ),
            ("not a coinbase", rebuilt(vec![spend], outputs.clone())),
            (
                "two coinbases",
                Block::new_with_params(2, [1; 32], two_coinbases, 0x1e0f_ffff),
            ),
            (
                "wrong coinbase height",
                {
                    let mut bad = node_template(10, 50 * SNV, &script, vec![]);
                    bad.set_height(9);
                    bad
                },
            ),
            ("too large", sized(17, 1024 * 1024)),
            ("too heavy", sized(16, 1_000_000)),
        ] {
            assert!(check_block(&block).is_err(), "{what}");
            assert!(check_payout(&block, &mine).is_err(), "{what}");
        }
        assert_eq!(check_payout(&sized(15, 1_000_000), &mine), Ok(()));
    }

    fn rpc_template(coinbase: String, transactions: Vec<String>) -> BlockTemplateRpc {
        serde_json::from_value(json!({
            "version": 2,
            "previousblockhash": "11".repeat(32),
            "merkleroot": "22".repeat(32),
            "curtime": 1,
            "bits": "1e0fffff",
            "height": 1,
            "coinbasetxn": { "data": coinbase },
            "transactions": transactions.iter().map(|t| json!({ "data": t })).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    #[test]
    fn templates_larger_than_a_block_are_not_decoded() {
        let encode = |tx: &Transaction| hex::encode(bincode::serialize(tx).unwrap());
        let small = encode(&signed_payment(10));
        let quarter = encode(&signed_payment(MAX_BLOCK_SIZE / 4));
        let whole = encode(&signed_payment(MAX_BLOCK_SIZE));

        let refused = |coinbase: &String, transactions: Vec<String>| {
            build_candidate_block(&rpc_template(coinbase.clone(), transactions)).unwrap_err()
        };
        assert!(refused(&whole, vec![]).contains("does not fit"));
        assert!(refused(&small, vec![whole]).contains("does not fit"));
        // Also when it is the sum that is too large.
        assert!(refused(&small, vec![quarter.clone(); 4]).contains("does not fit"));
        build_candidate_block(&rpc_template(small.clone(), vec![quarter; 3])).unwrap();

        // An input list that claims 2^63 entries.
        let mut bad = hex::decode(&small).unwrap();
        bad[4..12].copy_from_slice(&(1u64 << 63).to_le_bytes());
        refused(&hex::encode(bad), vec![]);
    }

    /// The limit must not change which encodings are valid.
    #[test]
    fn transactions_decode_like_the_node_encodes_them() {
        let raw = bincode::serialize(&signed_payment(300)).unwrap();
        let varint = bincode::DefaultOptions::new()
            .serialize(&signed_payment(300))
            .unwrap();
        for bytes in [
            raw.clone(),
            [&raw[..], b"more"].concat(),
            raw[..50].to_vec(),
            varint,
            vec![],
        ] {
            let ours = decode_transaction(&hex::encode(&bytes), "tx", &mut MAX_BLOCK_SIZE.clone());
            let bincodes = bincode::deserialize::<Transaction>(&bytes);
            assert_eq!(
                ours.map(|tx| tx.wtxid()).ok(),
                bincodes.map(|tx| tx.wtxid()).ok()
            );
        }
    }

    /// Answer every request with `response`, and count the requests.
    fn serve(response: String) -> (String, Arc<AtomicU64>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&requests);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                counter.fetch_add(1, Ordering::SeqCst);
                // The request is small, but its body can arrive after the headers.
                let mut request = Vec::new();
                let mut part = [0u8; 4096];
                while !request.ends_with(b"}") {
                    match stream.read(&mut part) {
                        Ok(n) if n > 0 => request.extend_from_slice(&part[..n]),
                        _ => break,
                    }
                }
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (url, requests)
    }

    fn http(status: &str, header: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    async fn call(url: &str) -> Result<Value, String> {
        rpc_call(
            &http_client().unwrap(),
            url,
            Some("key"),
            "getbestblockhash",
            json!([]),
        )
        .await
    }

    #[tokio::test]
    async fn redirects_are_reported_and_not_followed() {
        let (target, requests) = serve(http("200 OK", "", r#"{"result":"ab","error":null}"#));
        assert_eq!(call(&target).await, Ok(json!("ab")));
        let (url, _) = serve(http(
            "307 Temporary Redirect",
            &format!("Location: {target}/\r\n"),
            "",
        ));
        let error = call(&url).await.unwrap_err();
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "the redirect was followed"
        );
        assert!(
            error.contains("redirect") && error.contains(&target),
            "{error}"
        );
    }

    /// The miner repeats failed requests every three seconds and logs each failure.
    #[tokio::test]
    async fn long_error_answers_are_shortened() {
        let long = "\u{e9}".repeat(100_000);
        let rpc_error = json!({ "error": { "code": -1, "message": long } }).to_string();
        for response in [
            http("502 Bad Gateway", "", &long),
            http("200 OK", "", &rpc_error),
        ] {
            let error = call(&serve(response).0).await.unwrap_err();
            assert!(error.len() < 1_000, "{} bytes", error.len());
            assert!(error.contains("\u{e9}\u{e9}"), "{error}");
        }
    }

    #[test]
    fn a_tip_hash_can_be_any_text() {
        assert_eq!(short_hash("0123456789abcdef"), "0123456789ab");
        assert_eq!(
            short_hash("\u{20ac}\u{20ac}\u{20ac}\u{20ac}\u{20ac}"),
            "\u{20ac}".repeat(5)
        );
        assert_eq!(short_hash(""), "");
    }

    #[test]
    fn unencrypted_remote_nodes_are_recognised() {
        for url in ["http://node.example:8332", "http://10.0.0.5:8332"] {
            assert!(is_plain_remote(url), "{url}");
        }
        for url in ["http://127.0.0.1:8332", "http://[::1]:8332", "http://localhost", "https://node.example"] {
            assert!(!is_plain_remote(url), "{url}");
        }
    }

    /// Answer the requests in turn, the last answer again and again. Returns their methods.
    fn serve_in_turn(responses: Vec<String>) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&methods);
        std::thread::spawn(move || {
            for (n, mut stream) in listener.incoming().flatten().enumerate() {
                let mut request = Vec::new();
                let mut part = [0u8; 4096];
                while !request.ends_with(b"}") {
                    match stream.read(&mut part) {
                        Ok(n) if n > 0 => request.extend_from_slice(&part[..n]),
                        _ => break,
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let body = request.split("\r\n\r\n").nth(1).unwrap_or("{}").to_string();
                let body: Value = serde_json::from_str(&body).unwrap();
                seen.lock().unwrap().push(body["method"].as_str().unwrap().to_string());
                let _ = stream.write_all(responses[n.min(responses.len() - 1)].as_bytes());
            }
        });
        (url, methods)
    }

    async fn submit(responses: Vec<String>, stop: bool) -> (Submission, usize) {
        let (url, methods) = serve_in_turn(responses);
        let result = submit_block(
            &http_client().unwrap(),
            &url,
            None,
            "00",
            ("aa", "bb"),
            &AtomicBool::new(stop),
            Duration::from_millis(1),
        )
        .await;
        let methods = methods.lock().unwrap();
        (result, methods.iter().filter(|m| *m == "submitblock").count())
    }

    /// A solved block is worth a whole reward. One failed request must not lose it.
    #[tokio::test]
    async fn a_solved_block_survives_a_failed_submission() {
        let answer = |result: Value| http("200 OK", "", &json!({ "result": result }).to_string());
        let busy = || http("429 Too Many Requests", "", "{}");
        let tip = |hash: &str| answer(json!(hash));

        // Busy, then no answer at all, then accepted.
        let lost = String::new();
        let turns = vec![busy(), tip("bb"), lost.clone(), lost.clone(), answer(Value::Null)];
        assert_eq!(submit(turns, false).await, (Submission::Accepted, 3));

        // The first attempt arrived, but its answer was lost.
        let turns = vec![lost.clone(), tip("aa")];
        assert_eq!(submit(turns, false).await, (Submission::Accepted, 1));
        let turns = vec![lost, tip("bb"), answer(json!("duplicate")), tip("aa")];
        assert_eq!(submit(turns, false).await, (Submission::Accepted, 2));
    }

    #[tokio::test]
    async fn submitting_ends_when_there_is_nothing_to_gain() {
        let answer = |result: Value| http("200 OK", "", &json!({ "result": result }).to_string());
        let busy = || http("429 Too Many Requests", "", "{}");

        // Refused by the node.
        let refused = json!({ "error": { "code": -25, "message": "bad" } }).to_string();
        for refusal in [answer(json!("duplicate")), http("200 OK", "", &refused)] {
            let (result, attempts) = submit(vec![refusal], false).await;
            assert!(matches!(result, Submission::Rejected(_)), "{result:?}");
            assert_eq!(attempts, 1);
        }
        // Another block came first, the miner is stopping, or the node never takes it.
        for (turns, stop, expected) in [
            (vec![busy(), answer(json!("cc"))], false, 1),
            (vec![busy()], true, 1),
            (vec![[busy(), answer(json!("bb"))]; 20].concat(), false, 20),
        ] {
            let (result, attempts) = submit(turns, stop).await;
            assert!(matches!(result, Submission::Dropped(_)), "{result:?}");
            assert_eq!(attempts, expected);
        }
    }
}
