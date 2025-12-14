
//! Shared types for hot validation tiers

use ethers::types::U256;

// ============================================================================
// DECISION TYPES (independent of checks.rs)
// ============================================================================

#[derive(Clone, Debug)]
pub enum Decision {
    Reject { reason: String },
    ProbeBuy,  // Risky but worth a small bet
    FullBuy,   // High confidence, full position
}

#[derive(Clone, Debug)]
pub struct EngineResult {
    pub decision: Decision,
    pub total_score: i32,
    pub risk_level: OverallRiskLevel,
    pub risk_notes: Vec<String>,
    pub flags: Vec<String>,
    pub liq_eth: Option<f64>,
    pub liq_eth_usd: Option<f64>,
    pub est_tax_pct: Option<f32>,
    pub price_impact_pct: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverallRiskLevel {
    Low,     // >= 75 score
    Medium,  // >= 50 score
    High,    // < 50 score
}

// ============================================================================
// TIER 1 TYPES (critical pre-flight checks)
// ============================================================================

/// Deployer token holdings analysis
#[derive(Clone, Debug)]
pub struct DeployerHoldingsReport {
    pub deployer_holds_tokens: bool,
    pub deployer_token_pct: f64,      // % of supply held by deployer
    pub deployer_balance: U256,
    pub total_supply: U256,
    pub notes: Vec<String>,
}

/// Critical bytecode pattern detection
#[derive(Clone, Debug)]
pub struct CriticalBytecodeReport {
    pub has_pause: bool,              // Can freeze trading
    pub has_set_balance: bool,        // God mode
    pub found_patterns: Vec<String>,
}

/// Token/LP age analysis
#[derive(Clone, Debug)]
pub struct AgeReport {
    pub lp_block: u64,                // Block when LP was created
    pub latest_block: u64,            // Current chain block
    pub age_blocks: u64,              // Difference
    pub age_seconds_est: f64,         // Estimated age in seconds
    pub tier: AgeTier,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgeTier {
    Fresh,      // <= max_age_blocks (configurable, default 25)
    TooOld,     // > max_age_blocks (rejected in Tier 1)
}

// ============================================================================
// TIER 2 TYPES (risk scoring)
// ============================================================================

/// Result from Tier 2 risk analysis
#[derive(Clone, Debug)]
pub struct Tier2Result {
    pub passed: bool,
    pub rejection_reason: Option<String>,
    pub lp_risk: LpRiskReport,
    pub trading_restrictions: TradingRestrictionsReport,
    pub tax_controls: TaxControlReport,
    pub supply_powers: SupplyPowersReport,
    pub risk_score: i32,              // Weighted aggregate score (0-100)
    pub flags: Vec<String>,
}

/// LP safety analysis (liquidity depth, lock status, holder concentration)
#[derive(Clone, Debug)]
pub struct LpRiskReport {
    pub pair_address: ethers::types::H160,
    pub lp_token_address: ethers::types::H160,
    pub reserve_token: ethers::types::U256,
    pub reserve_weth: ethers::types::U256,
    pub total_lp_supply: ethers::types::U256,
    pub reserve_weth_eth: f64,        // Human-readable WETH amount

    pub lp_locked_pct: f64,           // % of LP tokens locked
    pub lp_owner_family_pct: f64,     // % held by owner/deployer

    pub is_lp_locked: bool,
    pub is_liquidity_tiny: bool,      // Below minimum threshold
    pub is_lp_mostly_owned_by_owner_family: bool,

    pub main_lp_holder: Option<ethers::types::H160>,
    pub main_lp_holder_is_locker: bool,

    pub lp_risk_level: LpRiskLevel,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LpRiskLevel {
    Low,       // Locked or well-distributed
    Medium,    // Unlocked, >50% owner-held
    High,      // Unlocked, >80% owner-held
    Critical,  // Below minimum liquidity (hard-fail)
}

/// Trading restrictions detected in bytecode
#[derive(Clone, Debug)]
pub struct TradingRestrictionsReport {
    pub has_blacklist: bool,          // Can block specific addresses
    pub has_whitelist: bool,          // Can whitelist addresses
    pub has_trading_gate: bool,       // Can pause/unpause trading
    pub has_max_tx_wallet: bool,      // Has max transaction/wallet limits
    pub detected_functions: Vec<String>,
    pub risk_level: RestrictionRiskLevel,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestrictionRiskLevel {
    None,      // No restrictions
    Low,       // Only max tx/wallet
    Medium,    // Blacklist OR trading gate
    High,      // Blacklist AND trading gate
}

/// Tax/fee control analysis
#[derive(Clone, Debug)]
pub struct TaxControlReport {
    pub has_fee_controls: bool,
    pub has_buy_fee_control: bool,
    pub has_sell_fee_control: bool,
    pub detected_functions: Vec<String>,
    pub risk_level: TaxRiskLevel,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaxRiskLevel {
    None,      // No fee control
    Low,       // Minimal fee control
    Medium,    // Partial fee control
    High,      // Full control over buy + sell fees
}

/// Supply manipulation powers
#[derive(Clone, Debug)]
pub struct SupplyPowersReport {
    pub has_mint: bool,               // Can mint new tokens
    pub has_burn: bool,               // Can burn tokens
    pub has_rebase: bool,             // Can change balances
    pub has_balance_set: bool,        // God mode (should be Tier 1)
    pub total_supply_raw: ethers::types::U256,
    pub decimals: u8,
    pub human_supply: f64,            // Human-readable supply
    pub tier: SupplyTier,
    pub detected_functions: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupplyTier {
    Tiny,      // < 1K
    Small,     // < 1M
    Normal,    // < 1B
    High,      // < 1T
    VeryHigh,  // < 1Q
    Insane,    // >= 1Q
}

/// Risk component for scoring (matches checks.rs pattern)
#[derive(Clone, Debug)]
pub struct RiskComponent {
    pub name: &'static str,
    pub score: f64,                   // 0-100 (100 = safest)
    pub weight: f64,                  // Importance weight
    pub hard_fail: bool,              // Bypass scoring, reject immediately
    pub notes: Vec<String>,
}


// ============================================================================
// TIER 3 TYPES (secondary/bonus analysis)
// ============================================================================

/// Result from Tier 3 secondary analysis
#[derive(Clone, Debug)]
pub struct Tier3Result {
    pub lp_holders: LpHolderReport,
    pub owner_info: OwnerReport,
    pub proxy_info: ProxyReport,
    pub router_check: RouterCheckReport,
    pub bonus_score: i32,              // Negative = bonus, positive = penalty
    pub flags: Vec<String>,
}

/// LP holder distribution analysis
#[derive(Clone, Debug)]
pub struct LpHolderReport {
    pub total_lp_supply: ethers::types::U256,
    pub deployer_lp_balance: ethers::types::U256,
    pub deployer_lp_pct: f64,
    pub locked_lp_balance: ethers::types::U256,
    pub locked_lp_pct: f64,
    pub burned_lp_balance: ethers::types::U256,
    pub burned_lp_pct: f64,
    pub is_lp_locked: bool,
    pub is_lp_burned: bool,
    pub deployer_owns_lp: bool,
    pub top_holders: Vec<LpHolder>,
    pub risk_level: LpHolderRiskLevel,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct LpHolder {
    pub address: ethers::types::H160,
    pub name: String,
    pub balance: ethers::types::U256,
    pub percentage: f64,
    pub is_locker: bool,
    pub is_burn: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LpHolderRiskLevel {
    VeryLow,    // LP burned (best case)
    Low,        // LP locked or well-distributed
    Medium,     // Deployer owns 20-50%
    High,       // Deployer owns 50-80%
    Critical,   // Deployer owns >80%
}

/// Owner identification and classification
#[derive(Clone, Debug)]
pub struct OwnerReport {
    pub owner: Option<ethers::types::H160>,
    pub admin: Option<ethers::types::H160>,
    pub owner_kind: OwnerKind,
    pub is_renounced: bool,
    pub is_contract: bool,
    pub is_eoa: bool,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerKind {
    Zero,       // Renounced
    Eoa,        // Externally owned account
    Contract,   // Contract (could be multisig or malicious)
    Unknown,    // Could not determine
}

/// Proxy detection (EIP-1967)
#[derive(Clone, Debug)]
pub struct ProxyReport {
    pub is_proxy: bool,
    pub implementation: Option<ethers::types::H160>,
    pub admin: Option<ethers::types::H160>,
    pub notes: Vec<String>,
}

/// Router allowlist verification
#[derive(Clone, Debug)]
pub struct RouterCheckReport {
    pub router: ethers::types::H160,
    pub is_allowed: bool,
    pub notes: Vec<String>,
}

// ... existing code ...