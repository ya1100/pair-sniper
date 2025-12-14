
use anyhow::{anyhow, Result};
use ethers::providers::{Http, Provider};
use std::sync::Arc;
use tracing::info;

use crate::hot::tier1_critical::run_tier1_checks;
use crate::hot::tier2_risk::run_tier2_checks;
use crate::hot::types::{Decision, EngineResult, OverallRiskLevel};
use crate::sim::ValidatorSimulator;
use sniper_config::AppCfg;
use storage_hot::ValidationJob;

/// New tiered validation function (fully independent)
pub async fn validate_job_v2(
    provider: Arc<Provider<Http>>,
    app: &AppCfg,
    job: &ValidationJob,
    simulator: Option<Arc<ValidatorSimulator>>,
) -> Result<EngineResult> {

    info!(token = ?job.token, pair = ?job.pair, "Starting Tier 1 validation");

    let simulator = simulator.ok_or_else(|| anyhow!("simulator required but not provided"))?;

    // ========== TIER 1: CRITICAL CHECKS ==========
    let tier1_result = run_tier1_checks(
        provider.clone(),
        app,
        job,
        simulator.clone(),
    ).await?;

    // If Tier 1 failed, reject immediately
    if !tier1_result.passed {
        let reason = tier1_result.rejection_reason.unwrap_or_else(|| "Tier 1 failed".to_string());

        info!(token = ?job.token, reason = %reason, "❌ Tier 1 REJECT");

        return Ok(EngineResult {
            decision: Decision::Reject { reason },
            total_score: 0,
            risk_level: OverallRiskLevel::High,
            risk_notes: tier1_result.deployer_holdings.notes.clone(),
            flags: vec!["tier1_failed".to_string()],
            liq_eth: None,
            liq_eth_usd: None,
            est_tax_pct: Some(tier1_result.simulation_decision.round_trip_loss_pct() as f32),
            price_impact_pct: Some(tier1_result.simulation_decision.round_trip_loss_pct() as f32),
        });
    }

    info!(token = ?job.token, "✅ Tier 1 PASSED");

    // ========== TIER 2: RISK ANALYSIS ==========
    info!(token = ?job.token, "Starting Tier 2 risk analysis");

    let tier2_result = run_tier2_checks(
        provider.clone(),
        app,
        job,
    ).await?;

    if !tier2_result.passed {
        let reason = tier2_result.rejection_reason.unwrap_or_else(|| "Tier 2 failed".to_string());

        info!(token = ?job.token, reason = %reason, "❌ Tier 2 REJECT");

        return Ok(EngineResult {
            decision: Decision::Reject { reason },
            total_score: tier2_result.risk_score,
            risk_level: OverallRiskLevel::Medium,
            risk_notes: tier2_result.lp_risk.notes.clone(),
            flags: tier2_result.flags,
            liq_eth: Some(tier2_result.lp_risk.reserve_weth_eth),
            liq_eth_usd: None,
            est_tax_pct: Some(tier1_result.simulation_decision.round_trip_loss_pct() as f32),
            price_impact_pct: Some(tier1_result.simulation_decision.round_trip_loss_pct() as f32),
        });
    }

    info!(token = ?job.token, score = tier2_result.risk_score, "✅ Tier 2 PASSED");

    // ========== SUCCESS ==========
    // Determine decision based on risk score
    let decision = if tier2_result.risk_score >= 80 {
        Decision::FullBuy
    } else {
        Decision::ProbeBuy
    };

    Ok(EngineResult {
        decision,
        total_score: tier2_result.risk_score,
        risk_level: if tier2_result.risk_score >= 80 {
            OverallRiskLevel::Low
        } else {
            OverallRiskLevel::Medium
        },
        risk_notes: tier2_result.lp_risk.notes.clone(),
        flags: tier2_result.flags,
        liq_eth: Some(tier2_result.lp_risk.reserve_weth_eth),
        liq_eth_usd: None,
        est_tax_pct: Some(tier1_result.simulation_decision.round_trip_loss_pct() as f32),
        price_impact_pct: Some(tier1_result.simulation_decision.round_trip_loss_pct() as f32),
    })
}