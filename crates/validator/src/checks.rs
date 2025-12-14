use std::path::PathBuf;
use anyhow::{anyhow, Result};
use ethers::{types::{H256}};

use ethers::providers::{Http, Provider};
use ethers::types::{Address as H160, U256};
use ethers::contract::abigen;
use tiny_keccak::{Hasher, Keccak};

use std::sync::Arc;
use std::time::Duration;
use alloy_primitives::{hex};
use ethers::middleware::Middleware;
use tokio::time::Instant;
use sniper_config::AppCfg;
use storage_hot::{ValidationJob};
use tracing::{info, warn};
// use sniper_config::{load_routers_cfg};
use crate::sim::{ValidatorSimulator};
// use crate::sim::{ValidatorSimulator, ValidationDecision};

use marketdata::EthPriceCache;
// use crate::OwnerKind;

abigen!(
    U2Router,
    r#"[
        function getAmountsOut(uint amountIn, address[] calldata path) external view returns (uint[] memory amounts)
    ]"#
);

abigen!(
    Ownable,
    r#"[
        function owner() external view returns (address)
    ]"#
);

abigen!(
    GetOwner,
    r#"[
        function getOwner() external view returns (address)
    ]"#
);

abigen!(
    Admin,
    r#"[
        function admin() external view returns (address)
    ]"#
);

abigen!(
    IUniswapV2Pair,
    r#"[
        function getReserves() external view returns (uint112 reserve0, uint112 reserve1, uint32)
        function token0() external view returns (address)
        function token1() external view returns (address)
        function totalSupply() external view returns (uint256)
        function balanceOf(address) external view returns (uint256)
    ]"#
);

abigen!(
    IERC20Metadata,
    r#"[
        function totalSupply() external view returns (uint256)
        function decimals() external view returns (uint8)
        function balanceOf(address account) external view returns (uint256)
    ]"#
);


// =============== Public result types ===============

#[derive(Clone, Debug)]
pub enum Decision {
    Reject { reason: String },
    ProbeBuy,
    FullBuy,
}

#[derive(Clone, Debug)]
pub struct ProxyInfo {
    pub is_proxy: bool,
    pub implementation: Option<H160>,
    pub admin: Option<H160>,
}

#[derive(Clone, Debug)]
pub struct EngineResult {
    pub decision: Decision,
    /// Overall risk score in [0, 100]; higher = safer
    pub total_score: i32,
    /// Coarse-grained risk classification derived from total_score
    pub risk_level: OverallRiskLevel,
    /// Optional notes aggregated from all risk components
    pub risk_notes: Vec<String>,
    pub flags: Vec<String>,
    pub liq_eth: Option<f64>,
    pub liq_eth_usd: Option<f64>,
    pub est_tax_pct: Option<f32>,
    pub price_impact_pct: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerKind {
    Zero,
    Eoa,
    Contract,
    Unknown
}

#[derive(Clone, Debug)]
pub struct Suspicion {
    pub has_blacklist: bool,
    pub has_whitelist: bool,
    pub has_trading_gate: bool,
    pub has_fee_controls: bool,
    pub has_max_tx_wallet: bool,
    pub selectors: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug)]
enum SuspiciousKind {
    Blacklist,
    Whitelist,
    TradingGate,
    FeeControl,
    MaxTxWallet,
}

struct SuspiciousSigPattern {
    sig: &'static str,      // Solidity function signature
    label: &'static str,    // friendly name for logging
    kind: SuspiciousKind,
}

// Common patterns seen in blacklist / trading restriction / fee-control tokens.
// This list is heuristic: you can extend/tune it over time.
const SUSPICIOUS_SIG_PATTERNS: &[SuspiciousSigPattern] = &[
    // --- Blacklist / bot control ---
    SuspiciousSigPattern {
        sig: "setBlacklist(address,bool)",
        label: "setBlacklist(address,bool)",
        kind: SuspiciousKind::Blacklist,
    },
    SuspiciousSigPattern {
        sig: "setBlackList(address,bool)",
        label: "setBlackList(address,bool)",
        kind: SuspiciousKind::Blacklist,
    },
    SuspiciousSigPattern {
        sig: "blacklistAddress(address,bool)",
        label: "blacklistAddress(address,bool)",
        kind: SuspiciousKind::Blacklist,
    },
    SuspiciousSigPattern {
        sig: "setIsBot(address,bool)",
        label: "setIsBot(address,bool)",
        kind: SuspiciousKind::Blacklist,
    },
    SuspiciousSigPattern {
        sig: "setBots(address[],bool)",
        label: "setBots(address[],bool)",
        kind: SuspiciousKind::Blacklist,
    },
    SuspiciousSigPattern {
        sig: "addBot(address)",
        label: "addBot(address)",
        kind: SuspiciousKind::Blacklist,
    },
    SuspiciousSigPattern {
        sig: "removeBot(address)",
        label: "removeBot(address)",
        kind: SuspiciousKind::Blacklist,
    },

    // --- Whitelist / exemptions ---
    SuspiciousSigPattern {
        sig: "setWhitelist(address,bool)",
        label: "setWhitelist(address,bool)",
        kind: SuspiciousKind::Whitelist,
    },
    SuspiciousSigPattern {
        sig: "setIsFeeExempt(address,bool)",
        label: "setIsFeeExempt(address,bool)",
        kind: SuspiciousKind::Whitelist,
    },

    // --- Trading gates / pause/unpause / enableTrading ---
    SuspiciousSigPattern {
        sig: "setTradingEnabled(bool)",
        label: "setTradingEnabled(bool)",
        kind: SuspiciousKind::TradingGate,
    },
    SuspiciousSigPattern {
        sig: "enableTrading()",
        label: "enableTrading()",
        kind: SuspiciousKind::TradingGate,
    },
    SuspiciousSigPattern {
        sig: "openTrading()",
        label: "openTrading()",
        kind: SuspiciousKind::TradingGate,
    },
    SuspiciousSigPattern {
        sig: "setSwapEnabled(bool)",
        label: "setSwapEnabled(bool)",
        kind: SuspiciousKind::TradingGate,
    },
    SuspiciousSigPattern {
        sig: "pause()",
        label: "pause()",
        kind: SuspiciousKind::TradingGate,
    },
    SuspiciousSigPattern {
        sig: "unpause()",
        label: "unpause()",
        kind: SuspiciousKind::TradingGate,
    },

    // --- Max tx / max wallet ---
    SuspiciousSigPattern {
        sig: "setMaxTxAmount(uint256)",
        label: "setMaxTxAmount(uint256)",
        kind: SuspiciousKind::MaxTxWallet,
    },
    SuspiciousSigPattern {
        sig: "setMaxWalletAmount(uint256)",
        label: "setMaxWalletAmount(uint256)",
        kind: SuspiciousKind::MaxTxWallet,
    },
    SuspiciousSigPattern {
        sig: "setMaxTxPercent(uint256)",
        label: "setMaxTxPercent(uint256)",
        kind: SuspiciousKind::MaxTxWallet,
    },
    SuspiciousSigPattern {
        sig: "setMaxWalletPercent(uint256)",
        label: "setMaxWalletPercent(uint256)",
        kind: SuspiciousKind::MaxTxWallet,
    },

    // --- Fee / tax controls (overlaps with fee-power check) ---
    SuspiciousSigPattern {
        sig: "setBuyFee(uint256)",
        label: "setBuyFee(uint256)",
        kind: SuspiciousKind::FeeControl,
    },
    SuspiciousSigPattern {
        sig: "setSellFee(uint256)",
        label: "setSellFee(uint256)",
        kind: SuspiciousKind::FeeControl,
    },
    SuspiciousSigPattern {
        sig: "setFees(uint256,uint256)",
        label: "setFees(uint256,uint256)",
        kind: SuspiciousKind::FeeControl,
    },
    SuspiciousSigPattern {
        sig: "updateFees(uint256,uint256)",
        label: "updateFees(uint256,uint256)",
        kind: SuspiciousKind::FeeControl,
    },
    SuspiciousSigPattern {
        sig: "setTax(uint256)",
        label: "setTax(uint256)",
        kind: SuspiciousKind::FeeControl,
    },
    SuspiciousSigPattern {
        sig: "setTaxes(uint256,uint256)",
        label: "setTaxes(uint256,uint256)",
        kind: SuspiciousKind::FeeControl,
    },
];

const SUPPLY_SIG_PATTERNS: &[SupplyPowerSigPattern] = &[
    // Mint
    SupplyPowerSigPattern {
        sig: "mint(address,uint256)",
        label: "mint(address,uint256)",
        kind: SupplyPowerKind::Mint,
    },
    SupplyPowerSigPattern {
        sig: "mint(uint256)",
        label: "mint(uint256)",
        kind: SupplyPowerKind::Mint,
    },
    SupplyPowerSigPattern {
        sig: "grantRole(bytes32,address)",
        label: "grantRole(bytes32,address)", // may grant MINTER_ROLE, etc.
        kind: SupplyPowerKind::Mint,
    },

    // Burn
    SupplyPowerSigPattern {
        sig: "burn(uint256)",
        label: "burn(uint256)",
        kind: SupplyPowerKind::Burn,
    },
    SupplyPowerSigPattern {
        sig: "burnFrom(address,uint256)",
        label: "burnFrom(address,uint256)",
        kind: SupplyPowerKind::Burn,
    },

    // Rebase / rebalance
    SupplyPowerSigPattern {
        sig: "rebase(uint256,uint256)",
        label: "rebase(uint256,uint256)",
        kind: SupplyPowerKind::Rebase,
    },
    SupplyPowerSigPattern {
        sig: "rebase(int256)",
        label: "rebase(int256)",
        kind: SupplyPowerKind::Rebase,
    },

    // Direct balance setters (very dangerous)
    SupplyPowerSigPattern {
        sig: "setBalance(address,uint256)",
        label: "setBalance(address,uint256)",
        kind: SupplyPowerKind::BalanceSet,
    },
    SupplyPowerSigPattern {
        sig: "setBalances(address[],uint256[])",
        label: "setBalances(address[],uint256[])",
        kind: SupplyPowerKind::BalanceSet,
    },
];


#[derive(Clone, Debug)]
pub struct DeployerHoldingsReport {
    pub deployer_holds_tokens: bool,
    pub deployer_token_pct: f64,
    pub deployer_balance: U256,
    pub total_supply: U256,
    pub notes: Vec<String>,
}


#[derive(Clone, Debug)]
pub struct LpRiskReport {
    pub pair_address: H160,
    pub lp_token_address: H160,        // same as pair for Uniswap V2-style
    pub reserve_token: U256,
    pub reserve_weth: U256,
    pub total_lp_supply: U256,

    pub reserve_weth_eth: f64,

    // Who holds the LP?
    pub lp_locked_pct: f64,           // % LP held by known lockers/burn
    pub lp_owner_family_pct: f64,     // % LP held by {token_owner, deployer, router-unusual}
    pub lp_top_n_concentration_pct: f64, // % LP held by top N holders if you later compute it

    // Simple flags
    pub is_lp_locked: bool,           // heuristics based on locker/burn addresses
    pub is_liquidity_tiny: bool,      // below your ETH threshold
    pub is_lp_mostly_owned_by_owner_family: bool,

    // Useful addresses
    pub main_lp_holder: Option<H160>, // biggest LP holder (among addresses we checked)
    pub main_lp_holder_is_locker: bool,
    pub main_lp_holder_is_owner_family: bool,

    // Summary
    pub lp_risk_level: LpRiskLevel,   // Low / Medium / High / Critical
    pub notes: Vec<String>,           // human-readable reasons
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LpRiskLevel {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverallRiskLevel {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug)]
pub struct RiskComponent {
    /// Name of the component, e.g. "simulation", "owner_proxy", "lp"
    pub name: &'static str,  /// 0–100, higher = safer on this axis
    pub score: f64, /// Relative importance of this component
    pub weight: f64,  /// If true, this component forces the whole token to be rejected
    pub hard_fail: bool,  /// Human-readable notes explaining the score / penalties
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupplyTier {
    Tiny,
    Small,
    Normal,
    High,
    VeryHigh,
    Insane,
}

#[derive(Clone, Debug)]
pub struct SupplyPowersReport {
    pub has_mint: bool,
    pub has_burn: bool,
    pub has_rebase: bool,
    pub has_balance_set: bool,

    pub total_supply_raw: U256,
    pub decimals: u8,
    pub human_supply: f64,
    pub tier: SupplyTier,

    pub selectors: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug)]
enum SupplyPowerKind {
    Mint,
    Burn,
    Rebase,
    BalanceSet,
}

struct SupplyPowerSigPattern {
    sig: &'static str,
    label: &'static str,
    kind: SupplyPowerKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgeTier {
    Fresh,      // 0–1 blocks
    VeryYoung,  // 2–5 blocks
    Young,      // 6–30 blocks
    Mature,     // >30 blocks
}

#[derive(Clone, Debug)]
pub struct AgeReport {
    pub lp_block: u64,
    pub latest_block: u64,
    pub age_blocks: u64,
    pub age_seconds_est: f64,
    pub tier: AgeTier,
}




pub async fn validate_job(
    provider: Arc<Provider<Http>>,
    app: &AppCfg,
    job: &ValidationJob,
    simulator: Option<Arc<ValidatorSimulator>>,
    // price_cache: Option<Arc<EthPriceCache>>,
) -> Result<EngineResult> {

    let validation_start = Instant::now();

    let token = job.token.ok_or_else(|| anyhow!("no token"))?;
    let token_h160 = to_h160(token);
    let mut components: Vec<RiskComponent> = Vec::new();

    // ===== 1. Simulation → RiskComponent =====
    let sim_start = Instant::now();
    let simulator = simulator.ok_or_else(|| anyhow!("simulator required but not provided"))?;
    let decision = simulator.validate_token(token, job.pair).await?;
    let mut components: Vec<RiskComponent> = Vec::new();

    if !decision.is_accept() {
        let reason = decision.reason().unwrap_or("Simulation failed").to_string();

        let sim_component = RiskComponent {
            name: "simulation",
            score: 0.0,
            weight: 1.0,
            hard_fail: true,
            notes: vec![format!("Simulation reject: {reason}")],
        };

        components.push(sim_component);

        let (total_score, risk_level, risk_notes) = aggregate_risk(&components);

        return Ok(EngineResult {
            decision: Decision::Reject { reason },
            total_score: total_score.round() as i32,
            risk_level,
            risk_notes,
            flags: vec!["sim_failed".into()],
            liq_eth: None,
            liq_eth_usd: None,
            est_tax_pct: None,
            price_impact_pct: Some(decision.round_trip_loss_pct() as f32),
        });

    }

    let loss_pct = decision.round_trip_loss_pct();

    let sim_score = if loss_pct <= 5.0 {
        95.0
    } else if loss_pct <= 15.0 {
        80.0
    } else if loss_pct <= 30.0 {
        50.0
    } else {
        20.0
    };

    let mut notes = vec![format!("Round-trip loss: {:.2}%", loss_pct)];

    if loss_pct > 30.0 {
        notes.push("High loss on sim; consider de-prioritizing".to_string());
    }

    let sim_component = RiskComponent {
        name: "simulation",
        score: sim_score,
        weight: 0.5, // simulation is very important
        hard_fail: false,
        notes,
    };

    components.push(sim_component);
    let sim_duration = sim_start.elapsed();

    // ===== 2. Owner / Proxy → RiskComponent =====
    let owner_proxy_start = Instant::now();
    let (owner_opt, owner_kind) = identify_owner(provider.clone(), token_h160).await?;

    let deployer_opt: Option<H160> = job
        .token_deployer
        .map(|addr| to_h160(addr));

    info!(
        token = ?token,
        owner = ?owner_opt,
        owner_kind = ?owner_kind,
        "Owner identification complete"
    );

    let proxy_info = detect_proxy(provider.clone(), token_h160).await?;

    info!(
        token = ?token,
        is_proxy = proxy_info.is_proxy,
        implementation = ?proxy_info.implementation,
        proxy_admin = ?proxy_info.admin,
        "Proxy detection complete"
    );

    // Owner/proxy scoring
    let mut owner_score = 100.0_f64;
    let mut owner_notes: Vec<String> = Vec::new();

    let weights = app.validator.hot.as_ref().and_then(|h| h.weights.as_ref());
    let bonuses = app.validator.hot.as_ref().and_then(|h| h.bonuses.as_ref());
    let decisions = app.validator.hot.as_ref().and_then(|h| h.decisions.as_ref());

    let owner_present_eoa = weights.and_then(|w| w.owner_present_eoa).unwrap_or(25.0) as f64;
    let owner_present_contract = weights.and_then(|w| w.owner_present_contract).unwrap_or(10.0) as f64;
    let bytecode_tax_fee_pause = weights.and_then(|w| w.bytecode_tax_fee_pause).unwrap_or(15.0) as f64;
    let max_tx_or_wallet = weights.and_then(|w| w.max_tx_or_wallet).unwrap_or(20.0) as f64;

    let owner_renounced = bonuses.and_then(|b| b.owner_renounced).unwrap_or(-30.0) as f64;

    match owner_kind {
        OwnerKind::Zero => {
            // Ownership renounced – treat as a *bonus*.
            // bonuses.owner_renounced is negative, so subtracting it adds safety.
            let bonus = owner_renounced;
            owner_score -= bonus; // bonus is negative, so this increases score.
            owner_notes.push(format!(
                "Ownership renounced (owner == 0x0), bonus {}",
                bonus
            ));
        }
        OwnerKind::Eoa => {
            // EOA owner present – use configured penalty.
            let penalty = owner_present_eoa;
            owner_score -= penalty;
            owner_notes.push(format!(
                "EOA owner (centralized control), penalty {}",
                penalty
            ));
        }
        OwnerKind::Contract => {
            // Contract owner present – use configured penalty.
            let penalty = owner_present_contract;
            owner_score -= penalty;
            owner_notes.push(format!(
                "Contract owner (could be multisig/governance), penalty {}",
                penalty
            ));

            // TODO: if you later detect it is a multisig (Gnosis Safe, etc),
            // you can apply bonuses.multisig_owner here:
            //
            // let bonus = b.multisig_owner as f64;
            // owner_score -= bonus; // negative => increases score
            // owner_notes.push(format!("Multisig owner detected, bonus {}", bonus));
        }
        OwnerKind::Unknown => {
            // No explicit config for this; treat as “some risk” – reuse contract penalty as a middle ground.
            let penalty = owner_present_contract;
            owner_score -= penalty;
            owner_notes.push(format!(
                "Owner kind unknown, applying contract-like penalty {}",
                penalty
            ));
        }
    }

    match owner_kind {
        OwnerKind::Zero => {
            owner_notes.push("Ownership renounced (owner == 0x0)".to_string());
        }
        OwnerKind::Eoa => {
            owner_score -= 30.0;
            owner_notes.push("EOA owner (centralized control)".to_string());
        }
        OwnerKind::Contract => {
            owner_score -= 10.0;
            owner_notes.push("Contract owner (could be multisig or governance)".to_string());
        }
        OwnerKind::Unknown => {
            owner_score -= 20.0;
            owner_notes.push("Owner type unknown".to_string());
        }
    }

    if proxy_info.is_proxy {
        // General proxy penalty: upgradeable implementation
        let proxy_penalty = 20.0_f64;
        owner_score -= proxy_penalty;
        owner_notes.push(format!(
            "EIP-1967 proxy detected (upgradeable implementation), penalty {}",
            proxy_penalty
        ));

        if let Some(admin_addr) = proxy_info.admin {
            // Classify proxy admin as well
            let admin_kind = classify_owner_kind(provider.clone(), admin_addr).await?;
            match admin_kind {
                OwnerKind::Eoa => {
                    let penalty = 30.0_f64;
                    owner_score -= penalty;
                    owner_notes.push(format!(
                        "EOA proxy admin {:?} (high upgrade rug risk), penalty {}",
                        admin_addr, penalty
                    ));
                }
                OwnerKind::Contract => {
                    let penalty = 10.0_f64;
                    owner_score -= penalty;
                    owner_notes.push(format!(
                        "Contract proxy admin (could be multisig/timelock), penalty {}",
                        penalty
                    ));
                }
                OwnerKind::Zero => {
                    owner_notes.push("Proxy admin set to zero".to_string());
                }
                OwnerKind::Unknown => {
                    let penalty = 10.0_f64;
                    owner_score -= penalty;
                    owner_notes.push(format!(
                        "Proxy admin kind unknown, penalty {}",
                        penalty
                    ));
                }
            }
        } else {
            owner_notes.push("Proxy detected but no admin slot found".to_string());
        }
    }

    if owner_score < 0.0 {
        owner_score = 0.0;
    }
    if owner_score > 100.0 {
        owner_score = 100.0;
    }

    let owner_component = RiskComponent {
        name: "owner_proxy",
        score: owner_score,
        weight: 0.3,   // you can tune this weight later or move it to config
        hard_fail: false,
        notes: owner_notes,
    };

    components.push(owner_component);
    let owner_proxy_duration = owner_proxy_start.elapsed();

    // ===== 2. LP / Liquidity → RiskComponent =====
    let lp_start = Instant::now();
    let weth: H160 = app
        .uniswap
        .weth
        .parse()
        .expect("invalid WETH address in config");

    let min_weth_liquidity_eth = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.thresholds.as_ref())
        .and_then(|t| t.min_liquidity_eth)
        .unwrap_or(15.0);

    // let lp_report = analyze_lp(provider.clone(), to_h160(job.pair), token_h160, weth, min_weth_liquidity_eth, owner_opt, deployer_opt, &[]).await?;
    let locker_addrs: Vec<H160> = Vec::new();

    let lp_report = analyze_lp(
        provider.clone(),
        to_h160(job.pair),
        token_h160,
        weth,
        min_weth_liquidity_eth,
        owner_opt,
        deployer_opt,
        locker_addrs.as_slice(),
    ).await?;

    // Old marketdata
    // let eth_price_usd =  3300.0;
    // let liq_eth = lp_report.reserve_weth_eth;
    // let liq_eth_usd = Some(liq_eth * eth_price_usd);

    // get data from Portal API
    let portal_api_key: String = app.validator.api_key1.clone();
    let price_cache = EthPriceCache::new_with_portals(
        portal_api_key,
        Some(PathBuf::from("temp_data/marketdata/eth_price.json")),
        Duration::from_secs(2 * 60 * 60),
    ).await?;

    let liq_eth = lp_report.reserve_weth_eth;
    let liq_eth_usd = match price_cache.get_or_refresh().await {
        Ok(eth_price_usd) => {
            info!("ETH price: ${:.2}, Liquidity: {:.4} ETH (${:.2})",
                  eth_price_usd, liq_eth, liq_eth * eth_price_usd);
            Some(liq_eth * eth_price_usd)
        },
        Err(e) => {
            warn!(
                error = ?e,
                "Failed to fetch ETH price - continuing validation without USD values"
            );
            None
        }
    };

    info!(
        token = ?token,
        pair = ?job.pair,
        liq_eth = ?liq_eth,
        liq_eth_usd = ?liq_eth_usd,
        lp_risk = ?lp_report.lp_risk_level,
        lp_notes = ?lp_report.notes,
        "LP analysis complete"
    );

    let (lp_score, mut lp_notes) = match lp_report.lp_risk_level {
        LpRiskLevel::Low => (90.0, vec!["LP risk: Low".to_string()]),
        LpRiskLevel::Medium => (70.0, vec!["LP risk: Medium".to_string()]),
        LpRiskLevel::High => (40.0, vec!["LP risk: High".to_string()]),
        LpRiskLevel::Critical => (10.0, vec!["LP risk: Critical".to_string()]),
    };

    // Include detailed LP notes from the report
    lp_notes.extend(lp_report.notes.clone());

    let lp_component = build_lp_component(&lp_report, app);
    components.push(lp_component);

    // After LP analysis, add deployer token holdings check
    let deployer_holdings = analyze_deployer_holdings(
        provider.clone(),
        token_h160,
        deployer_opt,
    ).await?;

    info!(
        token = ?token,
        deployer_token_pct = deployer_holdings.deployer_token_pct,
        notes = ?deployer_holdings.notes,
        "Deployer token holdings analysis complete"
    );

    // Build component for scoring
    let deployer_component = build_deployer_holdings_component(&deployer_holdings, app);
    components.push(deployer_component);
    let lp_duration = lp_start.elapsed();

    // ===== 3. Trading restrictions / blacklist detection → RiskComponent =====
    let trading_restrictions_blacklist_start = Instant::now();
    let suspicion = analyze_trading_restrictions(provider.clone(), token_h160).await?;

    info!(
        token = ?token,
        has_blacklist = suspicion.has_blacklist,
        has_whitelist = suspicion.has_whitelist,
        has_trading_gate = suspicion.has_trading_gate,
        has_fee_controls = suspicion.has_fee_controls,
        has_max_tx_wallet = suspicion.has_max_tx_wallet,
        selectors = ?suspicion.selectors,
        "Trading restriction / blacklist analysis complete"
    );

    // Start from 100 and subtract penalties based on config weights.
    let mut tr_score = 100.0_f64;
    let mut tr_notes: Vec<String> = Vec::new();

    // Blacklist-style controls (bots, blacklist mappings, etc.)
    if suspicion.has_blacklist {
        let penalty = bytecode_tax_fee_pause;
        tr_score -= penalty;
        tr_notes.push(format!(
            "Blacklist / bot-control functions detected (selectors: {:?}), penalty {}",
            suspicion.selectors, penalty
        ));
    }

    // Trading gates / pause / enableTrading-style switches
    if suspicion.has_trading_gate {
        let penalty = bytecode_tax_fee_pause;
        tr_score -= penalty;
        tr_notes.push(format!(
            "Trading gate / pause controls detected, penalty {}",
            penalty
        ));
    }

    // Max tx / max wallet restrictions
    if suspicion.has_max_tx_wallet {
        let penalty = max_tx_or_wallet;
        tr_score -= penalty;
        tr_notes.push(format!(
            "Max tx / max wallet restriction functions detected, penalty {}",
            penalty
        ));
    }

    // Whitelist / fee-exempt controls: informational only for now
    if suspicion.has_whitelist {
        tr_notes.push("Whitelist / fee-exempt controls present".to_string());
    }

    if tr_score < 0.0 {
        tr_score = 0.0;
    }
    if tr_score > 100.0 {
        tr_score = 100.0;
    }

    let trading_component = RiskComponent {
        name: "trading_restrictions",
        score: tr_score,
        weight: 0.2,   // tune later if needed
        hard_fail: false,
        notes: tr_notes,
    };
    components.push(trading_component);
    let trading_restrictions_blacklist_duration = trading_restrictions_blacklist_start.elapsed();

    // ===== 4. Tax / fee power → RiskComponent =====
    let tax_fee_power = Instant::now();
    let tax_component = build_tax_power_component(&suspicion, app);
    components.push(tax_component);
    let tax_fee_power_duration = tax_fee_power.elapsed();

    // ===== 5. Supply powers / supply magnitude → RiskComponent =====
    let suppy_power_start = Instant::now();
    let supply_report = analyze_supply_powers(provider.clone(), token_h160).await?;

    info!(
        token = ?token,
        has_mint = supply_report.has_mint,
        has_burn = supply_report.has_burn,
        has_rebase = supply_report.has_rebase,
        has_balance_set = supply_report.has_balance_set,
        human_supply = supply_report.human_supply,
        tier = ?supply_report.tier,
        "Supply powers / supply magnitude analysis complete"
    );

    let supply_component = build_supply_powers_component(&supply_report, app);
    components.push(supply_component);
    let suppy_power_start_duration = suppy_power_start.elapsed();


    // ===== 6. Age / time-in-wild → RiskComponent =====
    let age_start = Instant::now();
    let age_report = analyze_age(provider.clone(), job).await?;

    info!(
        token = ?token,
        lp_block = age_report.lp_block,
        latest_block = age_report.latest_block,
        age_blocks = age_report.age_blocks,
        age_seconds = age_report.age_seconds_est,
        tier = ?age_report.tier,
        "Age analysis complete"
    );

    let age_component = build_age_component(&age_report, app);
    components.push(age_component);

    let max_age_blocks = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.thresholds.as_ref())
        .and_then(|t| t.max_age_blocks)
        .unwrap_or(10);

    if age_report.age_blocks > max_age_blocks {
        let reason = format!(
            "Token too old: {} blocks (max allowed: {})",
            age_report.age_blocks,
            max_age_blocks
        );

        info!(
            token = ?token,
            age_blocks = age_report.age_blocks,
            max_age_blocks = max_age_blocks,
            "Rejecting token: too old"
        );

        return Ok(EngineResult {
            decision: Decision::Reject { reason: reason.clone() },
            total_score: 0,
            risk_level: OverallRiskLevel::High,
            risk_notes: vec![reason],
            flags: vec!["age_too_old".into()],
            liq_eth: None,
            liq_eth_usd: None,
            est_tax_pct: None,
            price_impact_pct: None,
        });
    }

    let age_duration = age_start.elapsed();

    // ===== Aggregate all components → total_score + risk_level =====
    let (total_score_f, risk_level, risk_notes) = aggregate_risk(&components);
    let risk_score = (100.0 - total_score_f).clamp(0.0, 100.0);

    let max_full = decisions.and_then(|w| w.max_score_for_full_buy).unwrap_or(20.0) as f64;
    let max_probe = decisions.and_then(|w| w.max_score_for_probe_buy).unwrap_or(20.0) as f64;
    let reject_threshold = decisions.and_then(|w| w.reject_score).unwrap_or(20.0) as f64;

    let base_decision = if risk_score <= max_full {
        Decision::FullBuy
    } else if risk_score <= max_probe {
        Decision::ProbeBuy
    } else if risk_score <= reject_threshold {
        Decision::Reject {
            reason: format!(
                "Risk score {:.1} above reject threshold {:.1}",
                risk_score, reject_threshold
            ),
        }
    } else {
        Decision::Reject {
            reason: format!(
                "Risk score {:.1} above reject threshold {:.1}",
                risk_score, reject_threshold
            ),
        }
    };

    // === Age-based override ===
    let final_decision = match (base_decision, age_report.tier) {
        (Decision::FullBuy, AgeTier::Fresh | AgeTier::VeryYoung) => {
            Decision::ProbeBuy
        }
        (d, _) => d,
    };

    let total_duration = validation_start.elapsed();

    info!(
        token = ?token,
        total_score = total_score_f,
        risk_score = risk_score,
        risk_level = ?risk_level,
        age_tier = ?age_report.tier,
        decision = ?final_decision,
        total_duration_secs = format!("{:.3}", total_duration.as_secs_f64()),
        sim_duration_secs = format!("{:.3}", sim_duration.as_secs_f64()),
        owner_proxy_duration_secs = format!("{:.3}", owner_proxy_duration.as_secs_f64()),
        lp_duration_secs = format!("{:.3}", lp_duration.as_secs_f64()),
        trading_restrictions_blacklist_duration_secs = format!("{:.3}", trading_restrictions_blacklist_duration.as_secs_f64()),
        tax_fee_power_duration_secs = format!("{:.3}", tax_fee_power_duration.as_secs_f64()),
        suppy_power_start_duration_secs = format!("{:.3}", suppy_power_start_duration.as_secs_f64()),
        age_duration_secs = format!("{:.3}", age_duration.as_secs_f64()),
        sim_pct = format!("{:.1}", sim_duration.as_secs_f64() / total_duration.as_secs_f64() * 100.0),
        "Validation Complete"
    );

    Ok(EngineResult {
        decision: final_decision,
        total_score: total_score_f.round() as i32,
        risk_level,
        risk_notes,
        flags: vec!["sim_passed".into()],
        liq_eth: Some(liq_eth),
        liq_eth_usd,
        est_tax_pct: Some(decision.round_trip_loss_pct() as f32),
        price_impact_pct: Some(decision.round_trip_loss_pct() as f32),
    })
}

/// Detects the owner/admin of a token contract.
/// Returns (owner_address, OwnerKind)
pub async fn identify_owner(
    provider: Arc<Provider<Http>>,
    token: H160,
) -> Result<(Option<H160>, OwnerKind)>
{
    // --- 1) Try owner() ---
    let ownable = Ownable::new(token, provider.clone());
    if let Ok(addr) = ownable.owner().call().await {
        let kind = classify_owner_kind(provider.clone(), addr).await?;
        info!(kind = ?kind, "try owner");
        return Ok((Some(addr), kind));
    }

    // --- 2) Try getOwner() ---
    let get_owner = GetOwner::new(token, provider.clone());
    if let Ok(addr) = get_owner.get_owner().call().await {
        let kind = classify_owner_kind(provider.clone(), addr).await?;
        info!(kind = ?kind, "try getOwner");
        return Ok((Some(addr), kind));
    }

    // --- 3) Try admin() ---
    let admin = Admin::new(token, provider.clone());
    if let Ok(addr) = admin.admin().call().await {
        let kind = classify_owner_kind(provider.clone(), addr).await?;
        info!(kind = ?kind, "try admin");
        return Ok((Some(addr), kind));
    }

    // --- No owner/admin found ---
    Ok((None, OwnerKind::Unknown))
}

/// Classifies address as Zero, EOA, Contract, or Unknown
pub async fn classify_owner_kind(
    provider: Arc<Provider<Http>>,
    addr: H160,
) -> Result<OwnerKind>
{
    if addr == H160::zero() {
        return Ok(OwnerKind::Zero);
    }

    match provider.get_code(addr, None).await {
        Ok(code) => {
            if code.len() == 0 {
                Ok(OwnerKind::Eoa)
            } else {
                Ok(OwnerKind::Contract)
            }
        }
        Err(_) => Ok(OwnerKind::Unknown),
    }
}

/// Detects EIP-1967-style proxy information for a contract.
/// Returns whether it's a proxy, and (implementation, admin) if found.
pub async fn detect_proxy(
    provider: Arc<Provider<Http>>,
    proxy_addr: H160,
) -> Result<ProxyInfo> {
    // EIP-1967 slots (implementation & admin)
    let impl_slot = h256_from_hex(
        "360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc",
    );

    let admin_slot = h256_from_hex(
        "b53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103",
    );

    // Read storage at implementation slot
    let impl_word = provider
        .get_storage_at(proxy_addr, impl_slot, None)
        .await?;

    let mut implementation: Option<H160> = None;
    let mut admin: Option<H160> = None;

    // Interpret impl slot
    if impl_word != H256::zero() {
        let impl_addr = storage_word_to_h160(impl_word);

        // Sanity check: does this address have code?
        let code = provider.get_code(impl_addr, None).await?;
        if !code.0.is_empty() {
            implementation = Some(impl_addr);
        }
    }

    // Read storage at admin slot
    let admin_word = provider
        .get_storage_at(proxy_addr, admin_slot, None)
        .await?;

    if admin_word != H256::zero() {
        let admin_addr = storage_word_to_h160(admin_word);
        // Admin might be EOA or contract; we don't require code here
        admin = Some(admin_addr);
    }

    let is_proxy = implementation.is_some();

    Ok(ProxyInfo {
        is_proxy,
        implementation,
        admin,
    })
}

/// Analyze Uniswap V2-style LP risk for (token, WETH) pair.
///
/// For now:
/// - Looks at reserves + totalSupply
/// - Treats 0x0 + 0xdead as "burn" LP (locked)
/// - Has a placeholder for known lockers (empty vec)
/// - Uses owner/deployer as "owner family"
pub async fn analyze_lp(
    provider: Arc<Provider<Http>>,
    pair: H160,
    token: H160,
    weth: H160,
    min_weth_liquidity_eth: f64,
    owner_opt: Option<H160>,
    deployer_opt: Option<H160>,
    locker_addrs: &[H160],
) -> Result<LpRiskReport> {

    let pair_contract = IUniswapV2Pair::new(pair, provider.clone());

    // --- 1) Introspect pair: token0/token1, reserves, totalSupply ---
    let token0 = pair_contract.token_0().call().await?;
    let token1 = pair_contract.token_1().call().await?;

    let (reserve0, reserve1, _) = pair_contract.get_reserves().call().await?;
    let total_lp_supply = pair_contract.total_supply().call().await?;

    // Map reserves to (token, weth)
    let (reserve_token, reserve_weth) = if token0 == weth && token1 == token {
        (U256::from(reserve1), U256::from(reserve0))
    } else if token1 == weth && token0 == token {
        (U256::from(reserve0), U256::from(reserve1))
    } else {
        warn!(
            pair = ?pair,
            token = ?token,
            weth = ?weth,
            token0 = ?token0,
            token1 = ?token1,
            "analyze_lp: pair is not (token, WETH)"
        );
        // Treat as zero-liquidity / critical risk
        return Ok(LpRiskReport {
            pair_address: pair,
            lp_token_address: pair,
            reserve_token: U256::zero(),
            reserve_weth: U256::zero(),
            total_lp_supply,
            reserve_weth_eth: 0.0,
            lp_locked_pct: 0.0,
            lp_owner_family_pct: 0.0,
            lp_top_n_concentration_pct: 0.0,
            is_lp_locked: false,
            is_liquidity_tiny: true,
            is_lp_mostly_owned_by_owner_family: false,
            main_lp_holder: None,
            main_lp_holder_is_locker: false,
            main_lp_holder_is_owner_family: false,
            lp_risk_level: LpRiskLevel::Critical,
            notes: vec!["Pair is not token–WETH; treating as critical LP risk".to_string()],
        });
    };

    // If no supply or no reserves -> dead / empty pool
    if total_lp_supply.is_zero() || reserve_weth.is_zero() {
        return Ok(LpRiskReport {
            pair_address: pair,
            lp_token_address: pair,
            reserve_token,
            reserve_weth,
            total_lp_supply,
            reserve_weth_eth: 0.0,
            lp_locked_pct: 0.0,
            lp_owner_family_pct: 0.0,
            lp_top_n_concentration_pct: 0.0,
            is_lp_locked: false,
            is_liquidity_tiny: true,
            is_lp_mostly_owned_by_owner_family: false,
            main_lp_holder: None,
            main_lp_holder_is_locker: false,
            main_lp_holder_is_owner_family: false,
            lp_risk_level: LpRiskLevel::Critical,
            notes: vec!["Empty or dead liquidity pool".to_string()],
        });
    }

    // --- 2) Compute WETH reserve in ETH units (approx) ---
    let reserve_weth_eth = u256_to_f64(reserve_weth) / 1e18_f64;

    // Basic thresholds:
    // - min_weth_liquidity_eth comes from config (validator.hot.thresholds.min_liquidity_eth)
    // - the others are still local constants for now (can later be moved to config too)
    let locked_lp_safe_threshold_pct = 70.0_f64;
    let owner_family_danger_threshold_pct = 20.0_f64;
    let owner_family_critical_threshold_pct = 50.0_f64;

    let mut is_liquidity_tiny = reserve_weth_eth < min_weth_liquidity_eth;


    // --- 3) LP balances for burn, lockers, owner family ---
    // Burn addresses
    let burn_addrs: Vec<H160> = vec![
        H160::zero(), // 0x0000000000000000000000000000000000000000
        "0x000000000000000000000000000000000000dEaD".parse().unwrap(),
    ];

    // Known lockers (placeholder for now)
    // let locker_addrs: Vec<H160> = vec![
    //     // TODO: fill from config:
    //     // "0x...unicrypt".parse().unwrap(),
    //     // "0x...teamfinance".parse().unwrap(),
    // ];

    // Owner family: owner + deployer if present
    let mut owner_family_addrs: Vec<H160> = Vec::new();
    if let Some(o) = owner_opt {
        owner_family_addrs.push(o);
    }
    if let Some(d) = deployer_opt {
        if Some(d) != owner_opt {
            owner_family_addrs.push(d);
        }
    }

    let mut max_holder: Option<H160> = None;
    let mut max_balance = U256::zero();

    let mut lp_locked_raw = U256::zero();
    let mut lp_owner_family_raw = U256::zero();

    // Burn + lockers -> "locked"
    for addr in burn_addrs.iter().chain(locker_addrs.iter()) {
        let bal = pair_contract
            .balance_of(*addr)
            .call()
            .await
            .unwrap_or_else(|_| U256::zero());

        if !bal.is_zero() {
            lp_locked_raw = lp_locked_raw.saturating_add(bal);

            if bal > max_balance {
                max_balance = bal;
                max_holder = Some(*addr);
            }
        }
    }

    // Owner family balances
    for addr in owner_family_addrs.iter() {
        let bal = pair_contract
            .balance_of(*addr)
            .call()
            .await
            .unwrap_or_else(|_| U256::zero());

        if !bal.is_zero() {
            lp_owner_family_raw = lp_owner_family_raw.saturating_add(bal);

            if bal > max_balance {
                max_balance = bal;
                max_holder = Some(*addr);
            }
        }
    }

    // Convert to percentages
    let total_lp_f = u256_to_f64(total_lp_supply).max(1.0); // avoid div-by-zero

    let lp_locked_pct = (u256_to_f64(lp_locked_raw) / total_lp_f) * 100.0;
    let lp_owner_family_pct = (u256_to_f64(lp_owner_family_raw) / total_lp_f) * 100.0;

    // Who is main holder among addresses we checked?
    let main_lp_holder = max_holder;
    let main_lp_holder_is_locker = main_lp_holder
        .map(|a| locker_addrs.contains(&a) || burn_addrs.contains(&a))
        .unwrap_or(false);
    let main_lp_holder_is_owner_family = main_lp_holder
        .map(|a| owner_family_addrs.contains(&a))
        .unwrap_or(false);

    // --- 4) Derive risk level + notes ---
    let mut notes = Vec::new();
    let mut risk = LpRiskLevel::Medium;
    let mut is_lp_locked = false;
    let mut is_lp_mostly_owned_by_owner_family = false;

    if is_liquidity_tiny {
        notes.push(format!(
            "Tiny WETH liquidity: {:.4} ETH < {:.4} ETH",
            reserve_weth_eth, min_weth_liquidity_eth
        ));
        risk = LpRiskLevel::High;
    }

    if lp_locked_pct >= locked_lp_safe_threshold_pct {
        is_lp_locked = true;
        notes.push(format!(
            "LP mostly locked/burned: {:.2}% >= {:.2}%",
            lp_locked_pct, locked_lp_safe_threshold_pct
        ));
    } else {
        notes.push(format!(
            "LP not strongly locked: locked {:.2}%",
            lp_locked_pct
        ));

        // Core rug heuristic: if LP isn't locked/burned, assume the main holder can pull liquidity later.
        // We still allow it to pass, but we heavily penalize via risk level (your scoring layer can hard-fail if desired).
        if lp_locked_pct < 90.0 {
            risk = LpRiskLevel::High;
            notes.push("LP not locked/burned → liquidity can be pulled by LP holders".to_string());
        }
    }

    if lp_owner_family_pct >= owner_family_critical_threshold_pct && !is_lp_locked {
        is_lp_mostly_owned_by_owner_family = true;
        risk = LpRiskLevel::Critical;
        notes.push(format!(
            "Owner family controls {:.2}% of LP and it's not locked (Critical)",
            lp_owner_family_pct
        ));
    } else if lp_owner_family_pct >= owner_family_danger_threshold_pct && !is_lp_locked {
        is_lp_mostly_owned_by_owner_family = true;
        if !matches!(risk, LpRiskLevel::Critical) {
            risk = LpRiskLevel::High;
        }
        notes.push(format!(
            "Owner family controls {:.2}% of LP and it's not locked (High risk)",
            lp_owner_family_pct
        ));
    }

    if is_lp_locked && !is_liquidity_tiny && !matches!(risk, LpRiskLevel::Critical) {
        // If LP is mostly locked and liquidity isn't tiny, we can downgrade from High → Medium or Medium → Low
        risk = match risk {
            LpRiskLevel::High => LpRiskLevel::Medium,
            LpRiskLevel::Medium => LpRiskLevel::Low,
            other => other,
        };
    }

    Ok(LpRiskReport {
        pair_address: pair,
        lp_token_address: pair,
        reserve_token,
        reserve_weth,
        reserve_weth_eth,
        total_lp_supply,
        lp_locked_pct,
        lp_owner_family_pct,
        lp_top_n_concentration_pct: 0.0, // not computed yet
        is_lp_locked,
        is_liquidity_tiny,
        is_lp_mostly_owned_by_owner_family,
        main_lp_holder,
        main_lp_holder_is_locker,
        main_lp_holder_is_owner_family,
        lp_risk_level: risk,
        notes,
    })
}

/// Analyze a token's bytecode for trading restrictions / blacklist-style controls.
/// Returns a `Suspicion` struct with flags and a list of matched selectors.
pub async fn analyze_trading_restrictions(
    provider: Arc<Provider<Http>>,
    token: H160,
) -> Result<Suspicion> {
    // Default: no suspicions
    let mut suspicion = Suspicion {
        has_blacklist: false,
        has_whitelist: false,
        has_trading_gate: false,
        has_fee_controls: false,
        has_max_tx_wallet: false,
        selectors: Vec::new(),
    };

    // Fetch contract bytecode
    let code = provider.get_code(token, None).await?;
    let code_bytes = code.0;

    if code_bytes.is_empty() {
        // Not a contract (EOA) – nothing to analyze
        return Ok(suspicion);
    }

    // Scan for each suspicious signature's selector in the bytecode
    for pattern in SUSPICIOUS_SIG_PATTERNS.iter() {
        let selector = selector_from_sig(pattern.sig);

        // Look for selector (4 bytes) anywhere in the bytecode
        let found = code_bytes
            .windows(4)
            .any(|window| window == selector);

        if !found {
            continue;
        }

        // Mark flags based on pattern kind
        match pattern.kind {
            SuspiciousKind::Blacklist => {
                suspicion.has_blacklist = true;
            }
            SuspiciousKind::Whitelist => {
                suspicion.has_whitelist = true;
            }
            SuspiciousKind::TradingGate => {
                suspicion.has_trading_gate = true;
            }
            SuspiciousKind::FeeControl => {
                suspicion.has_fee_controls = true;
            }
            SuspiciousKind::MaxTxWallet => {
                suspicion.has_max_tx_wallet = true;
            }
        }

        // Record the matched label (for logging & debugging)
        if !suspicion.selectors.contains(&pattern.label) {
            suspicion.selectors.push(pattern.label);
        }
    }

    Ok(suspicion)
}

pub async fn analyze_supply_powers(
    provider: Arc<Provider<Http>>,
    token: H160,
) -> Result<SupplyPowersReport> {
    // 1) Fetch bytecode
    let code = provider.get_code(token, None).await?;
    let code_bytes = code.0;

    // 2) Initialize flags
    let mut has_mint = false;
    let mut has_burn = false;
    let mut has_rebase = false;
    let mut has_balance_set = false;
    let mut selectors: Vec<&'static str> = Vec::new();

    // 3) Scan for suspicious selectors
    if !code_bytes.is_empty() {
        for pattern in SUPPLY_SIG_PATTERNS.iter() {
            let selector = selector_from_sig(pattern.sig);

            let found = code_bytes
                .windows(4)
                .any(|window| window == selector);

            if !found {
                continue;
            }

            match pattern.kind {
                SupplyPowerKind::Mint => has_mint = true,
                SupplyPowerKind::Burn => has_burn = true,
                SupplyPowerKind::Rebase => has_rebase = true,
                SupplyPowerKind::BalanceSet => has_balance_set = true,
            }

            if !selectors.contains(&pattern.label) {
                selectors.push(pattern.label);
            }
        }
    }

    // 4) Read totalSupply + decimals
    let erc20 = IERC20Metadata::new(token, provider.clone());

    let total_supply_raw = erc20
        .total_supply()
        .call()
        .await
        .unwrap_or_else(|_| U256::zero());

    let decimals = erc20
        .decimals()
        .call()
        .await
        .unwrap_or(18u8);

    let raw_as_f64 = u256_to_f64(total_supply_raw);

    let scale = 10_f64.powi(decimals as i32);
    let human_supply = if scale > 0.0 {
        raw_as_f64 / scale
    } else {
        raw_as_f64
    };

    let tier = classify_supply_tier(human_supply);

    Ok(SupplyPowersReport {
        has_mint,
        has_burn,
        has_rebase,
        has_balance_set,
        total_supply_raw,
        decimals,
        human_supply,
        tier,
        selectors,
    })
}

pub async fn analyze_age(
    provider: Arc<Provider<Http>>,
    job: &ValidationJob,
) -> Result<AgeReport> {
    // Latest chain block
    let latest_block_u256 = provider.get_block_number().await?;
    let latest_block = latest_block_u256.as_u64();

    // LP “birth” block – adjust this field name if your ValidationJob uses a different one
    let lp_block = job.block_number.unwrap_or(latest_block); // fallback if missing

    let age_blocks = latest_block.saturating_sub(lp_block);

    // Rough estimate: 12s per block on Ethereum
    let age_seconds_est = age_blocks as f64 * 12.0;

    let tier = classify_age_tier(age_blocks);

    Ok(AgeReport {
        lp_block,
        latest_block,
        age_blocks,
        age_seconds_est,
        tier,
    })
}

pub async fn analyze_deployer_holdings(
    provider: Arc<Provider<Http>>,
    token: H160,
    deployer_opt: Option<H160>,
) -> Result<DeployerHoldingsReport> {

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

    // Get deployer's token balance (not LP balance)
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
    let deployer_holds_tokens = deployer_token_pct > 1.0; // More than 1%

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

    Ok(DeployerHoldingsReport {
        deployer_holds_tokens,
        deployer_token_pct,
        deployer_balance,
        total_supply,
        notes,
    })
}


fn build_tax_power_component(suspicion: &Suspicion, app: &AppCfg) -> RiskComponent {
    // let w = &app.validator.hot.weights;
    // let t = &app.validator.hot.thresholds;
    let weights = app.validator.hot.as_ref().and_then(|h| h.weights.as_ref());
    let thresholds = app.validator.hot.as_ref().and_then(|h| h.thresholds.as_ref());

    let bytecode_tax_fee_pause = weights.and_then(|w| w.bytecode_tax_fee_pause).unwrap_or(25.0) as f64;
    let high_sell_tax = weights.and_then(|w| w.high_sell_tax).unwrap_or(25.0) as f64;
    let medium_sell_tax = weights.and_then(|w| w.medium_sell_tax).unwrap_or(25.0) as f64;

    let max_tax_pct = thresholds.and_then(|w| w.max_tax_pct).unwrap_or(25.0) as f64;
    let warn_tax_pct = thresholds.and_then(|w| w.warn_tax_pct).unwrap_or(25.0) as f64;

    let mut score = 100.0_f64;
    let mut notes: Vec<String> = Vec::new();

    // No fee controls at all → best case on this axis
    if !suspicion.has_fee_controls {
        notes.push("No owner-controlled tax/fee update functions detected".to_string());
        return RiskComponent {
            name: "tax_powers",
            score,
            weight: 0.15,   // tune later
            hard_fail: false,
            notes,
        };
    }

    // Generic penalty for having fee controls
    let base_penalty = bytecode_tax_fee_pause;
    score -= base_penalty;
    notes.push(format!(
        "Owner-controlled tax/fee update functions detected (base penalty {})",
        base_penalty
    ));

    // Check selectors to see if they look explicitly like buy/sell tax knobs
    let mut has_sell_specific = false;
    let mut has_buy_specific = false;

    for label in suspicion.selectors.iter() {
        let lower = label.to_ascii_lowercase();
        if (lower.contains("sell") && lower.contains("fee"))
            || (lower.contains("sell") && lower.contains("tax"))
        {
            has_sell_specific = true;
        }
        if (lower.contains("buy") && lower.contains("fee"))
            || (lower.contains("buy") && lower.contains("tax"))
        {
            has_buy_specific = true;
        }
    }

    // Sell-side tax controls are especially dangerous for exit liquidity
    if has_sell_specific {
        let penalty = high_sell_tax;
        score -= penalty;
        notes.push(format!(
            "Explicit sell-tax/fee control detected (e.g. setSellFee / setSellTax), penalty {} (max tax threshold {}%, warn {}%)",
            penalty,
            max_tax_pct,
            warn_tax_pct,
        ));
    }

    // Buy-side controls: bad, but usually a bit less critical than sell-side
    if has_buy_specific {
        let penalty = medium_sell_tax;
        score -= penalty;
        notes.push(format!(
            "Explicit buy-tax/fee control detected (e.g. setBuyFee / setBuyTax), penalty {}",
            penalty
        ));
    }

    if score < 0.0 {
        score = 0.0;
    }
    if score > 100.0 {
        score = 100.0;
    }

    RiskComponent {
        name: "tax_powers",
        score,
        weight: 0.15,   // this axis is important but still less than sim
        hard_fail: false, // you *could* make it hard_fail if both high & unbounded later
        notes,
    }
}

fn build_lp_component(lp: &LpRiskReport, app: &AppCfg) -> RiskComponent {
    // Helper for config access
    let weights_cfg = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.weights.as_ref());

    let lp_weight = weights_cfg
        .and_then(|w| w.lp_weight)
        .unwrap_or(0.40); // LP is heavy

    let tiny_liq_penalty = weights_cfg
        .and_then(|w| w.lp_tiny_liquidity_penalty)
        .unwrap_or(40.0);

    let unlocked_penalty = weights_cfg
        .and_then(|w| w.lp_unlocked_penalty)
        .unwrap_or(20.0);

    let owner_high_thr = weights_cfg
        .and_then(|w| w.lp_owner_family_high_threshold_pct)
        .unwrap_or(40.0);

    let owner_critical_thr = weights_cfg
        .and_then(|w| w.lp_owner_family_critical_threshold_pct)
        .unwrap_or(60.0);

    let owner_high_penalty = weights_cfg
        .and_then(|w| w.lp_owner_family_high_penalty)
        .unwrap_or(40.0);

    let owner_critical_penalty = weights_cfg
        .and_then(|w| w.lp_owner_family_critical_penalty)
        .unwrap_or(70.0);

    let mut score = 100.0_f64;
    let mut hard_fail = false;
    let mut notes: Vec<String> = Vec::new();

    // Derived convenience
    let reserve_weth_eth = u256_to_f64(lp.reserve_weth) / 1e18_f64;

    // 1) Tiny liquidity → very dangerous
    if lp.is_liquidity_tiny {
        score -= tiny_liq_penalty;
        notes.push(format!(
            "Liquidity is tiny: ~{reserve_weth_eth:.4} WETH in pool (penalty {tiny_liq_penalty})."
        ));
        // Optionally hard fail extreme cases
        if reserve_weth_eth < 0.5 {
            hard_fail = true;
            notes.push("HARD FAIL: liquidity < 0.5 ETH, extreme rug risk.".to_string());
        }
    } else {
        notes.push(format!(
            "Liquidity is non-tiny: ~{reserve_weth_eth:.4} WETH in pool."
        ));
    }

    // 2) LP lock / burn status
    if lp.is_lp_locked {
        notes.push(format!(
            "LP appears locked/burned: ~{:.1}% counted as locked.",
            lp.lp_locked_pct
        ));
        // locked LP is good; no penalty
    } else {
        score -= unlocked_penalty;
        notes.push(format!(
            "LP not locked: locked_pct = {:.1}%, penalty {}.",
            lp.lp_locked_pct, unlocked_penalty
        ));
    }

    // 3) Owner family LP control
    let owner_pct = lp.lp_owner_family_pct;

    if owner_pct >= owner_critical_thr {
        // Critical owner control
        score -= owner_critical_penalty;
        notes.push(format!(
            "Owner/deployer family controls {:.1}% of LP (>= {:.1}% critical threshold). Penalty {}.",
            owner_pct, owner_critical_thr, owner_critical_penalty
        ));

        if !lp.is_lp_locked {
            hard_fail = true;
            notes.push(
                "HARD FAIL: owner family controls most LP AND it is not locked — they can rug by pulling liquidity."
                    .to_string(),
            );
        }
    } else if owner_pct >= owner_high_thr {
        // High but not critical
        score -= owner_high_penalty;
        notes.push(format!(
            "Owner/deployer family controls {:.1}% of LP (>= {:.1}% high threshold). Penalty {}.",
            owner_pct, owner_high_thr, owner_high_penalty
        ));
        if !lp.is_lp_locked {
            notes.push(
                "Warning: high owner_family LP share with no lock — elevated rug risk."
                    .to_string(),
            );
        }
    } else if owner_pct > 0.0 {
        notes.push(format!(
            "Owner/deployer family holds {:.1}% of LP but below high thresholds.",
            owner_pct
        ));
    } else {
        notes.push("No LP detected in owner/deployer family addresses.".to_string());
    }

    // 4) Main LP holder identity
    if let Some(holder) = lp.main_lp_holder {
        if lp.main_lp_holder_is_locker {
            notes.push(format!(
                "Main LP holder ({holder:?}) is a locker/burn address (good)."
            ));
        } else if lp.main_lp_holder_is_owner_family {
            notes.push(format!(
                "Main LP holder ({holder:?}) is owner/deployer family (risky)."
            ));
            // Extra nudge down
            score -= 10.0;
        } else {
            notes.push(format!(
                "Main LP holder ({holder:?}) is neither known locker nor owner family."
            ));
        }
    } else {
        notes.push("No main LP holder identified from checked addresses.".to_string());
    }

    // 5) Map lp_risk_level into an extra adjustment (optional)
    match lp.lp_risk_level {
        LpRiskLevel::Low => {
            notes.push("LP risk level classified as LOW by analyzer.".to_string());
        }
        LpRiskLevel::Medium => {
            score -= 5.0;
            notes.push("LP risk level classified as MEDIUM.".to_string());
        }
        LpRiskLevel::High => {
            score -= 15.0;
            notes.push("LP risk level classified as HIGH.".to_string());
        }
        LpRiskLevel::Critical => {
            score -= 30.0;
            notes.push("LP risk level classified as CRITICAL.".to_string());
            if !lp.is_lp_locked {
                hard_fail = true;
                notes.push(
                    "HARD FAIL: LP critical risk with no lock; treat as likely rug."
                        .to_string(),
                );
            }
        }
    }

    // Clamp score
    if score < 0.0 {
        score = 0.0;
    } else if score > 100.0 {
        score = 100.0;
    }

    RiskComponent {
        name: "lp",
        score,
        weight: lp_weight,
        hard_fail,
        notes,
    }
}


fn build_supply_powers_component(
    report: &SupplyPowersReport,
    app: &AppCfg,
) -> RiskComponent {
    // Pull weights if present; fall back to defaults if missing
    let weights = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.weights.as_ref());

    let mint_penalty = weights
        .and_then(|w| w.supply_mint_power)
        .unwrap_or(25.0) as f64;

    let burn_penalty = weights
        .and_then(|w| w.supply_burn_power)
        .unwrap_or(5.0) as f64;

    let rebase_penalty = weights
        .and_then(|w| w.supply_rebase_power)
        .unwrap_or(20.0) as f64;

    let balance_set_penalty = weights
        .and_then(|w| w.supply_balance_set_power)
        .unwrap_or(35.0) as f64;

    let high_supply_penalty = weights
        .and_then(|w| w.supply_high_supply)
        .unwrap_or(10.0) as f64;

    let very_high_supply_penalty = weights
        .and_then(|w| w.supply_very_high_supply)
        .unwrap_or(20.0) as f64;

    let insane_supply_penalty = weights
        .and_then(|w| w.supply_insane_supply)
        .unwrap_or(30.0) as f64;

    let mut score = 100.0_f64;
    let mut notes: Vec<String> = Vec::new();
    let mut hard_fail = false;

    // --- Structural powers ---

    if report.has_mint {
        score -= mint_penalty;
        notes.push(format!(
            "Mint power detected (selectors: {:?}), penalty {}",
            report.selectors, mint_penalty
        ));
    }

    if report.has_burn {
        score -= burn_penalty;
        notes.push(format!(
            "Burn functions detected, penalty {}",
            burn_penalty
        ));
    }

    if report.has_rebase {
        score -= rebase_penalty;
        notes.push(format!(
            "Rebase-style supply adjustment detected, penalty {}",
            rebase_penalty
        ));
    }

    if report.has_balance_set {
        score -= balance_set_penalty;
        notes.push(format!(
            "Direct balance setter detected (setBalance / setBalances), penalty {}",
            balance_set_penalty
        ));
    }

    // --- Supply magnitude ---

    notes.push(format!(
        "Total supply: {:.3} tokens (decimals: {}, tier: {:?})",
        report.human_supply, report.decimals, report.tier
    ));

    match report.tier {
        SupplyTier::Insane => {
            score -= insane_supply_penalty;
            notes.push(format!(
                "Insanely large supply (>= 1e15 tokens), penalty {}",
                insane_supply_penalty
            ));
        }
        SupplyTier::VeryHigh => {
            score -= very_high_supply_penalty;
            notes.push(format!(
                "Very high supply (>= 1e12 tokens), penalty {}",
                very_high_supply_penalty
            ));
        }
        SupplyTier::High => {
            score -= high_supply_penalty;
            notes.push(format!(
                "High supply (>= 1e9 tokens), penalty {}",
                high_supply_penalty
            ));
        }
        SupplyTier::Normal | SupplyTier::Small | SupplyTier::Tiny => {
            notes.push("Supply within normal/small range; no penalty".to_string());
        }
    }

    // --- Hard-fail combos (critical rug patterns) ---

    // 1) Direct balance setter + mint → “god mode” on balances and supply.
    if report.has_balance_set && report.has_mint {
        hard_fail = true;
        notes.push(
            "HARD FAIL: contract has both direct balance setter and mint power (critical rug risk)"
                .to_string(),
        );
    }

    // 2) Direct balance setter + very high/insane supply → ultra-degen.
    if report.has_balance_set
        && matches!(report.tier, SupplyTier::VeryHigh | SupplyTier::Insane)
    {
        hard_fail = true;
        notes.push(
            "HARD FAIL: direct balance setter with very high/insane total supply"
                .to_string(),
        );
    }

    // 3) (Optional) Rebase + insane supply + mint → also nasty
    if report.has_rebase && report.has_mint && matches!(report.tier, SupplyTier::Insane) {
        hard_fail = true;
        notes.push(
            "HARD FAIL: rebase + mint + insane supply (extreme supply manipulation powers)"
                .to_string(),
        );
    }

    if score < 0.0 {
        score = 0.0;
    } else if score > 100.0 {
        score = 100.0;
    }

    RiskComponent {
        name: "supply_powers",
        score,
        weight: 0.15, // tune as needed vs other components
        hard_fail,
        notes,
    }
}

fn build_age_component(report: &AgeReport, app: &AppCfg) -> RiskComponent {
    let weights = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.weights.as_ref());

    let thresholds = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.thresholds.as_ref());

    let fresh_penalty = weights
        .and_then(|w| w.age_fresh_penalty)
        .unwrap_or(30.0) as f64;

    let very_young_penalty = weights
        .and_then(|w| w.age_very_young_penalty)
        .unwrap_or(15.0) as f64;

    let young_penalty = weights
        .and_then(|w| w.age_young_penalty)
        .unwrap_or(5.0) as f64;

    let age_fresh_hard_fail_flag = thresholds
        .and_then(|w| w.age_fresh_hard_fail)
        .unwrap_or(false);

    let mut score = 100.0_f64;
    let mut notes: Vec<String> = Vec::new();
    let mut hard_fail = false;

    match report.tier {
        AgeTier::Fresh => {
            score -= fresh_penalty;
            notes.push(format!(
                "LP created very recently ({} blocks ago, ~{:.1}s), penalty {}",
                report.age_blocks, report.age_seconds_est, fresh_penalty
            ));
        }
        AgeTier::VeryYoung => {
            score -= very_young_penalty;
            notes.push(format!(
                "LP is very young ({} blocks ago, ~{:.1}s), penalty {}",
                report.age_blocks, report.age_seconds_est, very_young_penalty
            ));
        }
        AgeTier::Young => {
            score -= young_penalty;
            notes.push(format!(
                "LP is young ({} blocks ago, ~{:.1}s), small penalty {}",
                report.age_blocks, report.age_seconds_est, young_penalty
            ));
        }
        AgeTier::Mature => {
            notes.push(format!(
                "LP has been live for a while ({} blocks ago, ~{:.1}s), no age penalty",
                report.age_blocks, report.age_seconds_est
            ));
        }
    }

    if matches!(report.tier, AgeTier::Fresh) && age_fresh_hard_fail_flag {
        hard_fail = true;
        notes.push("HARD FAIL: fresh LPs disabled by config".to_string());
    }


    if score < 0.0 {
        score = 0.0;
    } else if score > 100.0 {
        score = 100.0;
    }

    RiskComponent {
        name: "age",
        score,
        weight: 0.1, // tweak as needed
        hard_fail,
        notes,
    }
}

fn build_deployer_holdings_component(
    report: &DeployerHoldingsReport,
    app: &AppCfg,
) -> RiskComponent {

    let weights = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.weights.as_ref());

    // You already have this in config:
    let deployer_high_supply = weights
        .and_then(|w| w.deployer_high_supply)
        .unwrap_or(20.0) as f64;

    let mut score = 100.0_f64;
    let mut hard_fail = false;
    let notes = report.notes.clone();

    if report.deployer_token_pct > 50.0 {
        // Critical - deployer can dump and crash price
        score -= 80.0;
        hard_fail = true;
    } else if report.deployer_token_pct > 30.0 {
        // Very high risk
        score -= 60.0;
    } else if report.deployer_token_pct > 20.0 {
        // High risk - use configured penalty
        score -= deployer_high_supply;
    } else if report.deployer_token_pct > 10.0 {
        // Medium risk
        score -= deployer_high_supply * 0.5;
    } else if report.deployer_token_pct > 5.0 {
        // Low risk - small penalty
        score -= 10.0;
    }
    // else: < 5% is acceptable, no penalty

    if score < 0.0 {
        score = 0.0;
    }
    if score > 100.0 {
        score = 100.0;
    }

    RiskComponent {
        name: "deployer_token_holdings",
        score,
        weight: 0.25, // Important for sniper bot
        hard_fail,
        notes,
    }
}


fn aggregate_risk(components: &[RiskComponent]) -> (f64, OverallRiskLevel, Vec<String>) {
    // 1) Hard-fail short-circuit
    let mut any_hard_fail = false;
    for c in components {
        if c.hard_fail {
            any_hard_fail = true;
            break;
        }
    }

    let mut all_notes: Vec<String> = Vec::new();
    for c in components {
        all_notes.extend(c.notes.clone());
    }

    if any_hard_fail {
        // If any component is fatal, we treat it as worst risk.
        return (0.0, OverallRiskLevel::High, all_notes);
    }

    // 2) Weighted average of scores
    let mut weighted_sum = 0.0_f64;
    let mut total_weight = 0.0_f64;

    for c in components {
        if c.weight > 0.0 {
            weighted_sum += c.score * c.weight;
            total_weight += c.weight;
        }
    }

    if total_weight == 0.0 {
        // Shouldn't happen if you give at least one component a weight,
        // but guard anyway.
        return (0.0, OverallRiskLevel::High, all_notes);
    }

    let raw_score = (weighted_sum / total_weight).clamp(0.0, 100.0);

    // 3) Map total_score → OverallRiskLevel
    let risk_level = if raw_score >= 80.0 {
        OverallRiskLevel::Low
    } else if raw_score >= 50.0 {
        OverallRiskLevel::Medium
    } else {
        OverallRiskLevel::High
    };

    (raw_score, risk_level, all_notes)
}

// =============== helpers ===============
pub fn to_h160(addr: alloy_primitives::Address) -> ethers::types::H160 {
    ethers::types::H160::from_slice(addr.as_slice())
}

fn storage_word_to_h160(word: H256) -> H160 {
    let bytes = word.0;
    H160::from_slice(&bytes[12..32])
}

fn h256_from_hex(s: &str) -> H256 {
    let bytes = hex::decode(s.trim_start_matches("0x"))
        .expect("invalid hex");
    H256::from_slice((&bytes).as_ref())
}

fn u256_to_f64(val: U256) -> f64 {
    // Approx conversion via decimal string; good enough for percentages
    val.to_string().parse::<f64>().unwrap_or(0.0)
}

fn selector_from_sig(sig: &str) -> [u8; 4] {
    // keccak256(sig)[0..4]
    let mut keccak = Keccak::v256();
    let mut hash = [0u8; 32];
    keccak.update(sig.as_bytes());
    keccak.finalize(&mut hash);
    [hash[0], hash[1], hash[2], hash[3]]
}

fn classify_supply_tier(human_supply: f64) -> SupplyTier {
    if human_supply >= 1.0e15 {
        SupplyTier::Insane
    } else if human_supply >= 1.0e12 {
        SupplyTier::VeryHigh
    } else if human_supply >= 1.0e9 {
        SupplyTier::High
    } else if human_supply >= 1.0e6 {
        SupplyTier::Normal
    } else if human_supply >= 1.0e3 {
        SupplyTier::Small
    } else {
        SupplyTier::Tiny
    }
}

fn classify_age_tier(age_blocks: u64) -> AgeTier {
    match age_blocks {
        0..=1 => AgeTier::Fresh,
        2..=5 => AgeTier::VeryYoung,
        6..=30 => AgeTier::Young,
        _ => AgeTier::Mature,
    }
}
