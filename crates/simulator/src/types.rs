//! Types for simulation results and configuration

use alloy_primitives::{U256};
use serde::{Deserialize, Serialize};
use std::string::String;  // NEW: Explicit import for Into<String>

/// Result of a buy/sell simulation round-trip
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulationResult {
    /// Whether the buy succeeded
    pub buy_success: bool,

    /// Whether the sell succeeded (if tested)
    pub sell_success: bool,

    pub transfer_success: bool,

    /// Amount of tokens received after buy (in wei)
    pub tokens_received: U256,

    /// Amount of ETH recovered after sell (in wei)
    pub eth_recovered: U256,

    /// Round-trip loss percentage (0-100)
    /// Example: Spent 0.01 ETH, got back 0.005 ETH = 50% loss
    pub round_trip_loss_pct: f64,

    /// Human-readable failure reason (if any)
    pub failure_reason: Option<String>,

    /// Block number the simulation was performed at
    pub simulated_at_block: Option<u64>,
}

impl SimulationResult {
    /// Create a result indicating buy failure
    pub fn buy_failed(reason: impl Into<String>) -> Self {
        Self {
            buy_success: false,
            sell_success: false,
            transfer_success: false,
            tokens_received: U256::ZERO,
            eth_recovered: U256::ZERO,
            round_trip_loss_pct: 100.0,
            failure_reason: Some(reason.into()),
            simulated_at_block: None,
        }
    }

    /// Create a result indicating sell failure (but buy succeeded)
    pub fn sell_failed(tokens_received: U256, reason: impl Into<String>) -> Self {
        Self {
            buy_success: true,
            sell_success: false,
            transfer_success: false,
            tokens_received,
            eth_recovered: U256::ZERO,
            round_trip_loss_pct: 100.0,
            failure_reason: Some(reason.into()),
            simulated_at_block: None,
        }
    }

    /// Create a successful result
    pub fn success(
        tokens_received: U256,
        eth_recovered: U256,
        round_trip_loss_pct: f64,
        block: Option<u64>,
    ) -> Self {
        Self {
            buy_success: true,
            sell_success: true,
            transfer_success: true,
            tokens_received,
            eth_recovered,
            round_trip_loss_pct,
            failure_reason: None,
            simulated_at_block: block,
        }
    }

    pub fn transfer_failed(reason: impl Into<String>) -> Self {
        Self {
            buy_success: true,
            sell_success: false,
            transfer_success: false,
            tokens_received: U256::ZERO,
            eth_recovered: U256::ZERO,
            round_trip_loss_pct: 100.0,
            failure_reason: Some(reason.into()),
            simulated_at_block: None,
        }
    }
}

/// Configuration for the simulator
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulatorConfig {
    /// Number of Anvil instances in the pool
    pub pool_size: usize,

    /// Base port for Anvil instances (e.g., 8555)
    /// Will use base_port, base_port+1, base_port+2, etc.
    pub base_port: u16,

    /// RPC endpoint to fork from (your local node)
    pub fork_url: String,

    /// Amount of ETH to use for test buy (in ETH, e.g., 0.01)
    pub test_buy_eth: f64,

    /// Maximum acceptable round-trip loss percentage
    pub max_round_trip_loss_pct: f64,

    /// Whether to simulate selling after buying
    pub simulate_sell: bool,

    /// Timeout for each simulation (milliseconds)
    pub timeout_ms: u64,

    /// Minimum tokens that must be received (wei)
    /// Used to catch zero-transfer attacks
    pub min_tokens_threshold: String,
}

impl Default for SimulatorConfig {
    fn default() -> Self {
        Self {
            pool_size: 1, // Start with 1, scale later
            base_port: 8555,
            fork_url: "http://localhost:8545".to_string(),
            test_buy_eth: 0.01,
            max_round_trip_loss_pct: 50.0,
            simulate_sell: true,
            timeout_ms: 1500,
            min_tokens_threshold: "1000".to_string(),
        }
    }
}

/// Internal state of a single Anvil instance
#[derive(Debug)]
pub(crate) struct AnvilInstance {
    /// Port this instance is listening on
    pub port: u16,

    /// RPC URL for this instance
    pub rpc_url: String,

    /// Current block number this instance is forked at
    pub current_block: u64,

    /// Process handle (None if not started)
    pub process_handle: Option<tokio::process::Child>,  // FIXED: Full path

    /// Whether this instance is currently in use
    pub in_use: bool,
}

impl AnvilInstance {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            rpc_url: format!("http://127.0.0.1:{}", port),
            current_block: 0,
            process_handle: None,
            in_use: false,
        }
    }
}

/// Error types for the simulator
#[derive(Debug, thiserror::Error)]
pub enum SimulatorError {
    #[error("Anvil process failed to start: {0}")]
    AnvilStartFailed(String),

    #[error("Anvil process not running")]
    AnvilNotRunning,

    #[error("All Anvil instances are busy")]
    NoAvailableInstance,

    #[error("Simulation timeout after {0}ms")]
    Timeout(u64),

    #[error("RPC error: {0}")]
    RpcError(String),

    #[error("Contract interaction failed: {0}")]
    ContractError(String),

    #[error("Invalid configuration: {0}")]
    ConfigError(String),
}