
//! Gas optimization and management for trader transactions
//!
//! This module handles dynamic gas pricing strategies to ensure fast inclusion
//! in blocks while avoiding overpayment.
//!
//! 1. **Future-proof** - add features like:
//     - Gas price oracles
//     - Historical gas analysis
//     - Dynamic strategy switching
//     - MEV protection
//     - Flashbots integration

use anyhow::{Context, Result};
use ethers::{
    prelude::*,
    types::U256,
    utils::parse_ether,
};
use ethers::types::transaction::eip2718::TypedTransaction;
// use ethers::types::transaction::eip2718::TypedTransaction;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

/// Gas configuration for trading operations
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GasCfg {
    /// Strategy: "aggressive" | "normal" | "fast" | "custom"
    pub strategy: String,

    /// Max base fee you're willing to pay (in gwei). Safety cap.
    pub max_base_fee_gwei: f64,

    /// Priority fee (tip to validators) in gwei
    pub priority_fee_gwei: f64,

    /// Multiplier for base fee from network (e.g., 1.2 = 20% above base)
    pub base_fee_multiplier: f64,

    /// Fixed gas limit for swaps (optional, uses estimation if 0)
    pub gas_limit: u64,

    /// Add this much to estimated gas limit as buffer (0.15 = 15%)
    pub gas_limit_buffer_pct: f64,
}

impl Default for GasCfg {
    fn default() -> Self {
        Self {
            strategy: "normal".to_string(),
            max_base_fee_gwei: 50.0,
            priority_fee_gwei: 1.0,
            base_fee_multiplier: 1.08,
            gas_limit: 0,
            gas_limit_buffer_pct: 0.10,
        }
    }
}

/// Gas parameters calculated for a transaction
#[derive(Debug, Clone)]
pub struct GasParams {
    pub max_fee_per_gas: U256,
    pub max_priority_fee_per_gas: U256,
    pub gas_limit: Option<U256>,
    pub current_base_fee: U256,
}

/// Gas optimizer - calculates optimal gas parameters
pub struct GasOptimizer {
    config: GasCfg,
}

impl GasOptimizer {
    /// Create a new gas optimizer with the given configuration
    pub fn new(config: GasCfg) -> Self {
        Self { config }
    }

    /// Calculate optimal gas parameters based on current network conditions
    pub async fn calculate_params<M>(&self, client: &M) -> Result<GasParams>
    where
        M: Middleware,
        M::Error: 'static,
    {
        // Get latest block to read base fee
        let block = client
            .get_block(BlockNumber::Latest)
            .await
            .map_err(|e| anyhow::anyhow!("failed to get latest block: {}", e))?
            .ok_or_else(|| anyhow::anyhow!("no latest block"))?;

        // Get current base fee per gas (EIP-1559)
        let current_base_fee = block
            .base_fee_per_gas
            .unwrap_or_else(|| U256::from(30_000_000_000u64)); // 30 gwei fallback

        // Calculate multiplier and priority fee based on strategy
        let (base_fee_multiplier, priority_fee_gwei) = self.get_strategy_params();

        // Convert priority fee to wei
        let priority_fee = gwei_to_wei(priority_fee_gwei)?;

        // Calculate max_fee = (base_fee * multiplier) + priority_fee
        let base_fee_scaled = current_base_fee
            .checked_mul(U256::from((base_fee_multiplier * 1000.0) as u64))
            .unwrap_or(current_base_fee)
            .checked_div(U256::from(1000u64))
            .unwrap_or(current_base_fee);

        let max_fee_per_gas = base_fee_scaled.saturating_add(priority_fee);

        // Apply safety cap
        let max_cap = gwei_to_wei(self.config.max_base_fee_gwei)?;
        let max_fee_per_gas = max_fee_per_gas.min(max_cap);

        // Log for monitoring
        info!(
            strategy = %self.config.strategy,
            current_base_fee_gwei = wei_to_gwei(current_base_fee),
            priority_fee_gwei,
            max_fee_gwei = wei_to_gwei(max_fee_per_gas),
            "calculated gas params"
        );

        Ok(GasParams {
            max_fee_per_gas,
            max_priority_fee_per_gas: priority_fee,
            gas_limit: None,
            current_base_fee,
        })
    }

    /// Estimate gas limit with safety buffer
    pub async fn estimate_gas_limit<M>(
        &self,
        tx: &TypedTransaction,
        client: &M,
    ) -> Result<U256>
    where
        M: Middleware,
        M::Error: 'static,
    {
        // If fixed gas limit is configured, use it
        if self.config.gas_limit > 0 {
            info!(gas_limit = self.config.gas_limit, "using fixed gas limit");
            return Ok(U256::from(self.config.gas_limit));
        }

        // Otherwise, estimate with buffer
        let estimated = client
            .estimate_gas(tx, None)
            .await
            .map_err(|e| anyhow::anyhow!("gas estimation failed: {}", e))?;

        // Add buffer to prevent out-of-gas
        let buffer_multiplier = 1.0 + self.config.gas_limit_buffer_pct;
        let buffer = estimated
            .saturating_mul(U256::from((buffer_multiplier * 100.0) as u64))
            .checked_div(U256::from(100u64))
            .unwrap_or(estimated);

        info!(
            estimated = estimated.as_u64(),
            with_buffer = buffer.as_u64(),
            buffer_pct = self.config.gas_limit_buffer_pct,
            "gas limit calculated"
        );

        Ok(buffer)
    }


    /// Apply gas parameters to a transaction
    pub fn apply_to_transaction(&self, tx: TypedTransaction, params: &GasParams) -> TypedTransaction {
        use ethers::types::transaction::eip2718::TypedTransaction;

        match tx {
            TypedTransaction::Eip1559(mut eip1559_tx) => {
                // EIP-1559 transactions support max_fee and priority_fee
                eip1559_tx.max_fee_per_gas = Some(params.max_fee_per_gas);
                eip1559_tx.max_priority_fee_per_gas = Some(params.max_priority_fee_per_gas);
                if let Some(limit) = params.gas_limit {
                    eip1559_tx.gas = Some(limit);
                }
                TypedTransaction::Eip1559(eip1559_tx)
            }
            TypedTransaction::Legacy(mut legacy_tx) => {
                // Legacy transactions only have gas_price
                legacy_tx.gas_price = Some(params.max_fee_per_gas);
                if let Some(limit) = params.gas_limit {
                    legacy_tx.gas = Some(limit);
                }
                TypedTransaction::Legacy(legacy_tx)
            }
            TypedTransaction::Eip2930(mut eip2930_tx) => {
                // EIP-2930 also uses gas_price (not max_fee)
                eip2930_tx.tx.gas_price = Some(params.max_fee_per_gas);
                if let Some(limit) = params.gas_limit {
                    eip2930_tx.tx.gas = Some(limit);
                }
                TypedTransaction::Eip2930(eip2930_tx)
            }
        }
    }

    /// Get strategy-specific parameters
    fn get_strategy_params(&self) -> (f64, f64) {
        match self.config.strategy.as_str() {
            "aggressive" => (1.3, 2.5),   // 1.3x base fee, 2.5 gwei tip
            "fast" => (1.15, 1.5),        // 1.15x base fee, 1.5 gwei tip
            "normal" => (1.08, 1.0),      // 1.08x base fee, 1 gwei tip (OPTIMIZED)
            "slow" => (1.05, 0.5),        // 1.05x base fee, 0.5 gwei tip
            "custom" => (
                self.config.base_fee_multiplier,
                self.config.priority_fee_gwei
            ),

            _ => {
                warn!(
                    strategy = %self.config.strategy,
                    "unknown strategy, using 'normal'"
                );
                (1.08, 1.0)
            }
        }
    }

    /// Get the configuration
    pub fn config(&self) -> &GasCfg {
        &self.config
    }
}

// Helper functions

/// Convert gwei to wei
fn gwei_to_wei(gwei: f64) -> Result<U256> {
    parse_ether(gwei / 1_000_000_000.0).context("failed to convert gwei to wei")
}

/// Convert wei to gwei for logging
pub fn wei_to_gwei(wei: U256) -> f64 {
    let gwei = wei.checked_div(U256::from(1_000_000_000u64)).unwrap_or(U256::zero());
    gwei.as_u128() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = GasCfg::default();
        assert_eq!(config.strategy, "normal");
        assert_eq!(config.max_base_fee_gwei, 100.0);
    }

    #[test]
    fn test_strategy_params() {
        let config = GasCfg {
            strategy: "aggressive".to_string(),
            ..Default::default()
        };
        let optimizer = GasOptimizer::new(config);
        let (multiplier, tip) = optimizer.get_strategy_params();
        assert_eq!(multiplier, 2.0);
        assert_eq!(tip, 5.0);
    }

    #[test]
    fn test_gwei_conversion() {
        let result = gwei_to_wei(50.0).unwrap();
        assert_eq!(result, U256::from(50_000_000_000u64));

        let back = wei_to_gwei(result);
        assert_eq!(back, 50.0);
    }
}