use anyhow::Result;
use ethers::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use sniper_config::ValidationRules;
pub mod advanced;
mod worker;

pub use worker::start_worker as start_validator_worker;

abigen!(
    ERC20,
    r#"[
        function symbol() view returns (string)
        function name() view returns (string)
        function decimals() view returns (uint8)
        function totalSupply() view returns (uint256)
    ]"#,
);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Erc20Info {
    pub symbol: Option<String>,
    pub name: Option<String>,
    pub decimals: Option<u8>,
    pub total_supply: Option<U256>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReport {
    pub ok: bool,
    pub reason: Option<String>,
    pub info: Erc20Info,
}

#[derive(Clone, Debug)]
pub struct RuleSet {
    pub require_symbol: bool,
    pub require_name: bool,
    pub decimals_min: u8,
    pub decimals_max: u8,
    pub supply_min: Option<U256>,
    pub supply_max: Option<U256>,
    pub deny: Vec<Address>,
    pub allow: Vec<Address>,
}

pub async fn fetch_erc20_info(http_url: &str, token: Address) -> Result<Erc20Info> {
    let provider = Provider::<Http>::try_from(http_url)?
        .interval(std::time::Duration::from_millis(50));

    // ERC20 expects something that implements `Middleware`; Arc<Provider<_>> is fine.
    let provider = Arc::new(provider);
    let erc = ERC20::new(token, provider);

    let symbol = erc.symbol().call().await.ok();
    let name = erc.name().call().await.ok();
    let decimals = erc.decimals().call().await.ok();
    let total_supply = erc.total_supply().call().await.ok();

    Ok(Erc20Info { symbol, name, decimals, total_supply })
}

/// Parse strings like "1e6", "1_000_000" or plain integers into U256.
/// Returns None if parsing fails.
fn parse_u256_lossy(s: &str) -> Option<U256> {
    let t = s.replace('_', "");
    if let Some((a, b)) = t.split_once('e').or_else(|| t.split_once('E')) {
        let base = a.parse::<u128>().ok()?;
        let exp  = b.parse::<u32>().ok()?;
        // FIX: remove erroneous `.into()`; multiplication already yields U256
        return Some(U256::from(base) * U256::from(10u128).pow(exp.into()));
    }
    t.parse::<u128>().ok().map(U256::from)
}

pub fn rules_from_cfg(cfg: &ValidationRules) -> RuleSet {
    let supply_min = parse_u256_lossy(&cfg.supply_min);
    let supply_max = parse_u256_lossy(&cfg.supply_max);
    let parse_addr = |s: &String| s.parse::<Address>().ok();
    RuleSet {
        require_symbol: cfg.require_symbol,
        require_name: cfg.require_name,
        decimals_min: cfg.decimals_min,
        decimals_max: cfg.decimals_max,
        supply_min,
        supply_max,
        deny: cfg.deny_tokens.iter().filter_map(parse_addr).collect(),
        allow: cfg.allow_tokens.iter().filter_map(parse_addr).collect(),
    }
}

pub fn evaluate(token: Address, info: &Erc20Info, rules: &RuleSet) -> ValidationReport {
    // Allow/deny lists
    if rules.deny.contains(&token) {
        return ValidationReport { ok: false, reason: Some("denylist".into()), info: info.clone() };
    }
    if rules.allow.contains(&token) {
        return ValidationReport { ok: true, reason: None, info: info.clone() };
    }

    // symbol/name presence
    if rules.require_symbol && info.symbol.as_deref().unwrap_or("").is_empty() {
        return ValidationReport { ok: false, reason: Some("missing symbol".into()), info: info.clone() };
    }
    if rules.require_name && info.name.as_deref().unwrap_or("").is_empty() {
        return ValidationReport { ok: false, reason: Some("missing name".into()), info: info.clone() };
    }

    // decimals range
    if let Some(d) = info.decimals {
        if d < rules.decimals_min || d > rules.decimals_max {
            return ValidationReport { ok: false, reason: Some("decimals out of range".into()), info: info.clone() };
        }
    } else {
        return ValidationReport { ok: false, reason: Some("missing decimals".into()), info: info.clone() };
    }

    // totalSupply range
    if let Some(sup) = info.total_supply {
        if let Some(min) = rules.supply_min {
            if sup < min {
                return ValidationReport { ok: false, reason: Some("supply < min".into()), info: info.clone() };
            }
        }
        if let Some(max) = rules.supply_max {
            if sup > max {
                return ValidationReport { ok: false, reason: Some("supply > max".into()), info: info.clone() };
            }
        }
    } else {
        return ValidationReport { ok: false, reason: Some("missing totalSupply".into()), info: info.clone() };
    }

    ValidationReport { ok: true, reason: None, info: info.clone() }
}




// pub async fn quick_validate_http(
//     http_url: &str,
//     token: Address,
//     timeout_ms: u64
// ) -> Result<ValidationReport> {
//     let provider = Provider::<Http>::try_from(http_url)?
//         .interval(std::time::Duration::from_millis(50));
//
//     let provider = Arc::new(provider);
//     let erc = ERC20::new(token, provider);
//
//     let timeout_duration = std::time::Duration::from_millis(timeout_ms);
//
//     let sym = tokio::time::timeout(timeout_duration, erc.symbol().call()).await.ok().and_then(|r| r.ok());
//     let dec = tokio::time::timeout(timeout_duration, erc.decimals().call()).await.ok().and_then(|r| r.ok());
//     let sup = tokio::time::timeout(timeout_duration, erc.total_supply().call()).await.ok().and_then(|r| r.ok());
//     let name = tokio::time::timeout(timeout_duration, erc.name().call()).await.ok().and_then(|r| r.ok());
//
//     let valid_decimals = dec.map(|d| d <= 18).unwrap_or(false);
//     let reasonable_supply = sup.map(|s| s > U256::zero() && s < U256::from(1e15 as u64)).unwrap_or(false);
//
//     let ok = sym.is_some() && dec.is_some() && sup.is_some() && valid_decimals && reasonable_supply;
//
//     let reason = if !ok {
//         if sym.is_none() { Some("missing symbol()".into()) }
//         else if dec.is_none() { Some("missing decimals()".into()) }
//         else if sup.is_none() { Some("missing totalSupply()".into()) }
//         else if !valid_decimals { Some("invalid decimals (>18)".into()) }
//         else if !reasonable_supply { Some("unreasonable total supply".into()) }
//         else { Some("unknown validation failure".into()) }
//     } else {
//         None
//     };
//
//     Ok(ValidationReport {
//         ok,
//         symbol: sym,
//         name,
//         decimals: dec,
//         total_supply: sup,
//         reason,
//     })
// }
