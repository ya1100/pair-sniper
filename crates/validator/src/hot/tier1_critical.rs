//! Tier 1: Critical Pre-Flight Checks
//!
//! Fast-fail checks (<2 seconds) that catch obvious honeypots/rugs.
//! If any check fails here, we reject immediately without running Tier 2/3.
//!
//! Checks:
//! 1. Simulation (buy + sell + transfer)
//! 2. Deployer token holdings
//! 3. Critical bytecode patterns (pause, setBalance)

use anyhow::{Context, Result};
use ethers::providers::{Http, Provider, Middleware};
use ethers::types::{Address as H160, U256};
use ethers::contract::abigen;
use std::sync::Arc;
use tracing::{info, warn};

use crate::sim::{ValidatorSimulator, ValidationDecision};
use crate::hot::types::{DeployerHoldingsReport, CriticalBytecodeReport, AgeReport, AgeTier};
use crate::hot::helpers::{selector_from_sig, u256_to_f64};
use sniper_config::AppCfg;
use storage_hot::ValidationJob;

use super::helpers::*;



// ============================================================================
// ABIGEN FOR ERC20
// ============================================================================

abigen!(
    IERC20Metadata,
    r#"[
        function totalSupply() external view returns (uint256)
        function decimals() external view returns (uint8)
        function balanceOf(address account) external view returns (uint256)
    ]"#
);

// ============================================================================
// TIER 1 RESULT
// ============================================================================

#[derive(Clone, Debug)]
pub struct Tier1Result {
    pub passed: bool,
    pub rejection_reason: Option<String>,
    pub simulation_decision: ValidationDecision,
    pub deployer_holdings: DeployerHoldingsReport,
    pub critical_bytecode: CriticalBytecodeReport,
    pub age: AgeReport,
}

// ============================================================================
// TIER 1 EXECUTION
// ============================================================================

/// Run all Tier 1 checks in parallel
pub async fn run_tier1_checks(
    provider: Arc<Provider<Http>>,
    app: &AppCfg,
    job: &ValidationJob,
    simulator: Arc<ValidatorSimulator>,
) -> Result<Tier1Result> {
    let token = to_h160(job.token.context("missing token")?);
    let pair = to_h160(job.pair);
    let deployer_opt: Option<H160> = job
        .token_deployer
        .map(|addr| to_h160(addr));

    info!(token = ?token, "Running Tier 1 critical checks");

    // Run checks in parallel
    let (sim_decision, deployer, bytecode, age) = tokio::try_join!(
        run_simulation_check(&simulator, job.token.unwrap(), job.pair),
        check_deployer_holdings(provider.clone(), token, deployer_opt, app),
        scan_critical_bytecode(provider.clone(), token),
        check_age(provider.clone(), job, app),
    )?;

    // Evaluate
    let (passed, rejection_reason) = evaluate_tier1(&sim_decision, &deployer, &bytecode, &age, app);

    Ok(Tier1Result {
        passed,
        rejection_reason,
        simulation_decision: sim_decision,
        deployer_holdings: deployer,
        critical_bytecode: bytecode,
        age,
    })
}


// ============================================================================
// CHECK 1: SIMULATION (buy + sell + transfer)
// ============================================================================

async fn run_simulation_check(
    simulator: &Arc<ValidatorSimulator>,
    token: alloy_primitives::Address,
    pair: alloy_primitives::Address,
) -> Result<ValidationDecision> {
    info!(token = ?token, "Tier1: running simulation");

    let decision = simulator.validate_token(token, pair).await?;

    if !decision.is_accept() {
        warn!(
            token = ?token,
            reason = ?decision.reason(),
            "Tier1: simulation FAILED"
        );
    } else {
        info!(
            token = ?token,
            loss_pct = decision.round_trip_loss_pct(),
            "Tier1: simulation PASSED"
        );
    }

    Ok(decision)
}

// ============================================================================
// CHECK 2: DEPLOYER TOKEN HOLDINGS (SELF-CONTAINED)
// ============================================================================

async fn check_deployer_holdings(
    provider: Arc<Provider<Http>>,
    token: H160,
    deployer_opt: Option<H160>,
    app: &AppCfg,
) -> Result<DeployerHoldingsReport> {
    info!(token = ?token, deployer = ?deployer_opt, "Tier1: checking deployer holdings");

    if deployer_opt.is_none() {
        return Ok(DeployerHoldingsReport {
            deployer_holds_tokens: false,
            deployer_token_pct: 0.0,
            deployer_balance: U256::zero(),
            total_supply: U256::zero(),
            notes: vec!["No deployer address provided".to_string()],
        });
    }

    let deployer = deployer_opt.unwrap();
    let token_contract = IERC20Metadata::new(token, provider.clone());

    // Get deployer's token balance
    let deployer_balance = token_contract
        .balance_of(deployer)
        .call()
        .await?;

    let total_supply = token_contract
        .total_supply()
        .call()
        .await?;

    if total_supply.is_zero() {
        return Ok(DeployerHoldingsReport {
            deployer_holds_tokens: false,
            deployer_token_pct: 0.0,
            deployer_balance: U256::zero(),
            total_supply,
            notes: vec!["Total supply is zero".to_string()],
        });
    }

    // Calculate percentage
    let deployer_balance_f = u256_to_f64(deployer_balance);
    let total_supply_f = u256_to_f64(total_supply);
    let deployer_token_pct = (deployer_balance_f / total_supply_f) * 100.0;

    let mut notes = Vec::new();
    let deployer_holds_tokens = deployer_token_pct > 1.0;

    if deployer_token_pct > 50.0 {
        notes.push(format!(
            "CRITICAL: Deployer holds {:.1}% of token supply (extreme dump risk)",
            deployer_token_pct
        ));
    } else if deployer_token_pct > 20.0 {
        notes.push(format!(
            "HIGH RISK: Deployer holds {:.1}% of token supply (high dump risk)",
            deployer_token_pct
        ));
    } else if deployer_token_pct > 10.0 {
        notes.push(format!(
            "MEDIUM RISK: Deployer holds {:.1}% of token supply (moderate dump risk)",
            deployer_token_pct
        ));
    } else if deployer_token_pct > 5.0 {
        notes.push(format!(
            "LOW RISK: Deployer holds {:.1}% of token supply (acceptable for team/marketing)",
            deployer_token_pct
        ));
    } else {
        notes.push(format!(
            "Deployer holds minimal tokens ({:.1}%)",
            deployer_token_pct
        ));
    }

    if deployer_token_pct > 30.0 {
        warn!(
            token = ?token,
            deployer_pct = deployer_token_pct,
            "Tier1: deployer holds DANGEROUS amount of tokens"
        );
    } else if deployer_token_pct > 0.0 {
        info!(
            token = ?token,
            deployer_pct = deployer_token_pct,
            "Tier1: deployer holdings acceptable"
        );
    }

    Ok(DeployerHoldingsReport {
        deployer_holds_tokens,
        deployer_token_pct,
        deployer_balance,
        total_supply,
        notes,
    })
}

// ============================================================================
// CHECK 3: CRITICAL BYTECODE PATTERNS
// ============================================================================

/// Patterns that indicate immediate rug risk
const CRITICAL_PATTERNS: &[&str] = &[
    "pause()",                      // Can freeze trading
    "setBalance(address,uint256)",  // God mode
    "setBalances(address[],uint256[])", // God mode (batch)
];

async fn scan_critical_bytecode(
    provider: Arc<Provider<Http>>,
    token: H160,
) -> Result<CriticalBytecodeReport> {
    info!(token = ?token, "Tier1: scanning for critical bytecode patterns");

    let code = provider.get_code(token, None).await?;
    let code_bytes = code.0;

    if code_bytes.is_empty() {
        return Ok(CriticalBytecodeReport {
            has_pause: false,
            has_set_balance: false,
            found_patterns: vec![],
        });
    }

    let mut has_pause = false;
    let mut has_set_balance = false;
    let mut found_patterns: Vec<String> = Vec::new();

    for pattern in CRITICAL_PATTERNS {
        let selector = selector_from_sig(pattern);

        let found = code_bytes
            .windows(4)
            .any(|window| window == selector);

        if found {
            found_patterns.push(pattern.to_string());

            if pattern.contains("pause") {
                has_pause = true;
                warn!(token = ?token, "Tier1: CRITICAL - pause() detected");
            }

            if pattern.contains("setBalance") {
                has_set_balance = true;
                warn!(token = ?token, "Tier1: CRITICAL - setBalance() detected (god mode)");
            }
        }
    }

    if !found_patterns.is_empty() {
        warn!(
            token = ?token,
            patterns = ?found_patterns,
            "Tier1: critical patterns found"
        );
    } else {
        info!(token = ?token, "Tier1: no critical patterns found");
    }

    Ok(CriticalBytecodeReport {
        has_pause,
        has_set_balance,
        found_patterns,
    })
}

// ============================================================================
// CHECK 3: TOKEN AGE
// ============================================================================
async fn check_age(
    provider: Arc<Provider<Http>>,
    job: &ValidationJob,
    app: &AppCfg,
) -> Result<AgeReport> {
    let latest_block = provider
        .get_block_number()
        .await
        .context("get latest block")?
        .as_u64();

    // Use block_number from ValidationJob (when LP was created)
    let lp_block = job.block_number.unwrap_or(latest_block);
    let age_blocks = latest_block.saturating_sub(lp_block);
    let age_seconds_est = age_blocks as f64 * 12.0;

    // Get configurable max age from config
    let max_age_blocks = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.thresholds.as_ref())
        .and_then(|t| t.max_age_blocks)
        .unwrap_or(25);

    let tier = if age_blocks <= max_age_blocks {
        AgeTier::Fresh
    } else {
        AgeTier::TooOld
    };

    let mut notes = Vec::new();
    match tier {
        AgeTier::Fresh => notes.push(format!("Fresh pool ({} blocks old)", age_blocks)),
        AgeTier::TooOld => notes.push(format!("Pool too old ({} blocks, max: {})", age_blocks, max_age_blocks)),
    }

    info!(
        age_blocks,
        max_age_blocks,
        tier = ?tier,
        "Age check complete"
    );

    Ok(AgeReport {
        lp_block,
        latest_block,
        age_blocks,
        age_seconds_est,
        tier,
        notes,
    })
}


// ============================================================================
// TIER 1 EVALUATION
// ============================================================================

/// Evaluate Tier 1 results and determine if we should reject
fn evaluate_tier1(
    sim_decision: &ValidationDecision,
    deployer: &DeployerHoldingsReport,
    bytecode: &CriticalBytecodeReport,
    age: &AgeReport,
    app: &AppCfg,
) -> (bool, Option<String>) {

    // CHECK 1: Simulation must pass
    if !sim_decision.is_accept() {
        let reason = sim_decision
            .reason()
            .unwrap_or("Simulation failed")
            .to_string();

        return (false, Some(format!("Tier1 REJECT: {}", reason)));
    }

    // CHECK 2: Age check (HARD FAIL)
    if age.tier == AgeTier::TooOld {
        let reason = format!(
            "Token too old: {} blocks (max: {})",
            age.age_blocks,
            app.validator
                .hot
                .as_ref()
                .and_then(|h| h.thresholds.as_ref())
                .and_then(|t| t.max_age_blocks)
                .unwrap_or(25)
        );
        return (false, Some(format!("Tier1 REJECT: {}", reason)));
    }

    // CHECK 3: Deployer holdings (configurable threshold)
    let max_deployer_pct = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.thresholds.as_ref())
        .and_then(|t| t.max_deployer_token_pct)
        .unwrap_or(30.0);

    if deployer.deployer_token_pct > max_deployer_pct {
        let reason = format!(
            "Deployer holds {:.1}% of supply (max allowed: {:.1}%)",
            deployer.deployer_token_pct,
            max_deployer_pct
        );
        return (false, Some(format!("Tier1 REJECT: {}", reason)));
    }

    // CHECK 4: Critical bytecode patterns
    if bytecode.has_set_balance {
        return (
            false,
            Some("Tier1 REJECT: setBalance() detected (god mode)".to_string()),
        );
    }

    if bytecode.has_pause {
        info!("Tier1: pause() detected but allowing Tier 2 to evaluate");
    }

    info!("Tier1: ✅ ALL CHECKS PASSED - proceeding to Tier 2");
    (true, None)
}
