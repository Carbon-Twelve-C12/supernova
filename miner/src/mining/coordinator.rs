use super::reward::EnvironmentalProfile;
use super::template::{BlockTemplate, MempoolInterface};
use super::worker::MiningWorker;
use supernova_core::config::NetworkType;
use supernova_core::types::block::Block;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{error, info};

pub struct MiningMetrics {
    total_hash_rate: AtomicU64,
    blocks_found: AtomicU64,
    active_workers: AtomicU64,
    start_time: Instant,
    last_hash_time: std::sync::Mutex<Option<Instant>>,
}

impl Default for MiningMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl MiningMetrics {
    pub fn new() -> Self {
        Self {
            total_hash_rate: AtomicU64::new(0),
            blocks_found: AtomicU64::new(0),
            active_workers: AtomicU64::new(0),
            start_time: Instant::now(),
            last_hash_time: std::sync::Mutex::new(None),
        }
    }

    pub fn record_hash(&self, _worker_id: usize, hashes: u64) {
        self.total_hash_rate
            .fetch_add(hashes, Ordering::Relaxed);
        let mut guard = self
            .last_hash_time
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(Instant::now());
    }

    pub fn record_block(&self) {
        self.blocks_found.fetch_add(1, Ordering::Relaxed);
    }

    pub fn get_stats(&self) -> MiningStats {
        MiningStats {
            hash_rate: self.total_hash_rate.load(Ordering::Relaxed),
            blocks_found: self.blocks_found.load(Ordering::Relaxed),
            active_workers: self.active_workers.load(Ordering::Relaxed),
            uptime: self.start_time.elapsed(),
            last_hash: *self
                .last_hash_time
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        }
    }
}

#[derive(Debug)]
pub struct MiningStats {
    pub hash_rate: u64,
    pub blocks_found: u64,
    pub active_workers: u64,
    pub uptime: Duration,
    pub last_hash: Option<Instant>,
}

#[derive(Clone)]
pub struct Miner {
    workers: Vec<Arc<MiningWorker>>,
    current_difficulty_target: Arc<AtomicU32>,
    stop_signal: Arc<AtomicBool>,
    block_sender: mpsc::Sender<Block>,
    num_threads: usize,
    mempool: Arc<dyn MempoolInterface + Send + Sync>,
    reward_address: Vec<u8>,
    metrics: Arc<MiningMetrics>,
    shared_template: Option<Arc<tokio::sync::Mutex<BlockTemplate>>>,
    template_refresh_signal: Arc<AtomicBool>,
    environmental_profile: Option<EnvironmentalProfile>,
    current_height: Arc<AtomicU64>,
    network: NetworkType,
}

impl Miner {
    pub fn new(
        num_threads: usize,
        initial_target: u32,
        mempool: Arc<dyn MempoolInterface + Send + Sync>,
        reward_address: Vec<u8>,
        network: NetworkType,
    ) -> (Self, mpsc::Receiver<Block>) {
        let (tx, rx) = mpsc::channel(100);
        let stop_signal = Arc::new(AtomicBool::new(false));
        let metrics = Arc::new(MiningMetrics::new());
        let template_refresh_signal = Arc::new(AtomicBool::new(false));
        let current_height = Arc::new(AtomicU64::new(0));

        let mut workers = Vec::with_capacity(num_threads);
        for i in 0..num_threads {
            workers.push(Arc::new(MiningWorker::new(
                Arc::clone(&stop_signal),
                tx.clone(),
                AtomicU32::new(initial_target),
                i,
                Arc::clone(&mempool),
                Arc::clone(&current_height),
                None, // environmental_profile will be set later
                network,
            )));
        }

        (
            Self {
                workers,
                current_difficulty_target: Arc::new(AtomicU32::new(initial_target)),
                stop_signal,
                block_sender: tx,
                num_threads,
                mempool,
                reward_address,
                metrics,
                shared_template: None,
                template_refresh_signal,
                environmental_profile: None,
                current_height,
                network,
            },
            rx,
        )
    }

    pub async fn start_mining(
        &self,
        _version: u32,
        _prev_block_hash: [u8; 32],
        _current_height: u64,
    ) -> Result<(), String> {
        // Prevent concurrent overlapping mining sessions (SingleActiveSession in specs/MinerLifecycle.tla)
        if self
            .metrics
            .active_workers
            .compare_exchange(
                0,
                self.num_threads as u64,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_err()
        {
            return Err("Mining session is already running".to_string());
        }

        // Clear any prior stop/pause signals so restarts run cleanly (NoStaleStopOnMining)
        self.stop_signal.store(false, Ordering::Release);
        for worker in &self.workers {
            worker.pause_signal.store(false, Ordering::Release);
        }

        info!(
            "Starting mining with {} workers at height {}",
            self.num_threads, _current_height
        );

        // Update current height for all workers
        self.current_height
            .store(_current_height, Ordering::Relaxed);

        let template = BlockTemplate::new(
            _version,
            _prev_block_hash,
            self.current_difficulty_target.load(Ordering::Relaxed),
            self.reward_address.clone(),
            self.mempool.as_ref(),
            _current_height,
            self.environmental_profile.as_ref(),
            self.network,
        )
        .await;
        let shared_template = Arc::new(tokio::sync::Mutex::new(template));

        let template_refresh_handle = self.start_template_refresh_task(
            Arc::clone(&shared_template),
            _version,
            _prev_block_hash,
            _current_height,
        );

        let mut handles = Vec::new();
        let metrics = Arc::clone(&self.metrics);

        let metrics_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(10));
            loop {
                interval.tick().await;
                let stats = metrics.get_stats();
                info!("Mining stats: {:?}", stats);
            }
        });

        for worker in &self.workers {
            let worker = Arc::clone(worker);
            let reward_address = self.reward_address.clone();
            let template = Arc::clone(&shared_template);

            handles.push(tokio::spawn(async move {
                worker
                    .mine_block_with_template(_version, _prev_block_hash, reward_address, template)
                    .await
            }));
        }

        for handle in handles {
            if let Err(e) = handle.await {
                error!("Mining task error: {}", e);
            }
        }

        metrics_handle.abort();
        template_refresh_handle.abort();
        self.metrics.active_workers.store(0, Ordering::SeqCst);
        Ok(())
    }

    fn start_template_refresh_task(
        &self,
        shared_template: Arc<tokio::sync::Mutex<BlockTemplate>>,
        _version: u32,
        _prev_block_hash: [u8; 32],
        _current_height: u64,
    ) -> tokio::task::JoinHandle<()> {
        let mempool = Arc::clone(&self.mempool);
        let _reward_address = self.reward_address.clone();
        let template_refresh_signal = Arc::clone(&self.template_refresh_signal);

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(3));

            loop {
                interval.tick().await;

                let needs_refresh = {
                    let template = shared_template.lock().await;
                    template.needs_refresh() || template_refresh_signal.load(Ordering::Relaxed)
                };

                if needs_refresh {
                    let mut template = shared_template.lock().await;
                    template.update_transactions(&*mempool).await;
                    template_refresh_signal.store(false, Ordering::Relaxed);
                    info!("Block template refreshed with new transactions");
                }
            }
        })
    }

    pub fn stop_mining(&self) {
        self.stop_signal.store(true, Ordering::Release);
        info!("Mining stopped");
    }

    pub fn request_template_refresh(&self) {
        self.template_refresh_signal.store(true, Ordering::Relaxed);
    }

    /// Update difficulty target (should be called by node with secure difficulty adjustment)
    pub fn update_difficulty_target(&self, new_target: u32) {
        self.current_difficulty_target
            .store(new_target, Ordering::Relaxed);
        for worker in &self.workers {
            worker.update_target(new_target);
        }
        info!("Updated mining difficulty target to: 0x{:08x}", new_target);
    }

    // Helper method to get current target
    pub fn get_current_target(&self) -> u32 {
        self.current_difficulty_target.load(Ordering::Relaxed)
    }

    // Helper method to get metrics
    pub fn get_metrics(&self) -> Arc<MiningMetrics> {
        Arc::clone(&self.metrics)
    }

    /// Set the environmental profile for mining rewards
    pub fn set_environmental_profile(&mut self, profile: EnvironmentalProfile) {
        self.environmental_profile = Some(profile);
    }
}

impl MiningWorker {
    pub fn update_target(&self, new_target: u32) {
        self.target.store(new_target, Ordering::Relaxed);
    }

    pub async fn mine_block_with_template(
        &self,
        _version: u32,
        _prev_block_hash: [u8; 32],
        _reward_address: Vec<u8>,
        shared_template: Arc<tokio::sync::Mutex<BlockTemplate>>,
    ) -> Result<(), String> {
        let mut attempts = 0;
        let update_interval = 100_000;
        let metrics_interval = 1_000_000;
        let start_time = Instant::now();
        let mut current_nonce = self.worker_id as u32 * 1_000_000;

        while !self.stop_signal.load(Ordering::Acquire) {
            while self.pause_signal.load(Ordering::Acquire) {
                if self.stop_signal.load(Ordering::Acquire) {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }

            if attempts % metrics_interval == 0 {
                self.metrics
                    .update_hash_rate(attempts as u64, start_time.elapsed());
                tracing::info!(
                    "Worker {} - Mining stats: {:?}",
                    self.worker_id,
                    self.metrics.get_stats()
                );
            }

            // Clone block template under lock and set starting nonce in O(1) outside the lock (W3-03)
            let mut block = {
                let template = shared_template.lock().await;
                template.create_block()
            };
            block.header.set_nonce(current_nonce);

            for _ in 0..update_interval {
                if self.check_proof_of_work(&block) {
                    self.metrics.record_block_found();
                    tracing::info!(
                        "Worker {} - Found valid block after {} attempts!",
                        self.worker_id,
                        attempts
                    );
                    self.block_sender
                        .send(block)
                        .await
                        .map_err(|e| e.to_string())?;
                    return Ok(());
                }
                block.increment_nonce();
                attempts += 1;
                current_nonce = current_nonce.wrapping_add(1);
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use supernova_core::types::transaction::Transaction;
    use std::sync::Arc;

    struct MockMempool;

    #[async_trait]
    impl MempoolInterface for MockMempool {
        async fn get_transactions(&self, _max_size: usize) -> Vec<Transaction> {
            Vec::new()
        }
    }

    #[tokio::test]
    async fn test_miner_creation() {
        let mempool = Arc::new(MockMempool);
        let reward_address = vec![1, 2, 3, 4];
        let (miner, _rx) = Miner::new(
            4,
            0x1d00ffff,
            mempool,
            reward_address,
            NetworkType::Regtest,
        );
        assert_eq!(miner.num_threads, 4);
        assert_eq!(miner.get_current_target(), 0x1d00ffff);
    }

    #[tokio::test]
    async fn test_mining_start_stop() {
        let mempool = Arc::new(MockMempool);
        let reward_address = vec![1, 2, 3, 4];
        let (miner, mut rx) = Miner::new(
            1,
            0x207fffff,
            mempool,
            reward_address,
            NetworkType::Regtest,
        );

        // Clone miner for the spawned task
        let mining_miner = miner.clone();
        let mining_handle = tokio::spawn(async move {
            mining_miner.start_mining(1, [0u8; 32], 0).await.unwrap();
        });

        tokio::select! {
            Some(block) = rx.recv() => {
                assert!(block.validate());
            }
            _ = tokio::time::sleep(tokio::time::Duration::from_secs(5)) => {
                miner.stop_mining();
            }
        }

        mining_handle.await.unwrap();
    }

    #[tokio::test]
    async fn test_difficulty_adjustment() {
        let mempool = Arc::new(MockMempool);
        let reward_address = vec![1, 2, 3, 4];
        let (miner, _rx) = Miner::new(
            1,
            0x1d00ffff,
            mempool,
            reward_address,
            NetworkType::Regtest,
        );
        let initial_target = miner.get_current_target();

        // Test difficulty update (simulating node calling with new target)
        let new_target = initial_target / 2; // Simulate difficulty increase
        miner.update_difficulty_target(new_target);
        assert_eq!(miner.get_current_target(), new_target);
    }

    #[tokio::test]
    async fn test_mining_metrics() {
        let mempool = Arc::new(MockMempool);
        let reward_address = vec![1, 2, 3, 4];
        let (miner, _rx) = Miner::new(
            2,
            u32::MAX,
            mempool,
            reward_address,
            NetworkType::Regtest,
        );

        let metrics = miner.get_metrics();
        let initial_stats = metrics.get_stats();
        assert_eq!(initial_stats.blocks_found, 0);
        assert_eq!(initial_stats.hash_rate, 0);

        metrics.record_block();
        let updated_stats = metrics.get_stats();
        assert_eq!(updated_stats.blocks_found, 1);
    }
}
