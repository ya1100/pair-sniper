use anyhow::{Context, Result};
use ethers::types::Address;
use serde::Deserialize;
use tracing::{debug, info};


#[derive(Debug, Deserialize)]
pub struct HpToken {
    #[serde(default)] pub name:    Option<String>,
    #[serde(default)] pub symbol:  Option<String>,
    #[serde(default)] pub decimals: Option<u8>,
    #[serde(default)] pub address: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct HpSummary {
    #[serde(default)] pub risk:       Option<String>,
    #[serde(default, rename = "riskLevel")]
    pub risk_level: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct HpHoneypotResult {
    #[serde(default, rename = "isHoneypot")]
    pub is_honeypot: Option<bool>,
    #[serde(default, rename = "honeypotReason")]
    pub honeypot_reason: Option<String>,
}

// The "pair" object in v2/IsHoneypot
#[derive(Debug, Deserialize)]
pub struct HpPairShell {
    #[serde(default)] pub pair: Option<HpPairInner>,
    #[serde(default, rename = "chainId")] pub chain_id: Option<String>,
    #[serde(default, rename = "reserves0")] pub reserves0: Option<String>,
    #[serde(default, rename = "reserves1")] pub reserves1: Option<String>,
    #[serde(default)] pub liquidity: Option<f64>,          // often already an ETH number
    #[serde(default)] pub router:    Option<String>,
    #[serde(default, rename = "createdAtTimestamp")]
    pub created_at_timestamp: Option<String>,
    #[serde(default, rename = "creationTxHash")]
    pub creation_tx_hash: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct HpPairInner {
    #[serde(default)] pub name:    Option<String>,
    #[serde(default)] pub address: Option<String>,
    #[serde(default)] pub token0:  Option<String>,
    #[serde(default)] pub token1:  Option<String>,
    #[serde(default, rename = "type")]
    pub dex_type: Option<String>,
}

// ---------- top level ----------
#[derive(Debug, Deserialize)]
pub struct HpResponse {
    #[serde(default)] pub token:       Option<HpToken>,
    #[serde(default, rename = "withToken")]
    pub with_token: Option<HpToken>,
    #[serde(default)] pub summary:     Option<HpSummary>,
    #[serde(default, rename = "simulationSuccess")]
    pub simulation_success: Option<bool>,
    #[serde(default, rename = "honeypotResult")]
    pub honeypot_result: Option<HpHoneypotResult>,
    #[serde(default)] pub pair:        Option<HpPairShell>,
    #[serde(default, rename = "pairAddress")]
    pub pair_address: Option<String>,
}


#[derive(Debug)]
pub struct HpReport {
    pub ok: bool,
    pub reason: Option<String>,
    pub risk_level: Option<u32>,
    pub is_honeypot: Option<bool>,
    pub simulation_success: Option<bool>,
    pub has_liquidity: bool,
    pub liquidity_eth: Option<f64>,
    pub liquidity_usd: Option<f64>,
}


fn nonzero_decimal_str(s: &str) -> bool {
    // treat "0", "0.0", "", etc. as zero
    s.parse::<f64>().map(|v| v > 0.0).unwrap_or(false)
}

// lossy: reserves (wei) string -> ETH f64 (OK for logging/thresholds)
fn wei_to_eth(s: &str) -> Option<f64> {
    let wei = s.parse::<f64>().ok()?;
    if wei < 0.0 || wei > 1e24 { // Reject negative or impossibly large values
        return None;
    }
    Some(wei / 1e18_f64)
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
    let mut req = client.get(base_url).query(&[("address", format!("{token:?}"))]);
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
        query_params.push(("simulateLiquidity", "true".into()));
    }
    if force_simulate {
        req = req.query(&[("forceSimulateLiquidity", "true")]);
        query_params.push(("forceSimulateLiquidity", "true".into()));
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
            simulation_success: None,
            has_liquidity: false,
            liquidity_eth: None,
            liquidity_usd: None,
        });
    }

    let body_txt = res.text().await.context("reading response body")?;
    debug!(?token, response_body = %body_txt, "received honeypot API response");
    let body: HpResponse = serde_json::from_str(&body_txt).context("honeypot api decode")?;

    let risk      = body.summary.as_ref().and_then(|s| s.risk_level);
    let honeypot  = body.honeypot_result.as_ref().and_then(|h| h.is_honeypot);
    let sim_ok    = body.simulation_success;

    // ---- derive liquidity from the nested `pair` object ----
    let (has_liquidity, liquidity_eth, liquidity_usd) = if let Some(ps) = &body.pair {
        // USD field (straight from API)
        let liq_usd = ps.liquidity.filter(|v| *v > 0.0);

        // Consider there to be liquidity if either USD > 0 OR reserves are non-zero
        let reserves_nonzero =
            ps.reserves0.as_deref().map(nonzero_decimal_str).unwrap_or(false) ||
                ps.reserves1.as_deref().map(nonzero_decimal_str).unwrap_or(false);

        let has = liq_usd.is_some() || reserves_nonzero;

        // Prefer ETH inferred from WETH-side reserves1
        let liq_eth = ps.reserves1
            .as_deref()
            .and_then(wei_to_eth);

        (has, liq_eth, liq_usd)
    } else {
        (false, None, None)
    };

    info!(
    token=?token, risk=?risk, honeypot=?honeypot, sim_ok=?sim_ok,
    has_liquidity,
    liquidity_eth=?liquidity_eth,  // ETH
    liquidity_usd=?liquidity_usd,  // USD
    "honeypot API response parsed");

    Ok(HpReport {
        ok: true,
        reason: None,
        risk_level: risk,
        is_honeypot: honeypot,
        simulation_success: sim_ok,
        has_liquidity,
        liquidity_eth,
        liquidity_usd,
    })

}

pub fn decide_honeypot_ok(report: &HpReport, rules: &sniper_config::AdvancedRules) -> (bool, Option<String>) {
    if report.is_honeypot == Some(true)        { return (false, Some("honeypot".into())); }
    if rules.require_simulation_success && report.simulation_success == Some(false) {
        return (false, Some("simulation_failed".into()));
    }
    if let Some(r) = report.risk_level {
        if r > rules.score_max { return (false, Some(format!("risk_level>{}", rules.score_max))); }
    }
    (true, None)
}

