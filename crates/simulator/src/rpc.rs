//! Anvil-specific RPC methods for state manipulation

use crate::types::SimulatorError;
use anyhow::Result;
use serde_json::json;
use tracing::{debug, warn};

/// Client for Anvil RPC calls
pub struct AnvilRpcClient {
    rpc_url: String,
    http_client: reqwest::Client,
}

impl AnvilRpcClient {
    /// Create a new RPC client for an Anvil instance
    pub fn new(rpc_url: String) -> Self {
        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("Failed to build HTTP client");

        Self {
            rpc_url,
            http_client,
        }
    }

    /// Take a snapshot of current state
    /// Returns snapshot ID that can be used to revert later
    pub async fn take_snapshot(&self) -> Result<String, SimulatorError> {
        debug!(rpc_url = %self.rpc_url, "taking snapshot");

        let response = self
            .http_client
            .post(&self.rpc_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "evm_snapshot",
                "params": [],
                "id": 1
            }))
            .send()
            .await
            .map_err(|e| SimulatorError::RpcError(format!("snapshot request failed: {}", e)))?;

        if !response.status().is_success() {
            return Err(SimulatorError::RpcError(format!(
                "snapshot HTTP error: {}",
                response.status()
            )));
        }

        let body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| SimulatorError::RpcError(format!("snapshot response parse: {}", e)))?;

        // Extract result (should be hex string like "0x1")
        let snapshot_id = body
            .get("result")
            .and_then(|v| v.as_str())
            .ok_or_else(|| SimulatorError::RpcError("snapshot missing result".to_string()))?
            .to_string();

        debug!(snapshot_id = %snapshot_id, "snapshot taken");
        Ok(snapshot_id)
    }

    /// Revert to a previous snapshot
    pub async fn revert_snapshot(&self, snapshot_id: &str) -> Result<(), SimulatorError> {
        debug!(
            rpc_url = %self.rpc_url,
            snapshot_id = %snapshot_id,
            "reverting snapshot"
        );

        let response = self
            .http_client
            .post(&self.rpc_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "evm_revert",
                "params": [snapshot_id],
                "id": 1
            }))
            .send()
            .await
            .map_err(|e| SimulatorError::RpcError(format!("revert request failed: {}", e)))?;

        if !response.status().is_success() {
            return Err(SimulatorError::RpcError(format!(
                "revert HTTP error: {}",
                response.status()
            )));
        }

        let body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| SimulatorError::RpcError(format!("revert response parse: {}", e)))?;

        // Check if revert succeeded
        let success = body
            .get("result")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if !success {
            warn!(snapshot_id, "revert returned false");
            return Err(SimulatorError::RpcError(
                "revert failed (returned false)".to_string(),
            ));
        }

        debug!(snapshot_id, "snapshot reverted");
        Ok(())
    }

    /// Set balance for an address (useful for funding test wallets)
    pub async fn set_balance(
        &self,
        address: &str,
        balance_hex: &str,
    ) -> Result<(), SimulatorError> {
        debug!(
            rpc_url = %self.rpc_url,
            address,
            balance = balance_hex,
            "setting balance"
        );

        let response = self
            .http_client
            .post(&self.rpc_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "anvil_setBalance",
                "params": [address, balance_hex],
                "id": 1
            }))
            .send()
            .await
            .map_err(|e| SimulatorError::RpcError(format!("setBalance request: {}", e)))?;

        if !response.status().is_success() {
            return Err(SimulatorError::RpcError(format!(
                "setBalance HTTP error: {}",
                response.status()
            )));
        }

        debug!(address, "balance set");
        Ok(())
    }

    /// Impersonate an account (allows sending txs as that address)
    pub async fn impersonate_account(&self, address: &str) -> Result<(), SimulatorError> {
        debug!(rpc_url = %self.rpc_url, address, "impersonating account");

        let response = self
            .http_client
            .post(&self.rpc_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "anvil_impersonateAccount",
                "params": [address],
                "id": 1
            }))
            .send()
            .await
            .map_err(|e| SimulatorError::RpcError(format!("impersonate request: {}", e)))?;

        if !response.status().is_success() {
            return Err(SimulatorError::RpcError(format!(
                "impersonate HTTP error: {}",
                response.status()
            )));
        }

        debug!(address, "account impersonated");
        Ok(())
    }

    // Get current block number
    pub async fn get_block_number(&self) -> Result<u64, SimulatorError> {
        let response = self
            .http_client
            .post(&self.rpc_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "eth_blockNumber",
                "params": [],
                "id": 1
            }))
            .send()
            .await
            .map_err(|e| SimulatorError::RpcError(format!("blockNumber request: {}", e)))?;

        if !response.status().is_success() {
            return Err(SimulatorError::RpcError(format!(
                "blockNumber HTTP error: {}",
                response.status()
            )));
        }

        let body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| SimulatorError::RpcError(format!("blockNumber parse: {}", e)))?;

        let block_hex = body
            .get("result")
            .and_then(|v| v.as_str())
            .ok_or_else(|| SimulatorError::RpcError("blockNumber missing result".to_string()))?;

        // Parse hex to u64
        let block = u64::from_str_radix(block_hex.trim_start_matches("0x"), 16)
            .map_err(|e| SimulatorError::RpcError(format!("blockNumber parse hex: {}", e)))?;

        Ok(block)
    }

    /// Mine a specific number of blocks
    pub async fn mine_blocks(&self, num_blocks: u64) -> Result<(), SimulatorError> {
        debug!(rpc_url = %self.rpc_url, num_blocks, "mining blocks");

        let response = self
            .http_client
            .post(&self.rpc_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "anvil_mine",
                "params": [format!("0x{:x}", num_blocks)],
                "id": 1
            }))
            .send()
            .await
            .map_err(|e| SimulatorError::RpcError(format!("mine request: {}", e)))?;

        if !response.status().is_success() {
            return Err(SimulatorError::RpcError(format!(
                "mine HTTP error: {}",
                response.status()
            )));
        }

        debug!(num_blocks, "blocks mined");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore] // Requires running Anvil instance
    async fn test_snapshot_and_revert() {
        let client = AnvilRpcClient::new("http://127.0.0.1:8545".to_string());

        // Take snapshot
        let snapshot_id = client.take_snapshot().await.unwrap();
        assert!(!snapshot_id.is_empty());

        // Revert
        let result = client.revert_snapshot(&snapshot_id).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    #[ignore]
    async fn test_get_block_number() {
        let client = AnvilRpcClient::new("http://127.0.0.1:8545".to_string());
        let block = client.get_block_number().await.unwrap();
        assert!(block > 0);
    }
}