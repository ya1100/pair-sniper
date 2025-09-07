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
    pub validator: ValidatorCfg,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WatcherCfg {
    pub candidate_ttl_secs: u64,
    pub gc_interval_secs: u64,
    pub armed_ttl_secs: u64,
    pub seeder_scan_every_secs: u64,
    pub seeder_backfill_blocks: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidatorCfg {
    pub enabled: bool,
    pub timeout_ms: u64,
    pub concurrency: usize,
    pub mode: ValidationMode,
    pub basic: BasicCfg,
    pub advanced: AdvancedCfg,
}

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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniV2 {
    pub factory: String, // keep as string; ethers can parse 0x addr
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