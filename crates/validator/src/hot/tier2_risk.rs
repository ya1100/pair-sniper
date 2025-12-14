
//! Tier 2: Risk Scoring & Analysis
//!
//! Component-based risk analysis that scores tokens across multiple dimensions.
//! Unlike Tier 1 (which hard-fails), Tier 2 uses weighted scoring to determine
//! overall risk level and decide between ProbeBuy vs FullBuy.
//!
//! Checks:
//! 1. LP Safety (liquidity depth, lock status, holder concentration)
//! 2. Trading Restrictions (blacklist, trading gates, max tx/wallet)
//! 3. Tax Controls (owner's ability to change fees)
//! 4. Supply Powers (mint, burn, rebase capabilities)
//!
//! Scoring Model:
//! - Each check produces a RiskComponent with score (0-100) and weight
//! - Components are aggregated using weighted average
//! - Final score determines pass/fail and buy decision type
//! - Hard-fail conditions (e.g., critical LP risk) bypass scoring

use anyhow::{Context, Result};
use ethers::prelude::*;
use std::sync::Arc;
use tracing::{debug, info, warn};

use sniper_config::AppCfg;
use storage_hot::ValidationJob;

use super::types::*;
use super::helpers::*;

// ============================================================================
// ABIGEN FOR UNISWAP V2 PAIR & ERC20
// ============================================================================

abigen!(
    IUniswapV2Pair,
    r#"[
        function getReserves() external view returns (uint112 reserve0, uint112 reserve1, uint32 blockTimestampLast)
        function token0() external view returns (address)
        function token1() external view returns (address)
        function totalSupply() external view returns (uint256)
        function balanceOf(address owner) external view returns (uint256)
    ]"#
);

abigen!(
    IERC20,
    r#"[
        function balanceOf(address account) external view returns (uint256)
        function decimals() external view returns (uint8)
        function totalSupply() external view returns (uint256)
    ]"#
);


// ============================================================================
// TIER 2 EXECUTION
// ============================================================================

/// Run all Tier 2 risk checks in parallel
///
/// Returns a scored result with pass/fail determination based on:
/// - Hard-fail conditions (e.g., tiny liquidity)
/// - Aggregate risk score threshold (configurable, default 40)
pub async fn run_tier2_checks(
    provider: Arc<Provider<Http>>,
    app: &AppCfg,
    job: &ValidationJob,
) -> Result<Tier2Result> {
    let token = to_h160(job.token.context("missing token")?);
    let pair = to_h160(job.pair);

    info!(token = ?token, "Starting Tier 2 risk analysis");

    // Parse WETH address from router config
    let routers_cfg = sniper_config::load_routers_cfg("configs/eth/routers.mainnet.yaml")
        .context("failed to load routers config")?;
    let weth: H160 = routers_cfg.weth.parse().context("parse weth")?;

    // Run all checks in parallel for speed
    let (lp_risk, trading_restrictions, tax_controls, supply_powers) = tokio::try_join!(
        analyze_lp_safety(provider.clone(), pair, token, weth, app, job),
        analyze_trading_restrictions(provider.clone(), token),
        analyze_tax_controls(provider.clone(), token),
        analyze_supply_powers(provider.clone(), token),
    )?;

    // Build risk components (matches checks.rs pattern)
    // Each component has: score (0-100), weight, hard_fail flag, notes
    let components = vec![
        build_lp_component(&lp_risk, app),
        build_trading_restrictions_component(&trading_restrictions, app),
        build_tax_component(&tax_controls, app),
        build_supply_component(&supply_powers, app),
    ];

    // Aggregate risk using weighted scoring
    let (total_score, risk_level, flags, all_notes) = aggregate_risk_components(&components);

    // Check for hard failures (bypass scoring)
    let hard_fail = components.iter().any(|c| c.hard_fail);

    let (passed, rejection_reason) = if hard_fail {
        let reason = components
            .iter()
            .find(|c| c.hard_fail)
            .map(|c| c.notes.join(", "))
            .unwrap_or_else(|| "Critical risk detected".to_string());
        (false, Some(format!("Tier2 REJECT: {}", reason)))
    } else {
        // Check minimum score threshold (configurable)
        let min_score = app.validator.hot.as_ref()
            .and_then(|h| h.tier2.as_ref())
            .and_then(|t2| t2.min_risk_score)
            .unwrap_or(40);

        if total_score < min_score {
            (false, Some(format!("Risk score too low: {} (min: {})", total_score, min_score)))
        } else {
            (true, None)
        }
    };

    info!(
        token = ?token,
        total_score,
        risk_level = ?risk_level,
        passed,
        "Tier 2 analysis complete"
    );

    Ok(Tier2Result {
        passed,
        rejection_reason,
        lp_risk,
        trading_restrictions,
        tax_controls,
        supply_powers,
        risk_score: total_score,
        flags,
    })
}

// ============================================================================
// CHECK 1: LP SAFETY (liquidity depth, lock status, holder concentration)
// ============================================================================

/// Analyze liquidity pool safety
///
/// Checks:
/// - Reserve depth (WETH amount) vs minimum threshold
/// - LP token holder distribution (TODO: requires holder scanning)
/// - Lock status (TODO: check known lockers like Unicrypt, Team Finance)
///
/// Risk Levels:
/// - Critical: Liquidity below minimum threshold (hard-fail)
/// - High: Unlocked + >80% owned by owner/deployer family
/// - Medium: Unlocked + >50% owned by owner/deployer family
/// - Low: All other cases
async fn analyze_lp_safety(
    provider: Arc<Provider<Http>>,
    pair: H160,
    token: H160,
    weth: H160,
    app: &AppCfg,
    _job: &ValidationJob,
) -> Result<LpRiskReport> {
    debug!(pair = ?pair, "Tier2: analyzing LP safety");

    let pair_contract = IUniswapV2Pair::new(pair, provider.clone());

    // Get reserves from pair (returns u112, u112, u32)
    let (reserve0, reserve1, _timestamp) = pair_contract
        .get_reserves()
        .call()
        .await
        .context("get reserves")?;

    // Determine which reserve is WETH vs token
    let token0 = pair_contract.token_0().call().await.context("get token0")?;
    let _token1 = pair_contract.token_1().call().await.context("get token1")?;

    // Convert u112 to U256 for easier math
    let reserve0_u256 = U256::from(reserve0);
    let reserve1_u256 = U256::from(reserve1);

    let (reserve_token, reserve_weth) = if token0 == token {
        (reserve0_u256, reserve1_u256)
    } else {
        (reserve1_u256, reserve0_u256)
    };

    // Convert WETH reserve to ETH (human-readable)
    let reserve_weth_eth = u256_to_f64(reserve_weth) / 1e18_f64;

    // Get LP token total supply
    let total_lp_supply = pair_contract
        .total_supply()
        .call()
        .await
        .context("get total LP supply")?;

    // Check if liquidity meets minimum threshold (configurable)
    let min_liq = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.thresholds.as_ref())
        .and_then(|t| t.min_liquidity_eth)
        .unwrap_or(5.0);

    let is_liquidity_tiny = reserve_weth_eth < min_liq;

    // TODO: Check LP holder distribution
    // Would require:
    // 1. Scan Transfer events on LP token to find holders
    // 2. Check balances of top holders
    // 3. Identify if holders are: lockers, owner/deployer, random addresses
    // For now, use placeholder values
    let lp_locked_pct = 0.0;
    let lp_owner_family_pct = 0.0;
    let is_lp_locked = false;
    let is_lp_mostly_owned_by_owner_family = false;
    let main_lp_holder = None;
    let main_lp_holder_is_locker = false;

    // Determine overall LP risk level
    let lp_risk_level = if is_liquidity_tiny {
        LpRiskLevel::Critical  // Hard-fail: too small to trade safely
    } else if !is_lp_locked && lp_owner_family_pct > 0.8 {
        LpRiskLevel::High  // Owner can rug >80% of LP
    } else if !is_lp_locked && lp_owner_family_pct > 0.5 {
        LpRiskLevel::Medium  // Owner can rug >50% of LP
    } else {
        LpRiskLevel::Low  // Likely safe
    };

    let mut notes = Vec::new();
    if is_liquidity_tiny {
        notes.push(format!(
            "CRITICAL: Liquidity too small: {:.4} ETH (min: {:.4})",
            reserve_weth_eth, min_liq
        ));
    } else {
        notes.push(format!("Liquidity: {:.4} ETH", reserve_weth_eth));
    }

    info!(
        pair = ?pair,
        reserve_weth_eth = reserve_weth_eth,
        lp_risk_level = ?lp_risk_level,
        "Tier2: LP safety analysis complete"
    );

    Ok(LpRiskReport {
        pair_address: pair,
        lp_token_address: pair, // LP token IS the pair contract in Uniswap V2
        reserve_token,
        reserve_weth,
        total_lp_supply,
        reserve_weth_eth,
        lp_locked_pct,
        lp_owner_family_pct,
        is_lp_locked,
        is_liquidity_tiny,
        is_lp_mostly_owned_by_owner_family,
        main_lp_holder,
        main_lp_holder_is_locker,
        lp_risk_level,
        notes,
    })
}


// ============================================================================
// CHECK 2: TRADING RESTRICTIONS (blacklist, gates, limits)
// ============================================================================

/// Analyze trading restriction functions in bytecode
///
/// Detects function selectors for:
/// - Blacklist functions (setBlacklist, setIsBot, etc.)
/// - Trading gates (pause, enableTrading, etc.)
/// - Max transaction/wallet limits
///
/// Risk Levels:
/// - High: Has blacklist AND trading gate (owner can block sells)
/// - Medium: Has blacklist OR trading gate
/// - Low: Only has max tx/wallet limits
/// - None: No restrictions detected
async fn analyze_trading_restrictions(
    provider: Arc<Provider<Http>>,
    token: H160,
) -> Result<TradingRestrictionsReport> {
    debug!(token = ?token, "Tier2: analyzing trading restrictions");

    let bytecode = provider
        .get_code(token, None)
        .await
        .context("get bytecode")?;

    // Function signatures to detect (sig => category)
    let patterns = [
        ("setBlacklist(address,bool)", "blacklist"),
        ("setIsBot(address,bool)", "blacklist"),
        ("setBots(address[],bool)", "blacklist"),
        ("setTradingEnabled(bool)", "trading_gate"),
        ("enableTrading()", "trading_gate"),
        ("openTrading()", "trading_gate"),
        ("pause()", "trading_gate"),
        ("unpause()", "trading_gate"),
        ("setMaxTxAmount(uint256)", "max_tx_wallet"),
        ("setMaxWalletAmount(uint256)", "max_tx_wallet"),
    ];

    let mut has_blacklist = false;
    let mut has_whitelist = false;
    let mut has_trading_gate = false;
    let mut has_max_tx_wallet = false;
    let mut detected_functions = Vec::new();

    // Scan bytecode for each pattern
    for (sig, category) in &patterns {
        if bytecode_contains_selector(&bytecode, sig) {
            detected_functions.push(sig.to_string());
            match *category {
                "blacklist" => has_blacklist = true,
                "whitelist" => has_whitelist = true,
                "trading_gate" => has_trading_gate = true,
                "max_tx_wallet" => has_max_tx_wallet = true,
                _ => {}
            }
        }
    }

    // Determine risk level based on detected functions
    let risk_level = if has_blacklist && has_trading_gate {
        RestrictionRiskLevel::High  // Can block AND disable trading
    } else if has_blacklist || has_trading_gate {
        RestrictionRiskLevel::Medium  // Can block OR disable
    } else if has_max_tx_wallet {
        RestrictionRiskLevel::Low  // Only has limits (less dangerous)
    } else {
        RestrictionRiskLevel::None  // No restrictions
    };

    let mut notes = Vec::new();
    if has_blacklist {
        notes.push("Has blacklist functions (can block addresses)".to_string());
    }
    if has_trading_gate {
        notes.push("Has trading gate controls (can pause trading)".to_string());
    }
    if has_max_tx_wallet {
        notes.push("Has max tx/wallet limits (can restrict size)".to_string());
    }

    if risk_level == RestrictionRiskLevel::High {
        warn!(
            token = ?token,
            detected = ?detected_functions,
            "Tier2: HIGH RISK - multiple trading restrictions detected"
        );
    } else {
        info!(
            token = ?token,
            risk_level = ?risk_level,
            detected = detected_functions.len(),
            "Tier2: trading restrictions analysis complete"
        );
    }

    Ok(TradingRestrictionsReport {
        has_blacklist,
        has_whitelist,
        has_trading_gate,
        has_max_tx_wallet,
        detected_functions,
        risk_level,
        notes,
    })
}

// ============================================================================
// CHECK 3: TAX CONTROLS (owner's ability to change fees)
// ============================================================================

/// Analyze owner's ability to change buy/sell fees
///
/// Detects function selectors for:
/// - setBuyFee, setSellFee
/// - setFees, updateFees
/// - setTax, setTaxes
///
/// Risk Levels:
/// - High: Can change BOTH buy AND sell fees
/// - Medium: Can change fees (but not both separately)
/// - None: No fee control functions detected
///
/// Note: This doesn't check for fee caps. Owner might be able to set 99% fees.
async fn analyze_tax_controls(
    provider: Arc<Provider<Http>>,
    token: H160,
) -> Result<TaxControlReport> {
    debug!(token = ?token, "Tier2: analyzing tax controls");

    let bytecode = provider
        .get_code(token, None)
        .await
        .context("get bytecode")?;

    // Function signatures for fee control
    let patterns = [
        "setBuyFee(uint256)",
        "setSellFee(uint256)",
        "setFees(uint256,uint256)",
        "updateFees(uint256,uint256)",
        "setTax(uint256)",
        "setTaxes(uint256,uint256)",
    ];

    let mut has_fee_controls = false;
    let mut has_buy_fee_control = false;
    let mut has_sell_fee_control = false;
    let mut detected_functions = Vec::new();

    // Scan for each pattern
    for sig in &patterns {
        if bytecode_contains_selector(&bytecode, sig) {
            detected_functions.push(sig.to_string());
            has_fee_controls = true;

            // Check if it's specifically buy or sell fee
            if sig.contains("Buy") || sig.contains("buy") {
                has_buy_fee_control = true;
            }
            if sig.contains("Sell") || sig.contains("sell") {
                has_sell_fee_control = true;
            }
        }
    }

    // Determine risk level
    let risk_level = if has_buy_fee_control && has_sell_fee_control {
        TaxRiskLevel::High  // Full control over both sides
    } else if has_fee_controls {
        TaxRiskLevel::Medium  // Some fee control
    } else {
        TaxRiskLevel::None  // No fee control
    };

    let mut notes = Vec::new();
    if has_fee_controls {
        notes.push("Owner can change fees (potential for 99% tax later)".to_string());
    }

    if risk_level == TaxRiskLevel::High {
        warn!(
            token = ?token,
            "Tier2: HIGH RISK - owner has full tax control"
        );
    } else {
        info!(
            token = ?token,
            risk_level = ?risk_level,
            detected = detected_functions.len(),
            "Tier2: tax control analysis complete"
        );
    }

    Ok(TaxControlReport {
        has_fee_controls,
        has_buy_fee_control,
        has_sell_fee_control,
        detected_functions,
        risk_level,
        notes,
    })
}

// ============================================================================
// CHECK 4: SUPPLY POWERS (mint, burn, rebase)
// ============================================================================

/// Analyze supply manipulation capabilities
///
/// Detects:
/// - Mint functions (can print tokens and dump)
/// - Burn functions (can destroy holder tokens)
/// - Rebase functions (can change balances)
/// - setBalance (god mode - caught in Tier 1)
///
/// Also classifies total supply into tiers:
/// - Tiny: < 1K
/// - Small: < 1M
/// - Normal: < 1B
/// - High: < 1T
/// - VeryHigh: < 1Q
/// - Insane: >= 1Q
async fn analyze_supply_powers(
    provider: Arc<Provider<Http>>,
    token: H160,
) -> Result<SupplyPowersReport> {
    debug!(token = ?token, "Tier2: analyzing supply powers");

    let bytecode = provider
        .get_code(token, None)
        .await
        .context("get bytecode")?;

    // Get token supply and decimals
    let token_contract = IERC20::new(token, provider.clone());
    let total_supply_raw = token_contract
        .total_supply()
        .call()
        .await
        .context("get total supply")?;

    let decimals = token_contract
        .decimals()
        .call()
        .await
        .unwrap_or(18);

    // Convert to human-readable supply
    let human_supply = u256_to_f64(total_supply_raw) / 10f64.powi(decimals as i32);
    let tier = classify_supply_tier(human_supply);

    // Function signatures for supply manipulation
    let patterns = [
        ("mint(address,uint256)", "mint"),
        ("mint(uint256)", "mint"),
        ("burn(uint256)", "burn"),
        ("burnFrom(address,uint256)", "burn"),
        ("rebase(uint256,uint256)", "rebase"),
        ("setBalance(address,uint256)", "balance_set"),
    ];

    let mut has_mint = false;
    let mut has_burn = false;
    let mut has_rebase = false;
    let mut has_balance_set = false;
    let mut detected_functions = Vec::new();

    // Scan for each pattern
    for (sig, category) in &patterns {
        if bytecode_contains_selector(&bytecode, sig) {
            detected_functions.push(sig.to_string());
            match *category {
                "mint" => has_mint = true,
                "burn" => has_burn = true,
                "rebase" => has_rebase = true,
                "balance_set" => has_balance_set = true,
                _ => {}
            }
        }
    }

    let mut notes = Vec::new();
    if has_mint {
        notes.push("Owner can mint tokens (can print and dump)".to_string());
    }
    if has_burn {
        notes.push("Owner can burn tokens".to_string());
    }
    if has_rebase {
        notes.push("Token has rebase mechanism (balances can change)".to_string());
    }
    if has_balance_set {
        notes.push("Owner can set arbitrary balances (GOD MODE)".to_string());
    }

    notes.push(format!("Total supply: {:.2} (tier: {:?})", human_supply, tier));

    if has_mint || has_balance_set {
        warn!(
            token = ?token,
            has_mint,
            has_balance_set,
            "Tier2: token has dangerous supply powers"
        );
    } else {
        info!(
            token = ?token,
            supply_tier = ?tier,
            has_mint,
            has_burn,
            "Tier2: supply powers analysis complete"
        );
    }

    Ok(SupplyPowersReport {
        has_mint,
        has_burn,
        has_rebase,
        has_balance_set,
        total_supply_raw,
        decimals,
        human_supply,
        tier,
        detected_functions,
        notes,
    })
}

// ============================================================================
// RISK COMPONENT BUILDERS (matches checks.rs pattern)
// ============================================================================

/// Build LP risk component
///
/// Scoring:
/// - Critical: 0/100 (HARD FAIL)
/// - High: 30/100
/// - Medium: 60/100
/// - Low: 100/100
///
/// Weight: 1.0 (highest priority)
fn build_lp_component(lp: &LpRiskReport, _app: &AppCfg) -> RiskComponent {
    let mut notes = lp.notes.clone();
    let weight = 1.0;  // Highest weight - LP is critical

    let (score, hard_fail) = match lp.lp_risk_level {
        LpRiskLevel::Critical => {
            notes.push("LP risk: CRITICAL (insufficient liquidity)".to_string());
            (0.0, true)  // Hard fail
        }
        LpRiskLevel::High => {
            notes.push("LP risk: HIGH (unlocked + owner-held)".to_string());
            (30.0, false)
        }
        LpRiskLevel::Medium => {
            notes.push("LP risk: MEDIUM (partially risky)".to_string());
            (60.0, false)
        }
        LpRiskLevel::Low => {
            notes.push("LP risk: LOW (safe)".to_string());
            (100.0, false)
        }
    };

    RiskComponent {
        name: "lp_safety",
        score,
        weight,
        hard_fail,
        notes,
    }
}

/// Build trading restrictions component
///
/// Scoring:
/// - High: 40/100 (blacklist + trading gate)
/// - Medium: 70/100 (blacklist OR trading gate)
/// - Low: 85/100 (only max tx/wallet)
/// - None: 100/100
///
/// Weight: 0.8
fn build_trading_restrictions_component(
    trading: &TradingRestrictionsReport,
    _app: &AppCfg,
) -> RiskComponent {
    let mut notes = trading.notes.clone();
    let weight = 0.8;

    let score = match trading.risk_level {
        RestrictionRiskLevel::High => {
            notes.push("Trading restrictions: HIGH (can block sells)".to_string());
            40.0
        }
        RestrictionRiskLevel::Medium => {
            notes.push("Trading restrictions: MEDIUM".to_string());
            70.0
        }
        RestrictionRiskLevel::Low => {
            notes.push("Trading restrictions: LOW".to_string());
            85.0
        }
        RestrictionRiskLevel::None => 100.0,
    };

    RiskComponent {
        name: "trading_restrictions",
        score,
        weight,
        hard_fail: false,
        notes,
    }
}

/// Build tax controls component
///
/// Scoring:
/// - High: 50/100 (full tax control)
/// - Medium: 75/100 (partial tax control)
/// - None: 100/100
///
/// Weight: 0.6
fn build_tax_component(tax: &TaxControlReport, _app: &AppCfg) -> RiskComponent {
    let mut notes = tax.notes.clone();
    let weight = 0.6;

    let score = match tax.risk_level {
        TaxRiskLevel::High => {
            notes.push("Tax controls: HIGH (can set 99% fees)".to_string());
            50.0
        }
        TaxRiskLevel::Medium => {
            notes.push("Tax controls: MEDIUM".to_string());
            75.0
        }
        TaxRiskLevel::Low => 90.0,
        TaxRiskLevel::None => 100.0,
    };

    RiskComponent {
        name: "tax_controls",
        score,
        weight,
        hard_fail: false,
        notes,
    }
}

/// Build supply powers component
///
/// Scoring:
/// - Has setBalance: 0/100 (HARD FAIL)
/// - Has mint: -30 points
/// - Has rebase: -20 points
///
/// Weight: 0.7
fn build_supply_component(supply: &SupplyPowersReport, _app: &AppCfg) -> RiskComponent {
    let mut notes = supply.notes.clone();
    let weight = 0.7;

    let mut score = 100.0;
    let mut hard_fail = false;

    // setBalance is god mode - should be caught in Tier 1, but double-check
    if supply.has_balance_set {
        score = 0.0;
        hard_fail = true;
        notes.push("CRITICAL: Can set arbitrary balances (god mode)".to_string());
    } else {
        if supply.has_mint {
            score -= 30.0;
            notes.push("Can mint tokens (dump risk)".to_string());
        }
        if supply.has_rebase {
            score -= 20.0;
            notes.push("Has rebase (balance manipulation)".to_string());
        }
    }

    RiskComponent {
        name: "supply_powers",
        score,
        weight,
        hard_fail,
        notes,
    }
}

// ============================================================================
// RISK AGGREGATION (matches checks.rs aggregate_risk)
// ============================================================================

/// Aggregate risk components using weighted average
///
/// Returns: (total_score, risk_level, flags, all_notes)
///
/// Risk Level Mapping:
/// - >= 75: Low Risk → FullBuy
/// - >= 50: Medium Risk → ProbeBuy
/// - < 50: High Risk → Reject
fn aggregate_risk_components(
    components: &[RiskComponent],
) -> (i32, OverallRiskLevel, Vec<String>, Vec<String>) {
    let mut weighted_sum = 0.0;
    let mut total_weight = 0.0;
    let mut flags = Vec::new();
    let mut all_notes = Vec::new();

    for comp in components {
        weighted_sum += comp.score * comp.weight;
        total_weight += comp.weight;

        // Generate flags based on component scores
        if comp.score < 50.0 {
            flags.push(format!("{}_high_risk", comp.name));
        } else if comp.score < 75.0 {
            flags.push(format!("{}_medium_risk", comp.name));
        }

        // Collect all notes
        all_notes.extend(comp.notes.clone());
    }

    // Calculate weighted average
    let final_score = if total_weight > 0.0 {
        (weighted_sum / total_weight) as i32
    } else {
        0
    };

    // Map score to risk level
    let risk_level = if final_score >= 75 {
        OverallRiskLevel::Low
    } else if final_score >= 50 {
        OverallRiskLevel::Medium
    } else {
        OverallRiskLevel::High
    };

    info!(
        score = final_score,
        risk_level = ?risk_level,
        flags = ?flags,
        "Tier2: risk aggregation complete"
    );

    (final_score, risk_level, flags, all_notes)
}

// ============================================================================
// HELPER FUNCTIONS
// ============================================================================

/// Classify supply into tiers based on human-readable amount
fn classify_supply_tier(human_supply: f64) -> SupplyTier {
    if human_supply < 1_000.0 {
        SupplyTier::Tiny
    } else if human_supply < 1_000_000.0 {
        SupplyTier::Small
    } else if human_supply < 1_000_000_000.0 {
        SupplyTier::Normal
    } else if human_supply < 1_000_000_000_000.0 {
        SupplyTier::High
    } else if human_supply < 1_000_000_000_000_000.0 {
        SupplyTier::VeryHigh
    } else {
        SupplyTier::Insane
    }
}