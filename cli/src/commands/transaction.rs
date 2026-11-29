use crate::commands::{print_error, print_info, print_success};
use crate::config::{Config, OutputFormat};
use crate::rpc::RpcClient;
use crate::wallet::WalletManager;
use anyhow::Result;
use chrono::TimeZone;
use colored::*;
use dialoguer::Confirm;
use indicatif::{ProgressBar, ProgressStyle};
use prettytable::{Cell, Row, Table};
use std::time::Duration;

pub async fn send(config: &Config, to: String, amount: f64) -> Result<()> {
    let client = RpcClient::new(config.rpc_url.clone(), config.timeout)?;

    // Validate recipient address
    if !client.validate_address(&to).await? {
        print_error("Invalid recipient address");
        return Ok(());
    }

    // Validate amount
    if amount <= 0.0 {
        print_error("Amount must be greater than 0");
        return Ok(());
    }

    println!("\n{}", "Transaction Details".bold().yellow());
    println!("{}", "=".repeat(50));
    println!("To: {}", to.cyan());
    println!("Amount: {} NOVA", format!("{:.8}", amount).yellow());

    // Query node for live fee rate estimate (falls back to mempool minimum / default)
    let estimated_fee = client.estimate_smart_fee(6).await.unwrap_or(0.0001);
    println!(
        "Estimated Fee: {} NOVA",
        format!("{:.8}", estimated_fee).yellow()
    );
    println!(
        "Total: {} NOVA",
        format!("{:.8}", amount + estimated_fee).yellow().bold()
    );

    if !Confirm::new()
        .with_prompt("Confirm transaction?")
        .default(false)
        .interact()?
    {
        println!("Transaction cancelled.");
        return Ok(());
    }

    // Show progress
    let pb = ProgressBar::new_spinner();
    pb.set_style(
        ProgressStyle::default_spinner()
            .template("{spinner:.green} {msg}")
            .unwrap(),
    );
    pb.set_message("Broadcasting transaction...");
    pb.enable_steady_tick(Duration::from_millis(100));

    // Send transaction
    match client.send_transaction(&to, amount).await {
        Ok(txid) => {
            pb.finish_and_clear();
            print_success("Transaction sent successfully!");

            match &config.output_format {
                OutputFormat::Json => {
                    println!(
                        "{}",
                        serde_json::json!({
                            "txid": txid,
                            "to": to,
                            "amount": amount,
                            "fee": estimated_fee,
                        })
                    );
                }
                _ => {
                    println!("\nTransaction ID: {}", txid.cyan().bold());
                    println!(
                        "Track at: https://explorer.testnet.supernovanetwork.xyz/tx/{}",
                        txid
                    );
                }
            }
        }
        Err(e) => {
            pb.finish_and_clear();
            print_error(&format!("Failed to send transaction: {}", e));
        }
    }

    Ok(())
}

pub async fn get(config: &Config, txid: String) -> Result<()> {
    let client = RpcClient::new(config.rpc_url.clone(), config.timeout)?;

    print_info(&format!("Fetching transaction {}...", &txid[..8]));

    match client.get_transaction(&txid).await {
        Ok(tx) => match &config.output_format {
            OutputFormat::Json => {
                println!("{}", serde_json::to_string_pretty(&tx)?);
            }
            _ => {
                println!("\n{}", "Transaction Details".bold().green());
                println!("{}", "=".repeat(70));

                let mut table = Table::new();
                table.add_row(Row::new(vec![
                    Cell::new("Transaction ID").style_spec("bFg"),
                    Cell::new(&tx.txid),
                ]));
                table.add_row(Row::new(vec![
                    Cell::new("Size").style_spec("bFg"),
                    Cell::new(&format!("{} bytes", tx.size)),
                ]));
                table.add_row(Row::new(vec![
                    Cell::new("Version").style_spec("bFg"),
                    Cell::new(&format!("{}", tx.version)),
                ]));
                table.add_row(Row::new(vec![
                    Cell::new("Locktime").style_spec("bFg"),
                    Cell::new(&format!("{}", tx.locktime)),
                ]));

                if tx.confirmations > 0 {
                    table.add_row(Row::new(vec![
                        Cell::new("Status").style_spec("bFg"),
                        Cell::new(&format!("Confirmed ({} confirmations)", tx.confirmations))
                            .style_spec("Fg"),
                    ]));

                    if let Some(block_hash) = &tx.block_hash {
                        table.add_row(Row::new(vec![
                            Cell::new("Block").style_spec("bFg"),
                            Cell::new(&format!("{}...{}", &block_hash[..8], &block_hash[56..])),
                        ]));
                    }

                    if let Some(time) = tx.time {
                        let dt = chrono::Local.timestamp_opt(time as i64, 0).unwrap();
                        table.add_row(Row::new(vec![
                            Cell::new("Time").style_spec("bFg"),
                            Cell::new(&dt.format("%Y-%m-%d %H:%M:%S").to_string()),
                        ]));
                    }
                } else {
                    table.add_row(Row::new(vec![
                        Cell::new("Status").style_spec("bFg"),
                        Cell::new("Unconfirmed").style_spec("Fy"),
                    ]));
                }

                table.printstd();
            }
        },
        Err(e) => {
            print_error(&format!("Failed to get transaction: {}", e));
        }
    }

    Ok(())
}

pub async fn history(config: &Config, address: Option<String>) -> Result<()> {
    let client = RpcClient::new(config.rpc_url.clone(), config.timeout)?;

    let addr = if let Some(a) = address {
        a
    } else {
        // Try to get address from default wallet
        let wallet_manager = WalletManager::new(Config::wallet_dir()?)?;
        let wallets = wallet_manager.list_wallets()?;

        if wallets.is_empty() {
            print_error("No wallets found. Create one first or specify an address.");
            return Ok(());
        }

        // For simplicity, use the first address of the first wallet
        let wallet = wallet_manager.load_wallet(&wallets[0])?;
        if wallet.addresses.is_empty() {
            print_error("Wallet has no addresses.");
            return Ok(());
        }

        wallet.addresses[0].address.clone()
    };

    let short_addr = format_short_id(&addr);
    print_info(&format!("Fetching transaction history for {}...", short_addr));

    let history = match client.list_transactions(&addr, 50).await {
        Ok(txs) => txs,
        Err(e) => {
            print_error(&format!("Failed to fetch transaction history from node: {}", e));
            return Ok(());
        }
    };

    match &config.output_format {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&history)?);
        }
        _ => {
            println!(
                "\n{}",
                format!("Transaction History for {}", short_addr)
                    .bold()
                    .green()
            );
            println!("{}", "=".repeat(80));

            if history.is_empty() {
                print_info("No transactions found");
            } else {
                let mut table = Table::new();
                table.add_row(Row::new(vec![
                    Cell::new("Time").style_spec("bFg"),
                    Cell::new("Type").style_spec("bFg"),
                    Cell::new("Amount").style_spec("bFg"),
                    Cell::new("Confirmations").style_spec("bFg"),
                    Cell::new("Transaction ID").style_spec("bFg"),
                ]));

                for tx in &history {
                    let Some(tx_obj) = tx.as_object() else {
                        continue;
                    };
                    let ts = tx_obj.get("time").and_then(|v| v.as_i64()).unwrap_or(0);
                    let time_str = match chrono::Local.timestamp_opt(ts, 0).single() {
                        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
                        None => "unknown".to_string(),
                    };
                    let tx_type = tx_obj
                        .get("type")
                        .or_else(|| tx_obj.get("category"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown");
                    let amount = tx_obj.get("amount").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let confirmations = tx_obj
                        .get("confirmations")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let txid = tx_obj
                        .get("txid")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");

                    let type_cell = if tx_type == "receive" {
                        Cell::new("↓ Receive").style_spec("Fg")
                    } else {
                        Cell::new("↑ Send").style_spec("Fr")
                    };

                    let amount_cell = if tx_type == "receive" {
                        Cell::new(&format!("+{:.8}", amount)).style_spec("Fg")
                    } else {
                        Cell::new(&format!("-{:.8}", amount.abs())).style_spec("Fr")
                    };

                    table.add_row(Row::new(vec![
                        Cell::new(&time_str),
                        type_cell,
                        amount_cell,
                        Cell::new(&format!("{}", confirmations)),
                        Cell::new(&format_short_id(txid)),
                    ]));
                }

                table.printstd();
            }
        }
    }

    Ok(())
}

fn format_short_id(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 16 {
        id.to_string()
    } else {
        let prefix: String = chars[..8].iter().collect();
        let suffix: String = chars[chars.len() - 8..].iter().collect();
        format!("{}...{}", prefix, suffix)
    }
}
