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
pub struct ApiCfg {
    pub bind: String,
}

pub fn load_chain_cfg(path: &str) -> Result<AppCfg> {
    let s = fs::read_to_string(path)?;
    let cfg: AppCfg = serde_yaml::from_str(&s)?;
    Ok(cfg)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoutersCfg {
    pub uniswap_v2: UniV2,
    pub uniswap_v3: UniV2,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UniV2 {
    pub factory: String, // keep as string; ethers can parse 0x addr
}

pub fn load_routers_cfg(path: &str) -> Result<RoutersCfg> {
    let s = fs::read_to_string(path)
        .with_context(|| format!("reading routers config {}", path))?;
    let cfg: RoutersCfg = serde_yaml::from_str(&s)
        .with_context(|| "parsing YAML into RoutersCfg")?;
    Ok(cfg)
}