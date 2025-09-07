// crates/validator/src/advanced.rs (you can keep it in lib.rs if you prefer)
use anyhow::{Context, Result};
use ethers::types::Address;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct HpToken { pub name: Option<String>, pub symbol: Option<String>, pub decimals: Option<u8>, pub address: Option<String> }

#[derive(Debug, Deserialize)]
pub struct HpSummary { pub risk: Option<String>, pub riskLevel: Option<u32> }

#[derive(Debug, Deserialize)]
pub struct HpHoneypotResult { pub isHoneypot: Option<bool>, pub honeypotReason: Option<String> }

#[derive(Debug, Deserialize)]
pub struct HpResponse {
    pub token: Option<HpToken>,
    pub withToken: Option<HpToken>,
    pub summary: Option<HpSummary>,
    pub simulationSuccess: Option<bool>,
    pub honeypotResult: Option<HpHoneypotResult>,
    // ... (you can add fields later as you need them)
}

#[derive(Debug)]
pub struct HpReport {
    pub ok: bool,
    pub reason: Option<String>,
    pub risk_level: Option<u32>,
    pub is_honeypot: Option<bool>,
    pub simulation_success: Option<bool>,
}

pub async fn check_with_honeypot_api(
    client: &reqwest::Client,
    base_url: &str,        // e.g. https://api.honeypot.is/v2/IsHoneypot
    chain_id: Option<u64>, // Some(1) for Ethereum, etc.
    token: Address,
    pair: Option<Address>,
    simulate_liquidity: bool,
    force_simulate: bool,
) -> Result<HpReport> {
    let mut req = client
        .get(base_url)
        .query(&[("address", format!("{token:?}"))]); // ethers::types::Address Debug shows 0x…; you can use to_string() if you prefer

    if let Some(cid) = chain_id {
        req = req.query(&[("chainID", cid.to_string())]);
    }
    if let Some(p) = pair {
        req = req.query(&[("pair", format!("{p:?}"))]);
    }
    if simulate_liquidity { req = req.query(&[("simulateLiquidity", "true")]); }
    if force_simulate { req = req.query(&[("forceSimulateLiquidity", "true")]); }

    // NOTE: docs say API key not required right now. :contentReference[oaicite:2]{index=2}
    let res = req.send().await.context("honeypot api send")?;
    // 429/5xx => treat as soft failure
    if !res.status().is_success() {
        return Ok(HpReport { ok: false, reason: Some(format!("http {}", res.status())), risk_level: None, is_honeypot: None, simulation_success: None });
    }

    let body: HpResponse = res.json().await.context("honeypot api decode")?;
    let risk = body.summary.and_then(|s| s.riskLevel);
    let honeypot = body.honeypotResult.and_then(|h| h.isHoneypot);
    let sim_ok = body.simulationSuccess;

    Ok(HpReport {
        ok: true, // “call succeeded”; not the validation decision
        reason: None,
        risk_level: risk,
        is_honeypot: honeypot,
        simulation_success: sim_ok,
    })
}

pub fn decide_honeypot_ok(report: &HpReport, rules: &sniper_config::AdvancedRules) -> (bool, Option<String>) {
    // Hard fail if explicitly flagged honeypot
    if report.is_honeypot == Some(true) {
        return (false, Some("honeypot".into()));
    }
    // Optional: require successful simulation
    if rules.require_simulation_success && report.simulation_success == Some(false) {
        return (false, Some("simulation_failed".into()));
    }
    // Risk score threshold
    if let Some(risk) = report.risk_level {
        if risk > rules.score_max {
            return (false, Some(format!("riskLevel>{}", rules.score_max)));
        }
    }
    (true, None)
}