use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppCfg {
    pub chain_id: u64,
    pub ws: String,
    pub http: String,
    pub api: ApiCfg,
    pub watcher: WatcherCfg,
    pub scanner: ScannerCfg,
    pub validator: ValidatorCfg,
    pub mempool: MempoolCfg,
    pub sniper: SniperCfg,
    pub rechecker: Option<RecheckerCfg>,
    pub trader: TraderCfg,
    pub position_manager: PositionManagerCfg,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WatcherCfg {
    pub enabled: bool,
    pub candidate_ttl_secs: u64,
    pub gc_interval_secs: u64,
    pub armed_ttl_secs: u64,
    pub seeder_scan_every_secs: u64,
    pub seeder_backfill_blocks: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScannerCfg {
    pub enabled: bool,
    pub confirmations: u64,         // e.g., 2
    pub swap_window_blocks: u64,    // 0 = same block
    pub min_liquidity_eth: f64,     // e.g., 0.5
    pub concurrency_checks: usize,  // e.g., 6
    pub timeout_ms_check: u64,      // e.g., 300
    pub log_http: String,           // RPC for getLogs
    pub read_http: String,          // RPC for state reads
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PositionManagerCfg {
    pub enabled: bool,
    pub http_read: String,
    pub poll_interval_ms: u64,
    pub max_concurrency: usize,
    pub quote_eth: f64,
    pub tp_pct: f64,
    pub max_hold_time_secs: u64,
}

// #[derive(Clone, Debug, Serialize, Deserialize)]
// pub struct ValidatorCfg {
//     pub enabled: bool,
//     pub timeout_ms: u64,
//     pub concurrency: usize,
//     pub mode: ValidationMode,
//     pub basic: BasicCfg,
//     pub advanced: AdvancedCfg,
// }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecheckerCfg {
    pub enabled: bool,
    pub source: String,               // "honeypot" | "onchain" | "hybrid"
    pub interval_ms: u64,
    pub max_parallel: usize,
    pub min_liquidity_usd: Option<f64>,
    pub backoff_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MempoolCfg {
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SniperCfg {
    pub enabled: bool,
    pub simulate_only: bool,
    pub max_parallel: usize,
    pub buy: BuyCfg,
    // pub gas: GasCfg,
}

// in your app (pair-daemon-eth) when spawning the worker:
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TraderCfg {
    pub http_send: String,
    pub private_key_env: String,   // e.g. "SNIPER_PRIVKEY"
    pub slippage_bps: u16,         // e.g. 300 = 3%
    pub buy_amount_eth: f64,       // default amount
    pub deadline_secs: u64,        // e.g. 30
    pub max_retries: u8,           // 0..=3
    pub amount_eth_per_trade: f64,
    pub gas_reserve_eth: f64,
    pub whitelist_enabled: bool,
    pub whitelisted_tokens: Vec<String>,
    pub gas: GasCfg,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GasCfg {
    pub strategy: String,
    pub max_base_fee_gwei: f64,
    pub priority_fee_gwei: f64,
    pub base_fee_multiplier: f64,
    pub gas_limit: u64,
    pub gas_limit_buffer_pct: f64,
}

// #[derive(Clone, Debug, Serialize, Deserialize)]
// pub struct GasCfg {
//     pub strategy: String,
//     pub max_base_fee_gwei: f64,
//     pub priority_fee_gwei: f64,
//     pub base_fee_multiplier: f64,
//     pub gas_limit: u64,
//     pub gas_limit_buffer_pct: f64,
// }

// #[derive(Clone)]
// pub struct RoutersCfg {
//     pub weth: alloy_primitives::Address,
//     pub uniswap_v2_router02: alloy_primitives::Address,
// }


#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ValidationMode { All, Any }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BasicCfg {
    pub enabled: bool,
    pub rules: ValidationRules,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AdvancedCfg {
    pub enabled: bool,
    pub api: String,
    pub chain_id: Option<u64>,
    pub simulate_liquidity: bool,
    pub force_simulate: bool,
    pub pair: Option<String>,
    pub rules: AdvancedRules,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AdvancedRules {
    pub score_max: u32,
    pub require_simulation_success: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidationRules {
    pub require_symbol: bool,
    pub require_name: bool,
    pub decimals_min: u8,
    pub decimals_max: u8,
    pub supply_min: String,
    pub supply_max: String,
    pub deny_tokens: Vec<String>,
    pub allow_tokens: Vec<String>,
}

// in sniper_config
// in sniper_config
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidatorHotThresholds {
    pub min_liquidity_eth: Option<f64>,
    pub max_price_impact_pct: Option<f32>,
    pub max_tax_pct: Option<f32>,
    pub warn_tax_pct: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidatorHotDisqualifiers{
    pub proxy_detected: bool,
    pub lp_owned_by_deployer: bool,
    pub sell_simulation_fail: bool,
    pub liquidity_too_low: bool,
    pub price_impact_too_high: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidatorHotWeights{
    pub owner_present_eoa: Option<f32>,
    pub owner_present_contract: Option<f32>,
    pub bytecode_tax_fee_pause: Option<f32>,
    pub router_not_allowlisted: Option<f32>,
    pub high_sell_tax: Option<f32>,
    pub medium_sell_tax: Option<f32>,
    pub max_tx_or_wallet: Option<f32>,
    pub deployer_high_supply: Option<f32>,
}


#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidatorHotBonuses{
    pub owner_renounced: Option<f32>,
    pub lp_burned_dead: Option<f32>,
    pub multisig_owner: Option<f32>,
    pub healthy_liquidity: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidatorHotDecisions{
    pub max_score_for_full_buy: Option<f32>,
    pub max_score_for_probe_buy: Option<f32>,
    pub reject_score: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidatorHotProbeBuy{
    pub enabled: bool,
    pub size_eth: Option<f32>,
    pub auto_sell_check: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidatorHotCfg {
    pub disqualifiers: Option<ValidatorHotDisqualifiers>,
    pub thresholds: Option<ValidatorHotThresholds>,
    pub weights: Option<ValidatorHotWeights>,
    pub bonuses: Option<ValidatorHotBonuses>,
    pub decisions: Option<ValidatorHotDecisions>,
    pub probe_buy: Option<ValidatorHotProbeBuy>,
    pub allowlist_routers: Option<Vec<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidatorCfg {
    pub enabled: bool,
    pub timeout_ms: u64,
    pub concurrency: usize,
    pub mode: ValidationMode,
    pub hot: Option<ValidatorHotCfg>,   // <-- add this
}


#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuyCfg {
    pub weth_in_wei: String,
    pub slippage_bps: u16,
    pub deadline_secs: u64,
}

// #[derive(Clone, Debug, Serialize, Deserialize)]
// pub struct GasCfg {
//     pub max_fee_gwei: u64,
//     pub priority_fee_gwei: u64,
// }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiCfg {
    pub bind: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FactoryCfg {
    pub factory: String,
}

pub fn load_chain_cfg(path: &str) -> Result<AppCfg> {
    let s = fs::read_to_string(path)?;
    let cfg: AppCfg = serde_yaml::from_str(&s)?;
    Ok(cfg)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoutersCfg {
    pub uniswap_v2: UniV2,
    pub uniswap_v3: UniV3,
    pub weth: String,
    pub routers: Routers,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniV2 {
    pub factory: String, // keep as string; ethers can parse 0x addr
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Routers {
    pub uniswap_v2_router02: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniV3 {
    pub factory: String, // keep as string; ethers can parse 0x addr
}

pub fn load_routers_cfg(path: &str) -> Result<RoutersCfg> {
    let s = fs::read_to_string(path)
        .with_context(|| format!("reading routers config {}", path))?;
    let cfg: RoutersCfg = serde_yaml::from_str(&s)
        .with_context(|| "parsing YAML into RoutersCfg")?;
    Ok(cfg)
}