use anyhow::{Context, Result};
use ethers::types::Address;
use serde::Deserialize;
use tracing::{debug, info};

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
    base_url: &str,
    chain_id: Option<u64>,
    token: Address,
    pair: Option<Address>,
    simulate_liquidity: bool,
    force_simulate: bool,
) -> Result<HpReport> {
    let mut req = client
        .get(base_url)
        .query(&[("address", format!("{token:?}"))]);

    // Build query parameters for logging
    let mut query_params = vec![("address", format!("{token:?}"))];

    if let Some(cid) = chain_id {
        req = req.query(&[("chainID", cid.to_string())]);
        query_params.push(("chainID", cid.to_string()));
    }
    if let Some(p) = pair {
        req = req.query(&[("pair", format!("{p:?}"))]);
        query_params.push(("pair", format!("{p:?}")));
    }
    if simulate_liquidity {
        req = req.query(&[("simulateLiquidity", "true")]);
        query_params.push(("simulateLiquidity", "true".to_string()));
    }
    if force_simulate {
        req = req.query(&[("forceSimulateLiquidity", "true")]);
        query_params.push(("forceSimulateLiquidity", "true".to_string()));
    }

    debug!(?token, base_url, ?query_params, "sending honeypot API request");

    let res = req.send().await.context("honeypot api send")?;

    if !res.status().is_success() {
        let status = res.status();
        let error_text = res.text().await.unwrap_or_default();
        debug!(?token, %status, error_text, "honeypot API HTTP error");
        return Ok(HpReport {
            ok: false,
            reason: Some(format!("http {}", status)),
            risk_level: None,
            is_honeypot: None,
            simulation_success: None
        });
    }

    let response_text = res.text().await.context("reading response body")?;
    debug!(?token, response_body = %response_text, "received honeypot API response");

    let body: HpResponse = serde_json::from_str(&response_text)
        .context("honeypot api decode")?;

    let risk = body.summary.as_ref().and_then(|s| s.riskLevel);
    let honeypot = body.honeypotResult.as_ref().and_then(|h| h.isHoneypot);
    let sim_ok = body.simulationSuccess;

    info!(?token, ?risk, ?honeypot, ?sim_ok, "honeypot API response parsed");

    Ok(HpReport {
        ok: true, // "call succeeded"; not the validation decision
        reason: None,
        risk_level: risk,
        is_honeypot: honeypot,
        simulation_success: sim_ok,
    })
}

pub fn decide_honeypot_ok(report: &HpReport, rules: &sniper_config::AdvancedRules) -> (bool, Option<String>) {
    debug!(?report, ?rules, "evaluating honeypot report against rules");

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