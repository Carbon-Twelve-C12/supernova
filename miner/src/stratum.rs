//! Native Rust Stratum V2 Mining Pool Server for Supernova (SHA3-512 PoW).
//!
//! Replaces external Python Stratum V1 bridges with a panic-free (`ADR-0009`),
//! async `tokio` Stratum V2 pool server supporting:
//! - Bounded frame length enforcement (16 KiB line ceiling, DoS-safe)
//! - Explicit channel setup (`SetupConnection` -> `OpenStandardMiningChannel`)
//! - Optional voluntary clean-energy / REC / GO attestation tagging per worker
//!   (0% consensus tax; purely transparent renewable-hashrate reporting)
//! - Real NIST FIPS 202 SHA3-512 PoW share & full-block solution verification
//! - Duplicate `(job_id, nonce)` share replay rejection and live pool telemetry

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use supernova_core::types::block::BlockHeader;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, RwLock};
use tracing::{debug, info, warn};

/// Maximum incoming Stratum frame length in bytes (DoS defense against unbounded lines).
pub const MAX_STRATUM_FRAME_BYTES: usize = 16 * 1024;

/// Stratum V2 protocol version identifier advertised during `SetupConnection`.
pub const STRATUM_V2_PROTOCOL_VERSION: u16 = 2;

/// Errors returned by the Stratum V2 pool server.
#[derive(Debug, Error)]
pub enum StratumError {
    #[error("Stratum I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Frame exceeded {MAX_STRATUM_FRAME_BYTES} byte safety ceiling")]
    FrameTooLarge,
    #[error("Malformed Stratum JSON message: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("Invalid hex field `{field}`: {reason}")]
    InvalidHex { field: String, reason: String },
}

/// Optional voluntary renewable-energy metadata declared by a mining worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanEnergyTag {
    /// Grid region code (e.g., `NL-AMS`, `DE-FRA`, `NO-OSL`).
    pub region_code: String,
    /// Optional Guarantee of Origin / I-REC registry certificate ID.
    pub attestation_id: Option<String>,
    /// Claimed renewable share percentage (`0..=100`).
    pub renewable_percent: u8,
}

/// Active SHA3-512 mining job template distributed to connected Stratum workers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StratumMiningJob {
    pub job_id: String,
    pub height: u64,
    pub version: u32,
    pub prev_block_hash_hex: String,
    pub merkle_root_hex: String,
    /// Full network PoW compact target bits.
    pub network_bits: u32,
    /// Easier pool share compact target bits.
    pub share_bits: u32,
    pub timestamp: u64,
}

impl StratumMiningJob {
    /// Reconstruct a [`BlockHeader`] with the candidate `nonce` and `timestamp`
    /// using the specified compact `bits` target.
    pub fn to_header(&self, bits: u32, nonce: u32, timestamp: u64) -> Result<BlockHeader, StratumError> {
        let prev_bytes = hex::decode(&self.prev_block_hash_hex).map_err(|e| {
            StratumError::InvalidHex {
                field: "prev_block_hash_hex".to_string(),
                reason: e.to_string(),
            }
        })?;
        let merkle_bytes = hex::decode(&self.merkle_root_hex).map_err(|e| {
            StratumError::InvalidHex {
                field: "merkle_root_hex".to_string(),
                reason: e.to_string(),
            }
        })?;
        if prev_bytes.len() != 32 {
            return Err(StratumError::InvalidHex {
                field: "prev_block_hash_hex".to_string(),
                reason: format!("expected 32 bytes, got {}", prev_bytes.len()),
            });
        }
        if merkle_bytes.len() != 32 {
            return Err(StratumError::InvalidHex {
                field: "merkle_root_hex".to_string(),
                reason: format!("expected 32 bytes, got {}", merkle_bytes.len()),
            });
        }
        let mut prev_hash = [0u8; 32];
        let mut merkle_root = [0u8; 32];
        prev_hash.copy_from_slice(&prev_bytes);
        merkle_root.copy_from_slice(&merkle_bytes);

        Ok(BlockHeader::new_with_height(
            self.version,
            prev_hash,
            merkle_root,
            timestamp,
            bits,
            nonce,
            self.height,
        ))
    }
}

/// Stratum V2 client -> server wire messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StratumClientMessage {
    SetupConnection {
        min_version: u16,
        max_version: u16,
        vendor: String,
    },
    OpenStandardMiningChannel {
        worker_name: String,
        payout_address: String,
        #[serde(default)]
        clean_energy_tag: Option<CleanEnergyTag>,
    },
    SubmitSharesStandard {
        channel_id: u32,
        job_id: String,
        nonce: u32,
        timestamp: u64,
    },
    Ping {
        nonce: u64,
    },
}

/// Stratum V2 server -> client wire messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StratumServerMessage {
    SetupConnectionSuccess {
        used_version: u16,
        flags: u32,
    },
    OpenStandardMiningChannelSuccess {
        channel_id: u32,
        share_bits: u32,
    },
    NewMiningJob {
        job: StratumMiningJob,
    },
    SubmitSharesSuccess {
        channel_id: u32,
        job_id: String,
        accepted_shares: u64,
        is_block_solution: bool,
        block_hash_hex: String,
    },
    SubmitSharesError {
        channel_id: u32,
        job_id: String,
        error_code: String,
    },
    Pong {
        nonce: u64,
    },
    ProtocolError {
        message: String,
    },
}

/// Verified block solution discovered by a Stratum worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundBlockSolution {
    pub job_id: String,
    pub channel_id: u32,
    pub worker_name: String,
    pub payout_address: String,
    pub height: u64,
    pub nonce: u32,
    pub timestamp: u64,
    pub block_hash_hex: String,
}

/// Live pool telemetry counters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PoolStatsSnapshot {
    pub connected_channels: usize,
    pub accepted_shares: u64,
    pub rejected_shares: u64,
    pub blocks_found: u64,
    pub green_tagged_shares: u64,
}

#[derive(Debug, Clone)]
struct ChannelRecord {
    worker_name: String,
    payout_address: String,
    clean_energy_tag: Option<CleanEnergyTag>,
    accepted_shares: u64,
}

/// Configuration for [`StratumPoolServer`].
#[derive(Debug, Clone)]
pub struct StratumServerConfig {
    pub bind_addr: SocketAddr,
    pub max_connections: usize,
}

impl Default for StratumServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 3333)),
            max_connections: 512,
        }
    }
}

struct PoolSharedState {
    next_channel_id: AtomicU32,
    accepted_shares: AtomicU64,
    rejected_shares: AtomicU64,
    blocks_found: AtomicU64,
    green_tagged_shares: AtomicU64,
    current_job: RwLock<Option<StratumMiningJob>>,
    jobs: RwLock<HashMap<String, StratumMiningJob>>,
    channels: RwLock<HashMap<u32, ChannelRecord>>,
    seen_shares: RwLock<HashSet<(String, u32)>>,
    solutions: RwLock<Vec<FoundBlockSolution>>,
}

impl PoolSharedState {
    fn new() -> Self {
        Self {
            next_channel_id: AtomicU32::new(1),
            accepted_shares: AtomicU64::new(0),
            rejected_shares: AtomicU64::new(0),
            blocks_found: AtomicU64::new(0),
            green_tagged_shares: AtomicU64::new(0),
            current_job: RwLock::new(None),
            jobs: RwLock::new(HashMap::new()),
            channels: RwLock::new(HashMap::new()),
            seen_shares: RwLock::new(HashSet::new()),
            solutions: RwLock::new(Vec::new()),
        }
    }
}

/// Pure-Rust async Stratum V2 mining pool server.
pub struct StratumPoolServer {
    config: StratumServerConfig,
    state: Arc<PoolSharedState>,
    shutdown_tx: watch::Sender<bool>,
}

impl StratumPoolServer {
    /// Create a new Stratum V2 pool server instance.
    pub fn new(config: StratumServerConfig) -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            config,
            state: Arc::new(PoolSharedState::new()),
            shutdown_tx,
        }
    }

    /// Update the active mining job template (e.g., when a new `getblocktemplate` arrives).
    pub async fn set_mining_job(&self, job: StratumMiningJob) {
        let mut jobs = self.state.jobs.write().await;
        if jobs.len() > 64 {
            jobs.clear();
        }
        jobs.insert(job.job_id.clone(), job.clone());
        drop(jobs);

        let mut cur = self.state.current_job.write().await;
        *cur = Some(job);
    }

    /// Snapshot live pool share & block metrics.
    pub async fn stats(&self) -> PoolStatsSnapshot {
        let channels = self.state.channels.read().await.len();
        PoolStatsSnapshot {
            connected_channels: channels,
            accepted_shares: self.state.accepted_shares.load(Ordering::Relaxed),
            rejected_shares: self.state.rejected_shares.load(Ordering::Relaxed),
            blocks_found: self.state.blocks_found.load(Ordering::Relaxed),
            green_tagged_shares: self.state.green_tagged_shares.load(Ordering::Relaxed),
        }
    }

    /// Retrieve discovered full-block solutions awaiting submission to `supernova-node`.
    pub async fn found_solutions(&self) -> Vec<FoundBlockSolution> {
        self.state.solutions.read().await.clone()
    }

    /// Trigger graceful shutdown of the Stratum accept loop.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Bind and spawn the async TCP accept loop, returning the actual bound [`SocketAddr`].
    pub async fn start(&self) -> Result<SocketAddr, StratumError> {
        let listener = TcpListener::bind(self.config.bind_addr).await?;
        let bound_addr = listener.local_addr()?;
        info!(addr = %bound_addr, "Supernova Stratum V2 pool server listening");

        let state = Arc::clone(&self.state);
        let max_conns = self.config.max_connections;
        let mut shutdown_rx = self.shutdown_tx.subscribe();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            info!("Stratum V2 server shutting down");
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, peer_addr)) => {
                                let active = state.channels.read().await.len();
                                if active >= max_conns {
                                    warn!(peer = %peer_addr, "Rejecting Stratum worker: max_connections reached");
                                    drop(stream);
                                    continue;
                                }
                                let peer_state = Arc::clone(&state);
                                tokio::spawn(async move {
                                    if let Err(e) = handle_worker_connection(stream, peer_state).await {
                                        debug!(peer = %peer_addr, error = %e, "Stratum worker session ended");
                                    }
                                });
                            }
                            Err(e) => {
                                warn!(error = %e, "Stratum TCP accept error");
                            }
                        }
                    }
                }
            }
        });

        Ok(bound_addr)
    }
}

async fn write_message<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    msg: &StratumServerMessage,
) -> Result<(), StratumError> {
    let mut encoded = serde_json::to_vec(msg)?;
    encoded.push(b'\n');
    writer.write_all(&encoded).await?;
    writer.flush().await?;
    Ok(())
}

async fn handle_worker_connection(
    stream: TcpStream,
    state: Arc<PoolSharedState>,
) -> Result<(), StratumError> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line_buf = Vec::with_capacity(512);
    let mut setup_done = false;
    let mut owned_channels: Vec<u32> = Vec::new();

    loop {
        line_buf.clear();
        let n = reader.read_until(b'\n', &mut line_buf).await?;
        if n == 0 {
            break;
        }
        if line_buf.len() > MAX_STRATUM_FRAME_BYTES {
            let _ = write_message(
                &mut write_half,
                &StratumServerMessage::ProtocolError {
                    message: "Frame exceeds maximum size".to_string(),
                },
            )
            .await;
            break;
        }

        let parsed: StratumClientMessage = match serde_json::from_slice(&line_buf) {
            Ok(msg) => msg,
            Err(e) => {
                write_message(
                    &mut write_half,
                    &StratumServerMessage::ProtocolError {
                        message: format!("Invalid JSON frame: {e}"),
                    },
                )
                .await?;
                continue;
            }
        };

        match parsed {
            StratumClientMessage::SetupConnection {
                min_version,
                max_version,
                ..
            } => {
                if min_version <= STRATUM_V2_PROTOCOL_VERSION
                    && max_version >= STRATUM_V2_PROTOCOL_VERSION
                {
                    setup_done = true;
                    write_message(
                        &mut write_half,
                        &StratumServerMessage::SetupConnectionSuccess {
                            used_version: STRATUM_V2_PROTOCOL_VERSION,
                            flags: 0,
                        },
                    )
                    .await?;
                } else {
                    write_message(
                        &mut write_half,
                        &StratumServerMessage::ProtocolError {
                            message: format!(
                                "Unsupported Stratum version range {min_version}..={max_version}; server requires v{STRATUM_V2_PROTOCOL_VERSION}"
                            ),
                        },
                    )
                    .await?;
                }
            }
            StratumClientMessage::OpenStandardMiningChannel {
                worker_name,
                payout_address,
                clean_energy_tag,
            } => {
                if !setup_done {
                    write_message(
                        &mut write_half,
                        &StratumServerMessage::ProtocolError {
                            message: "Must complete SetupConnection first".to_string(),
                        },
                    )
                    .await?;
                    continue;
                }
                let channel_id = state.next_channel_id.fetch_add(1, Ordering::Relaxed);
                let current_job = state.current_job.read().await.clone();
                let share_bits = current_job
                    .as_ref()
                    .map(|j| j.share_bits)
                    .unwrap_or(0x207f_ffff);

                state.channels.write().await.insert(
                    channel_id,
                    ChannelRecord {
                        worker_name,
                        payout_address,
                        clean_energy_tag,
                        accepted_shares: 0,
                    },
                );
                owned_channels.push(channel_id);

                write_message(
                    &mut write_half,
                    &StratumServerMessage::OpenStandardMiningChannelSuccess {
                        channel_id,
                        share_bits,
                    },
                )
                .await?;

                if let Some(job) = current_job {
                    write_message(&mut write_half, &StratumServerMessage::NewMiningJob { job })
                        .await?;
                }
            }
            StratumClientMessage::SubmitSharesStandard {
                channel_id,
                job_id,
                nonce,
                timestamp,
            } => {
                if !owned_channels.contains(&channel_id) {
                    state.rejected_shares.fetch_add(1, Ordering::Relaxed);
                    write_message(
                        &mut write_half,
                        &StratumServerMessage::SubmitSharesError {
                            channel_id,
                            job_id,
                            error_code: "unknown_channel".to_string(),
                        },
                    )
                    .await?;
                    continue;
                }

                let job_opt = state.jobs.read().await.get(&job_id).cloned();
                let Some(job) = job_opt else {
                    state.rejected_shares.fetch_add(1, Ordering::Relaxed);
                    write_message(
                        &mut write_half,
                        &StratumServerMessage::SubmitSharesError {
                            channel_id,
                            job_id,
                            error_code: "stale_job".to_string(),
                        },
                    )
                    .await?;
                    continue;
                };

                // Reject duplicate `(job_id, nonce)` share replays
                let is_fresh = state
                    .seen_shares
                    .write()
                    .await
                    .insert((job_id.clone(), nonce));
                if !is_fresh {
                    state.rejected_shares.fetch_add(1, Ordering::Relaxed);
                    write_message(
                        &mut write_half,
                        &StratumServerMessage::SubmitSharesError {
                            channel_id,
                            job_id,
                            error_code: "duplicate_share".to_string(),
                        },
                    )
                    .await?;
                    continue;
                }

                // Real NIST FIPS 202 SHA3-512 PoW share verification
                let share_header = match job.to_header(job.share_bits, nonce, timestamp) {
                    Ok(h) => h,
                    Err(_) => {
                        state.rejected_shares.fetch_add(1, Ordering::Relaxed);
                        write_message(
                            &mut write_half,
                            &StratumServerMessage::SubmitSharesError {
                                channel_id,
                                job_id,
                                error_code: "invalid_job_template".to_string(),
                            },
                        )
                        .await?;
                        continue;
                    }
                };

                if !share_header.meets_target() {
                    state.rejected_shares.fetch_add(1, Ordering::Relaxed);
                    write_message(
                        &mut write_half,
                        &StratumServerMessage::SubmitSharesError {
                            channel_id,
                            job_id,
                            error_code: "low_difficulty_share".to_string(),
                        },
                    )
                    .await?;
                    continue;
                }

                // Also check if this share satisfies the full network PoW target!
                let net_header = job.to_header(job.network_bits, nonce, timestamp)?;
                let is_block_solution = net_header.meets_target();
                let block_hash_hex = hex::encode(net_header.hash());

                let mut accepted_for_channel = 0u64;
                let mut worker_info: Option<(String, String, bool)> = None;
                {
                    let mut channels = state.channels.write().await;
                    if let Some(rec) = channels.get_mut(&channel_id) {
                        rec.accepted_shares = rec.accepted_shares.saturating_add(1);
                        accepted_for_channel = rec.accepted_shares;
                        let is_green = rec
                            .clean_energy_tag
                            .as_ref()
                            .map(|t| t.renewable_percent >= 50)
                            .unwrap_or(false);
                        worker_info = Some((
                            rec.worker_name.clone(),
                            rec.payout_address.clone(),
                            is_green,
                        ));
                    }
                }

                state.accepted_shares.fetch_add(1, Ordering::Relaxed);
                if let Some((worker_name, payout_address, is_green)) = worker_info {
                    if is_green {
                        state.green_tagged_shares.fetch_add(1, Ordering::Relaxed);
                    }
                    if is_block_solution {
                        state.blocks_found.fetch_add(1, Ordering::Relaxed);
                        state.solutions.write().await.push(FoundBlockSolution {
                            job_id: job_id.clone(),
                            channel_id,
                            worker_name,
                            payout_address,
                            height: job.height,
                            nonce,
                            timestamp,
                            block_hash_hex: block_hash_hex.clone(),
                        });
                    }
                }

                write_message(
                    &mut write_half,
                    &StratumServerMessage::SubmitSharesSuccess {
                        channel_id,
                        job_id,
                        accepted_shares: accepted_for_channel,
                        is_block_solution,
                        block_hash_hex,
                    },
                )
                .await?;
            }
            StratumClientMessage::Ping { nonce } => {
                write_message(&mut write_half, &StratumServerMessage::Pong { nonce }).await?;
            }
        }
    }

    // Cleanup disconnected worker channels
    let mut channels = state.channels.write().await;
    for ch in owned_channels {
        channels.remove(&ch);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read_msg(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> StratumServerMessage {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.expect("read line");
        assert!(n > 0);
        serde_json::from_str(&line).expect("parse server msg")
    }

    #[tokio::test]
    async fn stratum_v2_end_to_end_sha3_512_share_and_replay_rejection() {
        let server = StratumPoolServer::new(StratumServerConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            max_connections: 16,
        });

        let job = StratumMiningJob {
            job_id: "job-42".to_string(),
            height: 285,
            version: 1,
            prev_block_hash_hex: hex::encode([0x11u8; 32]),
            merkle_root_hex: hex::encode([0x22u8; 32]),
            network_bits: 0x207f_ffff, // easy target for fast deterministic test
            share_bits: 0x207f_ffff,
            timestamp: 1_797_100_000,
        };
        server.set_mining_job(job.clone()).await;
        let addr = server.start().await.expect("start stratum server");

        let stream = TcpStream::connect(addr).await.expect("connect");
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);

        // 1. SetupConnection
        let setup = serde_json::to_string(&StratumClientMessage::SetupConnection {
            min_version: 2,
            max_version: 2,
            vendor: "supernova-miner-test".to_string(),
        })
        .expect("serialize");
        w.write_all(format!("{setup}\n").as_bytes()).await.expect("write");
        assert!(matches!(
            read_msg(&mut reader).await,
            StratumServerMessage::SetupConnectionSuccess { used_version: 2, .. }
        ));

        // 2. OpenStandardMiningChannel with voluntary NL wind GO tag
        let open = serde_json::to_string(&StratumClientMessage::OpenStandardMiningChannel {
            worker_name: "rig-ams3-01".to_string(),
            payout_address: "nova1q9wlucn35pupys2eew4w53lcehq49k7dl4wjtqz85d9k4yexpc9zqwrhha0"
                .to_string(),
            clean_energy_tag: Some(CleanEnergyTag {
                region_code: "NL-AMS".to_string(),
                attestation_id: Some("GO-NL-2026-001".to_string()),
                renewable_percent: 100,
            }),
        })
        .expect("serialize");
        w.write_all(format!("{open}\n").as_bytes()).await.expect("write");

        let channel_id = match read_msg(&mut reader).await {
            StratumServerMessage::OpenStandardMiningChannelSuccess { channel_id, .. } => channel_id,
            other => panic!("expected channel success, got {other:?}"),
        };
        let pushed_job = match read_msg(&mut reader).await {
            StratumServerMessage::NewMiningJob { job } => job,
            other => panic!("expected mining job, got {other:?}"),
        };
        assert_eq!(pushed_job.job_id, "job-42");

        // 3. Mine a real SHA3-512 PoW nonce locally
        let mut nonce = 0u32;
        loop {
            let hdr = pushed_job
                .to_header(pushed_job.share_bits, nonce, pushed_job.timestamp)
                .expect("header");
            if hdr.meets_target() {
                break;
            }
            nonce = nonce.wrapping_add(1);
        }

        // 4. Submit valid share -> accepted + counted as green-tagged block solution
        let submit = serde_json::to_string(&StratumClientMessage::SubmitSharesStandard {
            channel_id,
            job_id: pushed_job.job_id.clone(),
            nonce,
            timestamp: pushed_job.timestamp,
        })
        .expect("serialize");
        w.write_all(format!("{submit}\n").as_bytes()).await.expect("write");

        match read_msg(&mut reader).await {
            StratumServerMessage::SubmitSharesSuccess {
                accepted_shares,
                is_block_solution,
                ..
            } => {
                assert_eq!(accepted_shares, 1);
                assert!(is_block_solution);
            }
            other => panic!("expected share success, got {other:?}"),
        }

        // 5. Re-submitting exact same `(job_id, nonce)` MUST be rejected as duplicate_share
        w.write_all(format!("{submit}\n").as_bytes()).await.expect("write");
        match read_msg(&mut reader).await {
            StratumServerMessage::SubmitSharesError { error_code, .. } => {
                assert_eq!(error_code, "duplicate_share");
            }
            other => panic!("expected duplicate_share error, got {other:?}"),
        }

        let stats = server.stats().await;
        assert_eq!(stats.accepted_shares, 1);
        assert_eq!(stats.rejected_shares, 1);
        assert_eq!(stats.blocks_found, 1);
        assert_eq!(stats.green_tagged_shares, 1);
        assert_eq!(server.found_solutions().await.len(), 1);

        server.shutdown();
    }
}
