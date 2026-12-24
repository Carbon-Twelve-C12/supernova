use anyhow::{Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct RpcClient {
    client: Client,
    url: String,
    api_key: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RpcRequest {
    jsonrpc: String,
    method: String,
    params: serde_json::Value,
    id: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RpcResponse<T> {
    jsonrpc: String,
    result: Option<T>,
    error: Option<RpcError>,
    id: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RpcError {
    code: i32,
    message: String,
    data: Option<serde_json::Value>,
}

// Common RPC response types
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BlockchainInfo {
    pub chain: String,
    pub blocks: u64,
    pub headers: u64,
    pub best_block_hash: String,
    pub difficulty: f64,
    pub verification_progress: f64,
    pub chain_work: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct NodeInfo {
    pub version: String,
    pub protocol_version: u32,
    pub network: String,
    pub connections: u32,
    pub uptime: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PeerInfo {
    pub id: String,
    pub addr: String,
    pub version: String,
    pub services: String,
    pub last_send: u64,
    pub last_recv: u64,
    pub connection_time: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MempoolInfo {
    pub size: u32,
    pub bytes: u64,
    pub usage: u64,
    pub max_mempool: u64,
    pub mempool_min_fee: f64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TransactionInfo {
    pub txid: String,
    pub size: u32,
    pub version: u32,
    pub locktime: u32,
    pub confirmations: u32,
    pub block_hash: Option<String>,
    pub time: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AddressBalance {
    pub address: String,
    pub balance: f64,
    pub confirmed: f64,
    pub unconfirmed: f64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MiningInfo {
    pub blocks: u64,
    pub difficulty: f64,
    pub network_hashrate: f64,
    pub mining_enabled: bool,
    pub threads: u32,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct EnvironmentalMetrics {
    pub carbon_footprint: f64,
    pub renewable_percentage: f64,
    pub green_miners: u32,
    pub carbon_credits_earned: f64,
}

/// A block holds up to 16 MiB, which hex doubles. Nothing a node answers is larger.
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

impl RpcClient {
    pub fn new(url: String, timeout: u64) -> Result<Self> {
        Self::new_with_auth(url, timeout, std::env::var("SUPERNOVA_API_KEY").ok())
    }

    pub fn new_with_auth(url: String, timeout: u64, api_key: Option<String>) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(timeout))
            // The API key and the request are meant for this server only.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("Failed to create HTTP client")?;

        Ok(Self {
            client,
            url,
            api_key,
        })
    }

    pub async fn call<T>(&self, method: &str, params: serde_json::Value) -> Result<T>
    where
        T: for<'de> Deserialize<'de>,
    {
        let request = RpcRequest {
            jsonrpc: "2.0".to_string(),
            method: method.to_string(),
            params,
            id: 1,
        };

        let mut req_builder = self.client.post(&self.url).json(&request);
        if let Some(ref key) = self.api_key {
            if !key.trim().is_empty() {
                req_builder = req_builder.bearer_auth(key.trim());
            }
        }

        let mut response = req_builder
            .send()
            .await
            .context("Failed to send RPC request")?;

        if response.status().is_redirection() {
            let target = response
                .headers()
                .get(reqwest::header::LOCATION)
                .map(|v| {
                    String::from_utf8_lossy(v.as_bytes())
                        .chars()
                        .take(256)
                        .collect::<String>()
                })
                .unwrap_or_default();
            anyhow::bail!(
                "{} answered with a redirect to {:?} (HTTP {}), which is not followed. \
                 If you trust that address, pass it as --rpc-url",
                self.url,
                target,
                response.status()
            );
        }

        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .context("Failed to read RPC response")?
        {
            if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                anyhow::bail!("The RPC response is too large");
            }
            body.extend_from_slice(&chunk);
        }
        let rpc_response: RpcResponse<T> =
            serde_json::from_slice(&body).context("Failed to parse RPC response")?;

        if let Some(error) = rpc_response.error {
            anyhow::bail!("RPC error {}: {}", error.code, error.message);
        }

        rpc_response.result.context("Empty RPC response")
    }

    // Blockchain methods
    pub async fn get_blockchain_info(&self) -> Result<BlockchainInfo> {
        self.call("getblockchaininfo", json!([])).await
    }

    pub async fn get_node_info(&self) -> Result<NodeInfo> {
        self.call("getinfo", json!([])).await
    }

    pub async fn get_peer_info(&self) -> Result<Vec<PeerInfo>> {
        self.call("getpeerinfo", json!([])).await
    }

    pub async fn get_mempool_info(&self) -> Result<MempoolInfo> {
        self.call("getmempoolinfo", json!([])).await
    }

    pub async fn get_mining_info(&self) -> Result<MiningInfo> {
        self.call("getmininginfo", json!([])).await
    }

    pub async fn get_environmental_metrics(&self) -> Result<EnvironmentalMetrics> {
        self.call("getenvironmentalmetrics", json!([])).await
    }

    // Address methods
    pub async fn get_balance(&self, address: &str) -> Result<AddressBalance> {
        self.call("getaddressbalance", json!([address])).await
    }

    pub async fn get_new_address(&self) -> Result<String> {
        self.call("getnewaddress", json!([])).await
    }

    // Transaction methods
    pub async fn send_transaction(&self, to: &str, amount: f64) -> Result<String> {
        self.call("sendtoaddress", json!([to, amount])).await
    }

    pub async fn get_transaction(&self, txid: &str) -> Result<TransactionInfo> {
        self.call("gettransaction", json!([txid])).await
    }

    pub async fn list_transactions(
        &self,
        address: &str,
        count: usize,
    ) -> Result<Vec<serde_json::Value>> {
        self.call("listtransactions", json!([address, count])).await
    }

    pub async fn estimate_smart_fee(&self, target_blocks: u32) -> Result<f64> {
        #[derive(Deserialize)]
        struct FeeEstimate {
            feerate: Option<f64>,
        }

        if let Ok(est) = self
            .call::<FeeEstimate>("estimatesmartfee", json!([target_blocks]))
            .await
        {
            if let Some(rate) = est.feerate {
                if rate.is_finite() && rate > 0.0 {
                    return Ok(rate);
                }
            }
        }
        let info = self.get_mempool_info().await?;
        Ok(info.mempool_min_fee.max(0.0001))
    }

    // Mining methods
    pub async fn start_mining(&self, threads: u32) -> Result<bool> {
        self.call("setgenerate", json!([true, threads])).await
    }

    pub async fn stop_mining(&self) -> Result<bool> {
        self.call("setgenerate", json!([false])).await
    }

    // Utility methods
    pub async fn validate_address(&self, address: &str) -> Result<bool> {
        #[derive(Deserialize)]
        struct ValidateResult {
            isvalid: bool,
        }

        let result: ValidateResult = self.call("validateaddress", json!([address])).await?;
        Ok(result.isvalid)
    }

    pub async fn ping(&self) -> Result<()> {
        self.call::<serde_json::Value>("ping", json!([])).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Answer every request with `response`, and count the requests.
    async fn serve(response: String) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let mut request = Vec::new();
                while !request.ends_with(b"}")
                    && stream.read_buf(&mut request).await.unwrap_or(0) > 0
                {}
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        (url, requests)
    }

    #[tokio::test]
    async fn redirects_are_reported_and_not_followed() {
        let body = r#"{"jsonrpc":"2.0","result":7,"error":null,"id":1}"#;
        let (target, requests) = serve(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
        .await;
        let (url, _) = serve(format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ))
        .await;
        let call = |url: String| async move {
            let client = RpcClient::new_with_auth(url, 10, Some("key".to_string())).unwrap();
            client.call::<u64>("getblockcount", json!([])).await
        };
        assert_eq!(call(target.clone()).await.unwrap(), 7);
        let error = call(url).await.unwrap_err().to_string();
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

    #[tokio::test]
    async fn an_oversized_answer_is_not_read_into_memory() {
        let body = r#"{"jsonrpc":"2.0","result":7,"error":null,"id":1}"#;
        let padding = " ".repeat(80 << 20);
        let (url, _) = serve(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{padding}{body}",
            padding.len() + body.len()
        ))
        .await;
        let client = RpcClient::new_with_auth(url, 10, None).unwrap();
        let error = client.call::<u64>("getblockcount", json!([])).await.unwrap_err();
        assert!(error.to_string().contains("too large"), "{error}");
    }
}
