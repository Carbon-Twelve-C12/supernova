use crate::commands::{print_error, print_info, print_success, print_warning};
use crate::config::{Config, OutputFormat};
use crate::rpc::RpcClient;
use anyhow::Result;
use colored::*;
use dialoguer::{Confirm, Input};
use indicatif::{ProgressBar, ProgressStyle};
use prettytable::{Cell, Row, Table};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub async fn status(config: &Config) -> Result<()> {
    let client = RpcClient::new(config.rpc_url.clone(), config.timeout)?;

    print_info("Fetching mining status...");

    match client.get_mining_info().await {
        Ok(info) => match &config.output_format {
            OutputFormat::Json => {
                println!("{}", serde_json::to_string_pretty(&info)?);
            }
            _ => {
                println!("\n{}", "Mining Status".bold().green());
                println!("{}", "=".repeat(50));

                let mut table = Table::new();
                table.add_row(Row::new(vec![
                    Cell::new("Mining Active").style_spec("bFg"),
                    Cell::new(if info.mining_enabled { "Yes" } else { "No" })
                        .style_spec(if info.mining_enabled { "Fg" } else { "Fr" }),
                ]));
                table.add_row(Row::new(vec![
                    Cell::new("Current Height").style_spec("bFg"),
                    Cell::new(&format!("{}", info.blocks)),
                ]));
                table.add_row(Row::new(vec![
                    Cell::new("Network Difficulty").style_spec("bFg"),
                    Cell::new(&format!("{:.6}", info.difficulty)),
                ]));
                table.add_row(Row::new(vec![
                    Cell::new("Network Hashrate").style_spec("bFg"),
                    Cell::new(&format_hashrate(info.network_hashrate)),
                ]));

                if info.mining_enabled {
                    table.add_row(Row::new(vec![
                        Cell::new("Mining Threads").style_spec("bFg"),
                        Cell::new(&format!("{}", info.threads)),
                    ]));
                }

                table.printstd();

                if !info.mining_enabled {
                    print_info("Mining is not active. Start with 'supernova mining start'");
                }
            }
        },
        Err(e) => {
            print_error(&format!("Failed to get mining info: {}", e));
        }
    }

    Ok(())
}

pub async fn start(config: &Config, threads: Option<u32>) -> Result<()> {
    let client = RpcClient::new(config.rpc_url.clone(), config.timeout)?;

    // Get current mining info
    let current_info = client.get_mining_info().await?;

    if current_info.mining_enabled {
        print_warning("Mining is already active");
        return Ok(());
    }

    // Get number of threads
    let thread_count = if let Some(t) = threads {
        t
    } else {
        let cpu_count = num_cpus::get() as u32;
        let default_threads = (cpu_count / 2).max(1);

        let input: String = Input::new()
            .with_prompt(format!(
                "Number of mining threads (1-{}, default: {})",
                cpu_count, default_threads
            ))
            .default(default_threads.to_string())
            .interact_text()?;

        input
            .parse::<u32>()
            .unwrap_or(default_threads)
            .min(cpu_count)
            .max(1)
    };

    println!("\n{}", "Mining Configuration".bold().yellow());
    println!("{}", "=".repeat(50));
    println!("Threads: {}", thread_count);
    println!("Network Difficulty: {:.6}", current_info.difficulty);
    println!(
        "Network Hashrate: {}",
        format_hashrate(current_info.network_hashrate)
    );

    print_warning("Mining will use significant CPU resources");

    if !Confirm::new()
        .with_prompt("Start mining?")
        .default(true)
        .interact()?
    {
        println!("Mining cancelled.");
        return Ok(());
    }

    // Show progress
    let pb = ProgressBar::new_spinner();
    pb.set_style(
        ProgressStyle::default_spinner()
            .template("{spinner:.green} {msg}")
            .unwrap(),
    );
    pb.set_message("Starting mining...");
    pb.enable_steady_tick(Duration::from_millis(100));

    match client.start_mining(thread_count).await {
        Ok(_) => {
            pb.finish_and_clear();
            print_success(&format!("Mining started with {} threads", thread_count));
            println!("\n{}", "Mining Tips:".bold().blue());
            println!("• Monitor your system temperature");
            println!("• Use renewable energy");
            println!("• Check status with 'supernova mining status'");
            println!("• Stop mining with 'supernova mining stop'");
        }
        Err(e) => {
            pb.finish_and_clear();
            print_error(&format!("Failed to start mining: {}", e));
        }
    }

    Ok(())
}

pub async fn stop(config: &Config) -> Result<()> {
    let client = RpcClient::new(config.rpc_url.clone(), config.timeout)?;

    // Check if mining is active
    let info = client.get_mining_info().await?;

    if !info.mining_enabled {
        print_info("Mining is not currently active");
        return Ok(());
    }

    if !Confirm::new()
        .with_prompt("Stop mining?")
        .default(true)
        .interact()?
    {
        println!("Cancelled.");
        return Ok(());
    }

    match client.stop_mining().await {
        Ok(_) => {
            print_success("Mining stopped");
        }
        Err(e) => {
            print_error(&format!("Failed to stop mining: {}", e));
        }
    }

    Ok(())
}

pub async fn benchmark(config: &Config) -> Result<()> {
    println!("\n{}", "Mining Benchmark (SHA-256d)".bold().green());
    println!("{}", "=".repeat(50));

    let cpu_count = num_cpus::get().max(1);
    let mut thread_configs: Vec<usize> = vec![1];
    if cpu_count >= 2 {
        let half = (cpu_count / 2).max(1);
        if !thread_configs.contains(&half) {
            thread_configs.push(half);
        }
        if !thread_configs.contains(&cpu_count) {
            thread_configs.push(cpu_count);
        }
    }

    let duration_per_config = Duration::from_secs(2);
    print_info(&format!(
        "Measuring double-SHA256 throughput across {} configuration(s) ({}s each)...",
        thread_configs.len(),
        duration_per_config.as_secs()
    ));

    let pb = ProgressBar::new(thread_configs.len() as u64);
    if let Ok(style) = ProgressStyle::default_bar()
        .template("{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {pos}/{len} configs")
    {
        pb.set_style(style.progress_chars("#>-"));
    }

    let mut measured_results: Vec<(String, u64)> = Vec::with_capacity(thread_configs.len());

    for &threads in &thread_configs {
        let hashrate = measure_sha256d_hashrate(threads, duration_per_config);
        let label = if threads == 1 {
            "1 thread".to_string()
        } else {
            format!("{} threads", threads)
        };
        measured_results.push((label, hashrate));
        pb.inc(1);
    }

    pb.finish_and_clear();

    match &config.output_format {
        OutputFormat::Json => {
            let results: Vec<serde_json::Value> = measured_results
                .iter()
                .map(|(threads, hashrate)| {
                    serde_json::json!({
                        "configuration": threads,
                        "hashrate": hashrate,
                        "hashrate_formatted": format_hashrate(*hashrate as f64),
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&results)?);
        }
        _ => {
            println!("\n{}", "Benchmark Results".bold().green());

            let mut table = Table::new();
            table.add_row(Row::new(vec![
                Cell::new("Configuration").style_spec("bFg"),
                Cell::new("Hashrate").style_spec("bFg"),
                Cell::new("Relative Scaling").style_spec("bFg"),
            ]));

            let max_hashrate = measured_results
                .iter()
                .map(|(_, h)| *h)
                .max()
                .unwrap_or(1)
                .max(1);

            for (config_name, hashrate) in &measured_results {
                let efficiency = (*hashrate as f64 / max_hashrate as f64 * 100.0) as u32;

                table.add_row(Row::new(vec![
                    Cell::new(config_name),
                    Cell::new(&format_hashrate(*hashrate as f64)),
                    Cell::new(&format!("{}%", efficiency)).style_spec(if efficiency > 80 {
                        "Fg"
                    } else if efficiency > 60 {
                        "Fy"
                    } else {
                        "Fr"
                    }),
                ]));
            }

            table.printstd();

            println!("\n{}", "Recommendations:".bold().blue());
            println!("• Use {} thread(s) for balanced efficiency", (cpu_count / 2).max(1));
            println!("• Monitor CPU temperature during mining");
            println!("• Consider your electricity costs");
        }
    }

    Ok(())
}

/// Measure actual double-SHA256 hashing throughput over `duration` using `threads` workers.
fn measure_sha256d_hashrate(threads: usize, duration: Duration) -> u64 {
    let stop = Arc::new(AtomicBool::new(false));
    let total_hashes = Arc::new(AtomicU64::new(0));
    let start = Instant::now();

    let mut handles = Vec::with_capacity(threads);
    for worker_id in 0..threads {
        let stop_flag = Arc::clone(&stop);
        let counter = Arc::clone(&total_hashes);
        handles.push(std::thread::spawn(move || {
            let mut header = [0u8; 80];
            header[0..8].copy_from_slice(&(worker_id as u64).to_le_bytes());
            let mut nonce: u64 = 0;
            let mut local_count: u64 = 0;

            while !stop_flag.load(Ordering::Relaxed) {
                for _ in 0..1024 {
                    header[72..80].copy_from_slice(&nonce.to_le_bytes());
                    let first = Sha256::digest(header);
                    let second = Sha256::digest(first);
                    std::hint::black_box(second);
                    nonce = nonce.wrapping_add(1);
                }
                local_count = local_count.saturating_add(1024);
            }
            counter.fetch_add(local_count, Ordering::Relaxed);
        }));
    }

    std::thread::sleep(duration);
    stop.store(true, Ordering::Relaxed);
    for handle in handles {
        let _ = handle.join();
    }

    let elapsed_secs = start.elapsed().as_secs_f64().max(0.001);
    (total_hashes.load(Ordering::Relaxed) as f64 / elapsed_secs) as u64
}

// Helper function to format hashrate
fn format_hashrate(hashrate: f64) -> String {
    const UNITS: &[&str] = &["H/s", "KH/s", "MH/s", "GH/s", "TH/s", "PH/s"];
    let mut rate = hashrate;
    let mut unit_index = 0;

    while rate >= 1000.0 && unit_index < UNITS.len() - 1 {
        rate /= 1000.0;
        unit_index += 1;
    }

    format!("{:.2} {}", rate, UNITS[unit_index])
}

// Add this to Cargo.toml dependencies
// num_cpus = "1.15"
