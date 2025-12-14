//! Simulation integration for validator

use alloy_primitives::Address;
use anyhow::Result;
use simulator::{SimulationResult, SimulatorManager};
use std::sync::Arc;
use tracing::{info, warn};

/// Wrapper around simulator for validator usage
pub struct ValidatorSimulator {
    manager: Arc<SimulatorManager>,
    max_round_trip_loss_pct: f64,
}

impl ValidatorSimulator {
    pub fn new(manager: Arc<SimulatorManager>, max_round_trip_loss_pct: f64) -> Self {
        Self {
            manager,
            max_round_trip_loss_pct,
        }
    }

    /// Simulate buy/sell for a token and return whether it passes
    pub async fn validate_token(
        &self,
        token: Address,
        pair: Address,
    ) -> Result<ValidationDecision> {
        info!(token = ?token, "running simulation validation");

        let result = self
            .manager
            .simulate_buy_sell(token, pair)
            .await?;

        self.evaluate_result(token, result)
    }

    /// Evaluate simulation result and return decision
    fn evaluate_result(
        &self,
        token: Address,
        result: SimulationResult,
    ) -> Result<ValidationDecision> {
        // Check buy success
        if !result.buy_success {
            warn!(
                token = ?token,
                reason = ?result.failure_reason,
                "buy simulation failed"
            );
            return Ok(ValidationDecision::Reject {
                reason: result.failure_reason.unwrap_or_else(|| "Buy simulation failed".to_string()),
                buy_success: false,
                sell_success: false,
                transfer_success: false,
                tokens_received: result.tokens_received,
                round_trip_loss_pct: 100.0,
            });
        }

        // In validate_job or wherever you process simulation results
        if !result.transfer_success {
            // warn!(
            //     token = ?token,
            //     reason = ?result.failure_reason,
            //     "transfer simulation failed"
            // );
            return Ok(ValidationDecision::Reject {
                reason: result.failure_reason.unwrap_or_else(|| "Transfer simulation failed".to_string()),
                buy_success: false,
                sell_success: false,
                transfer_success: false,
                tokens_received: result.tokens_received,
                round_trip_loss_pct: 100.0,
            });
        }

        // Check if tokens were received (catches malicious transfers)
        if result.tokens_received.is_zero() {
            warn!(token = ?token, "buy succeeded but received zero tokens");
            return Ok(ValidationDecision::Reject {
                reason: "Received zero tokens (malicious contract)".to_string(),
                buy_success: true,
                sell_success: false,
                transfer_success: result.transfer_success,
                tokens_received: result.tokens_received,
                round_trip_loss_pct: 100.0,
            });
        }

        // Check sell success
        if !result.sell_success {
            warn!(
                token = ?token,
                reason = ?result.failure_reason,
                "sell simulation failed"
            );
            return Ok(ValidationDecision::Reject {
                reason: result.failure_reason.unwrap_or_else(|| "Sell simulation failed (honeypot)".to_string()),
                buy_success: true,
                sell_success: false,
                transfer_success: result.transfer_success,
                tokens_received: result.tokens_received,
                round_trip_loss_pct: 100.0,
            });
        }

        // Check round-trip loss
        if result.round_trip_loss_pct > self.max_round_trip_loss_pct {
            warn!(
                token = ?token,
                loss_pct = result.round_trip_loss_pct,
                max_allowed = self.max_round_trip_loss_pct,
                "round-trip loss too high"
            );
            return Ok(ValidationDecision::Reject {
                reason: format!(
                    "Round-trip loss too high: {:.2}% (max: {:.2}%)",
                    result.round_trip_loss_pct, self.max_round_trip_loss_pct
                ),
                buy_success: true,
                sell_success: true,
                transfer_success: result.transfer_success,
                tokens_received: result.tokens_received,
                round_trip_loss_pct: result.round_trip_loss_pct,
            });
        }

        // All hot passed
        info!(
            token = ?token,
            tokens_received = ?result.tokens_received,
            round_trip_loss_pct = result.round_trip_loss_pct,
            "simulation validation passed"
        );

        Ok(ValidationDecision::Accept {
            buy_success: true,
            sell_success: true,
            tokens_received: result.tokens_received,
            round_trip_loss_pct: result.round_trip_loss_pct,
        })
    }
}

/// Decision from simulation validation
#[derive(Debug, Clone)]
pub enum ValidationDecision {
    Accept {
        buy_success: bool,
        sell_success: bool,
        tokens_received: alloy_primitives::U256,
        round_trip_loss_pct: f64,
    },
    Reject {
        reason: String,
        buy_success: bool,
        sell_success: bool,
        transfer_success: bool,
        tokens_received: alloy_primitives::U256,
        round_trip_loss_pct: f64,
    },
}

impl ValidationDecision {
    pub fn is_accept(&self) -> bool {
        matches!(self, ValidationDecision::Accept { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            ValidationDecision::Reject { reason, .. } => Some(reason),
            _ => None,
        }
    }

    pub fn buy_success(&self) -> bool {
        match self {
            ValidationDecision::Accept { buy_success, .. } => *buy_success,
            ValidationDecision::Reject { buy_success, .. } => *buy_success,
        }
    }

    pub fn sell_success(&self) -> bool {
        match self {
            ValidationDecision::Accept { sell_success, .. } => *sell_success,
            ValidationDecision::Reject { sell_success, .. } => *sell_success,
        }
    }

    pub fn round_trip_loss_pct(&self) -> f64 {
        match self {
            ValidationDecision::Accept { round_trip_loss_pct, .. } => *round_trip_loss_pct,
            ValidationDecision::Reject { round_trip_loss_pct, .. } => *round_trip_loss_pct,
        }
    }

    pub fn tokens_received(&self) -> alloy_primitives::U256 {
        match self {
            ValidationDecision::Accept { tokens_received, .. } => *tokens_received,
            ValidationDecision::Reject { tokens_received, .. } => *tokens_received,
        }
    }
}