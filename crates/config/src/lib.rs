use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppCfg {
    pub chain_id: u64,
    pub ws: String,
    pub http: String,
    pub api: ApiCfg,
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