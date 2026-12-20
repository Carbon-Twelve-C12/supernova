//! Standalone multi-threaded SHA3-512 PoW CPU miner (`supernova-miner`).
//!
//! Connects to a `supernova-node` JSON-RPC endpoint using BIP-22
//! `getblocktemplate` and `submitblock`, mines over partitioned nonce ranges
//! across OS worker threads, and submits consensus-valid blocks carrying full
//! BIP-141 post-quantum witness commitments.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use serde::Deserialize;
use serde_json::{json, Value};
use supernova_core::types::block::{Block, BlockHeader};
use supernova_core::types::transaction::Transaction;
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
    #[arg(long, env = "SUPERNOVA_API_KEY")]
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

    let resp = req
        .send()
        .await
        .map_err(|e| format!("RPC transport error ({method}): {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("Failed to read RPC response ({method}): {e}"))?;

    if !status.is_success() {
        return Err(format!("RPC HTTP {status} ({method}): {body}"));
    }

    let parsed: JsonRpcResponse = serde_json::from_str(&body)
        .map_err(|e| format!("Invalid JSON-RPC response ({method}): {e}"))?;
    if let Some(err) = parsed.error {
        return Err(format!("RPC error {} ({method}): {}", err.code, err.message));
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

fn build_candidate_block(tpl: &BlockTemplateRpc) -> Result<Block, String> {
    let prev_hash = decode_hash32(&tpl.previousblockhash, "previousblockhash")?;
    let merkle_root = decode_hash32(&tpl.merkleroot, "merkleroot")?;
    let bits = u32::from_str_radix(&tpl.bits, 16)
        .map_err(|e| format!("Invalid bits hex '{}': {e}", tpl.bits))?;

    let cb_bytes = hex::decode(&tpl.coinbasetxn.data)
        .map_err(|e| format!("Invalid coinbase hex: {e}"))?;
    let coinbase: Transaction = bincode::deserialize(&cb_bytes)
        .map_err(|e| format!("Failed to deserialize coinbase tx: {e}"))?;

    let mut txs = Vec::with_capacity(1 + tpl.transactions.len());
    txs.push(coinbase);
    for (idx, item) in tpl.transactions.iter().enumerate() {
        let tx_bytes = hex::decode(&item.data)
            .map_err(|e| format!("Invalid tx[{idx}] hex: {e}"))?;
        let tx: Transaction = bincode::deserialize(&tx_bytes)
            .map_err(|e| format!("Failed to deserialize tx[{idx}]: {e}"))?;
        txs.push(tx);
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
        info!("Payout address: {}", addr);
    }

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
    {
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
                warn!("Failed to parse block template: {} (retrying in 3s)", e);
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
        };

        let mut candidate = match build_candidate_block(&tpl) {
            Ok(b) => b,
            Err(e) => {
                warn!("Failed to assemble candidate block: {} (retrying in 3s)", e);
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
        };

        info!(
            "Mining height #{} (bits={}, txs={}, payout={})",
            tpl.height,
            tpl.bits,
            candidate.transactions().len(),
            tpl.payoutaddress.as_deref().unwrap_or("node-wallet")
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
                            &expected_prev[..expected_prev.len().min(12)],
                            &tip_hash[..tip_hash.len().min(12)]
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

            match rpc_call(
                &client,
                &cli.rpc_url,
                cli.api_key.as_deref(),
                "submitblock",
                json!([block_hex]),
            )
            .await
            {
                Ok(Value::Null) => {
                    mined_count += 1;
                    info!(
                        "Block #{} ACCEPTED by node! hash={} (total mined: {})",
                        tpl.height, block_hash, mined_count
                    );
                }
                Ok(other) => {
                    warn!("Block #{} rejected by node: {}", tpl.height, other);
                }
                Err(e) => {
                    warn!("submitblock failed: {}", e);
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
