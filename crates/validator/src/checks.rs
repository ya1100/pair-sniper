use anyhow::{anyhow, Result};
use ethers::{types::{Bytes, H256}};

use ethers::providers::{Http, Provider};
use ethers::types::{Address as H160, U256};
use ethers::contract::abigen;

// use hex_literal::hex;
use std::sync::Arc;
use alloy_primitives::{hex};
use ethers::middleware::Middleware;
use sniper_config::AppCfg;
use storage_hot::{ValidationJob};
use tracing::{info};
use sniper_config::{load_routers_cfg};


abigen!(
    U2Router,
    r#"[
        function getAmountsOut(uint amountIn, address[] calldata path) external view returns (uint[] memory amounts)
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
pub struct EngineResult {
    pub decision: Decision,
    pub total_score: i32,
    pub flags: Vec<String>,
    pub liq_eth: Option<f64>,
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



pub async fn validate_job(
    provider: Arc<Provider<Http>>,
    app: &AppCfg,
    job: &ValidationJob,
) -> Result<EngineResult> {

    // Convert alloy addresses -> ethers H160 early and stay consistent
    let token_alloy = job
        .token
        .ok_or_else(|| anyhow!("ValidationJob missing token"))?;
    let token = alloy_to_h160(token_alloy);
    let pair = alloy_to_h160(job.pair);

    // thresholds from your single config (with sane defaults)
    let min_liq_eth = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.thresholds.as_ref())
        .and_then(|t| t.min_liquidity_eth)
        .unwrap_or(app.scanner.min_liquidity_eth);

    let max_price_impact_pct = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.thresholds.as_ref())
        .and_then(|t| t.max_price_impact_pct)
        .unwrap_or(15.0);

    let warn_tax_pct = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.thresholds.as_ref())
        .and_then(|t| t.warn_tax_pct)
        .unwrap_or(20.0);

    let max_tax_pct = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.thresholds.as_ref())
        .and_then(|t| t.max_tax_pct)
        .unwrap_or(30.0);

    // ------------- run hot checks in parallel -------------
    let (
        has_code,
        proxy_detected,
        (owner_kind, _multisig_like),
        (eth_reserve, _token_reserve, price_impact_pct),
        (_lp_held_by_deployer, _lp_burned_to_dead),
        (sell_ok, est_tax_pct),
        susp,
    ) = tokio::try_join!(
        get_code_check(provider.clone(), token),
        proxy_check(provider.clone(), token),
        owner_check(provider.clone(), token),
        pair_reserves_check(
            provider.clone(),
            pair,
            token,
            app.trader.buy_amount_eth
        ),
        lp_custody_check(provider.clone(), pair, job),
        sell_sim_check(provider.clone(), pair, token, app),
        suspicious_code_check(provider.clone(), token),
    )?;

    let mut flags: Vec<String> = Vec::new();

    // ------------- disqualifiers -------------
    if !has_code {
        return Ok(reject("no_code", &mut flags, None, None, None));
    }
    if proxy_detected
        && app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.disqualifiers.as_ref())
        .map(|d| d.proxy_detected)
        .unwrap_or(true)
    {
        return Ok(reject(
            "proxy_detected",
            &mut flags,
            Some(eth_reserve),
            None,
            Some(price_impact_pct),
        ));
    }
    if eth_reserve < min_liq_eth
        && app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.disqualifiers.as_ref())
        .map(|d| d.liquidity_too_low)
        .unwrap_or(true)
    {
        return Ok(reject(
            "liquidity_too_low",
            &mut flags,
            Some(eth_reserve),
            None,
            Some(price_impact_pct),
        ));
    }
    if price_impact_pct > max_price_impact_pct
        && app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.disqualifiers.as_ref())
        .map(|d| d.price_impact_too_high)
        .unwrap_or(true)
    {
        return Ok(reject(
            "price_impact_too_high",
            &mut flags,
            Some(eth_reserve),
            None,
            Some(price_impact_pct),
        ));
    }
    if !sell_ok
        && app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.disqualifiers.as_ref())
        .map(|d| d.sell_simulation_fail)
        .unwrap_or(true)
    {
        return Ok(reject(
            "sell_sim_fail",
            &mut flags,
            Some(eth_reserve),
            Some(est_tax_pct),
            None,
        ));
    }

    // ------------- scoring -------------
    let mut score: i32 = 0;
    let weights = app.validator.hot.as_ref().and_then(|h| h.weights.as_ref());
    let bonuses = app.validator.hot.as_ref().and_then(|h| h.bonuses.as_ref());

    let w_eoa = weights.and_then(|w| w.owner_present_eoa).unwrap_or(25.0) as i32;
    let w_contract = weights.and_then(|w| w.owner_present_contract).unwrap_or(10.0) as i32;
    let bonus_owner_renounced = bonuses.and_then(|b| b.owner_renounced).unwrap_or(-30.0) as i32;

    match owner_kind {
        OwnerKind::Zero => {
            score += bonus_owner_renounced;
            flags.push("owner_renounced".into());
        }
        OwnerKind::Eoa => {
            score += w_eoa;
            flags.push("owner_eoa".into());
        }
        OwnerKind::Contract => {
            score += w_contract;
            flags.push("owner_contract".into());
        }
        OwnerKind::Unknown => {
            // Neutral: no score change. Still useful to see in logs.
            flags.push("owner_unknown".into());
        }
    }

    if est_tax_pct > max_tax_pct {
        score += weights.and_then(|w| w.high_sell_tax).unwrap_or(30.0) as i32;
        flags.push("high_tax".into());
    } else if est_tax_pct > warn_tax_pct {
        score += weights.and_then(|w| w.medium_sell_tax).unwrap_or(15.0) as i32;
        flags.push("medium_tax".into());
    }

    if price_impact_pct <= 5.0 {
        let healthy_bonus = bonuses.and_then(|b| b.healthy_liquidity).unwrap_or(-10.0) as i32;
        score += healthy_bonus;
        flags.push("healthy_liquidity".into());
    }

    if eth_reserve < 2.0 {
        score += 12;
        flags.push("liquidity_low_soft".into());
    }

    // let susp = suspicious_code_check(provider.clone(), token).await?;
    if susp.has_blacklist { flags.push("has_blacklist".into()); score += 25; }
    if susp.has_whitelist { flags.push("has_whitelist".into()); score += 20; }
    if susp.has_trading_gate { flags.push("has_trading_gate".into()); score += 20; }
    if susp.has_fee_controls { flags.push("has_fee_controls".into()); score += 10; }
    if susp.has_max_tx_wallet { flags.push("has_max_tx_or_wallet".into()); score += 10; }

    // Optionally: hard fail if any are present
    // if susp.has_blacklist || susp.has_whitelist { return Ok(reject("black/white_list_controls", &mut flags, Some(eth_reserve), Some(est_tax_pct), Some(price_impact_pct))); }


    // ------------- decision -------------
    let dec_conf = app.validator.hot.as_ref().and_then(|h| h.decisions.as_ref());
    let full_buy_max = dec_conf
        .and_then(|d| d.max_score_for_full_buy)
        .unwrap_or(39.0) as i32;
    let probe_buy_max = dec_conf
        .and_then(|d| d.max_score_for_probe_buy)
        .unwrap_or(59.0) as i32;
    let reject_min = dec_conf
        .and_then(|d| d.reject_score)
        .unwrap_or(60.0) as i32;

    let decision = if score >= reject_min {
        Decision::Reject {
            reason: "score_reject".into(),
        }
    } else if score <= full_buy_max {
        Decision::FullBuy
    } else if score <= probe_buy_max {
        Decision::ProbeBuy
    } else {
        Decision::Reject {
            reason: "score_reject_band".into(),
        }
    };

    Ok(EngineResult {
        decision,
        total_score: score,
        flags,
        liq_eth: Some(eth_reserve),
        est_tax_pct: Some(est_tax_pct),
        price_impact_pct: Some(price_impact_pct),
    })
}

// =============== Checks ===============

pub async fn get_code_check(provider: Arc<Provider<Http>>, token: H160) -> Result<bool> {
    let code = provider.get_code(token, None).await?;
    let code_len = code.0.len();
    let has_code = code_len > 500;
    info!(
        ?token,
        code_len,
        has_code,
        "hot:get_code_check"
    );
    Ok(has_code)
}

/// EIP-1967 impl & beacon slots
pub async fn proxy_check(provider: Arc<Provider<Http>>, token: H160) -> Result<bool> {
    let impl_slot = H256::from_slice(&hex!(
        "360894A13BA1A3210667C828492DB98DCA3E2076CC3735A920A3CA505D382BBC"
    ));
    let beacon_slot = H256::from_slice(&hex!(
        "A3F0AD74E5423AEBFD80D3EF4346578335A9A72AEAEE59FF6CB3582B35133D50"
    ));

    let impl_val = provider.get_storage_at(token, impl_slot, None).await?;
    let beacon_val = provider.get_storage_at(token, beacon_slot, None).await?;
    let proxy_detected = impl_val != H256::zero() || beacon_val != H256::zero();

    info!(
        ?token,
        impl_nonzero = (impl_val != H256::zero()),
        beacon_nonzero = (beacon_val != H256::zero()),
        proxy_detected,
        "hot:proxy_check"
    );

    Ok(proxy_detected)
}


/// Use owner(); classify zero/eoa/contract.
/// IMPORTANT: provider.call() expects a TypedTransaction, not TransactionRequest.
pub async fn owner_check(
    provider: Arc<Provider<Http>>,
    token: H160,
) -> Result<(OwnerKind, bool)> {
    let data = Bytes::from_static(&[0x8d, 0xa5, 0xcb, 0x5b]); // owner()

    let tx = ethers::types::TransactionRequest::new().to(token).data(data);
    let typed: ethers::types::transaction::eip2718::TypedTransaction = tx.into();

    match provider.call(&typed, None).await {
        Ok(raw) if raw.0.len() >= 32 => {
            let addr = H160::from_slice(&raw.0[12..32]);
            if addr == H160::zero() {
                info!(?token, owner=?addr, owner_kind=?OwnerKind::Zero, "hot:owner_check");
                return Ok((OwnerKind::Zero, false));
            }
            let code = provider.get_code(addr, None).await?;
            let kind = if code.0.is_empty() { OwnerKind::Eoa } else { OwnerKind::Contract };
            info!(?token, owner=?addr, owner_kind=?kind, owner_is_contract = !code.0.is_empty(), "hot:owner_check");
            Ok((kind, false))
        }
        _ => {
            info!(?token, "hot:owner_check: no owner() or decode failed; treating as Unknown");
            Ok((OwnerKind::Unknown, false))
        }
    }
}


// ---- Minimal UniswapV2 pair ABI ----
abigen!(
    UniswapV2Pair,
    r#"[
        function token0() external view returns (address)
        function token1() external view returns (address)
        function getReserves() external view returns (uint112 reserve0, uint112 reserve1, uint32 blockTimestampLast)
        function totalSupply() external view returns (uint256)
    ]"#
);

/// Returns (eth_reserve, token_reserve, price_impact_pct_for_intended_buy)
pub async fn pair_reserves_check(
    provider: Arc<Provider<Http>>,
    pair: H160,
    token: H160,
    intended_buy_eth: f64,
) -> Result<(f64, f64, f32)> {
    let client: Arc<Provider<Http>> = provider.clone();
    let pairc: UniswapV2Pair<Provider<Http>> = UniswapV2Pair::new(pair, client);

    let (r0, r1, _) = pairc.get_reserves().call().await?;
    let t0: H160 = pairc.token_0().call().await?;
    let t1: H160 = pairc.token_1().call().await?;

    let (eth_reserve_u256, token_reserve_u256, side) = if t0 == token {
        (U256::from(r1), U256::from(r0), "token0_is_base")
    } else if t1 == token {
        (U256::from(r0), U256::from(r1), "token1_is_base")
    } else {
        info!(?pair, ?t0, ?t1, ?token, "hot:pair_reserves_check: token not in pair");
        return Ok((0.0, 0.0, 100.0));
    };

    let eth_reserve = u256_to_f64_eth(eth_reserve_u256);
    let token_reserve = u256_to_f64_raw(token_reserve_u256);

    let price_impact_pct = if eth_reserve > 0.0 {
        let x = eth_reserve;
        let dx = intended_buy_eth.max(0.0);
        let price_before = token_reserve / x;
        let new_x = x + dx;
        let new_price = token_reserve / new_x;
        (((price_before - new_price) / price_before) * 100.0).max(0.0) as f32
    } else { 100.0 };

    info!(
        ?pair, ?t0, ?t1,
        reserves0 = %r0, reserves1 = %r1,
        side,
        eth_reserve,
        token_reserve,
        price_impact_pct,
        intended_buy_eth,
        "hot:pair_reserves_check"
    );

    Ok((eth_reserve, token_reserve, price_impact_pct))
}


/// LP custody (stub for now).
pub async fn lp_custody_check(
    _provider: Arc<Provider<Http>>,
    pair: H160,
    _job: &ValidationJob,
) -> Result<(bool, bool)> {
    let held_by_deployer = false;
    let burned_to_dead = false;
    info!(?pair, held_by_deployer, burned_to_dead, "hot:lp_custody_check (stub)");
    Ok((held_by_deployer, burned_to_dead))
}


/// Sell simulation (stub for now).
// pub async fn sell_sim_check(
//     _provider: Arc<Provider<Http>>,
//     pair: H160,
//     _token: H160,
//     _app: &AppCfg,
// ) -> Result<(bool, f32)> {
//     let ok = true;
//     let est_tax_pct = 0.0;
//     info!(?pair, sell_ok=ok, est_tax_pct, "hot:sell_sim_check (stub)");
//     Ok((ok, est_tax_pct))
// }

pub async fn sell_sim_check(
    provider: Arc<Provider<Http>>,
    pair: H160,
    token: H160,
    app: &sniper_config::AppCfg,
) -> Result<(bool, f32)> {
    // Collect candidate routers from allowlist (try all of them).
    let routers: Vec<H160> = app
        .validator
        .hot
        .as_ref()
        .and_then(|h| h.allowlist_routers.as_ref())
        .map(|v| {
            v.iter()
                .filter_map(|s| s.parse::<H160>().ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let routers_cfg = load_routers_cfg("configs/eth/routers.mainnet.yaml")?;
    // let routers_cfg = load_routers_cfg("configs/eth/routers.sepolia.yaml")?;

    let weth = routers_cfg
        .weth
        .parse::<H160>()
        .ok();

    // If we don't have any router or WETH in config yet, return "unknown but not blocked"
    if routers.is_empty() || weth.is_none() {
        info!(?pair, ?token, sell_ok=true, est_tax_pct=0.0, reason="no_router_or_weth", "hot:sell_sim_check");
        return Ok((true, 0.0));
    }
    let weth = weth.unwrap();

    // Use a tiny token amount for the quote.
    let amount_in = U256::from_dec_str("1000000000000000").unwrap_or(U256::from(1_000_000u64));
    let path = vec![token, weth];

    // Try each allowlisted router (some may be V3; our ABI is V2).
    for r in routers.iter() {
        let rc: U2Router<Provider<Http>> = U2Router::new(*r, provider.clone());
        match rc.get_amounts_out(amount_in, path.clone()).call().await {
            Ok(v) if v.len() >= 2 && v[1] > U256::zero() => {
                // Any router that returns a non-zero quote is enough to consider sell path OK
                let out_amount = v[1];
                info!(
                    ?pair, ?token, ?r, 
                    amount_in=%amount_in, 
                    out_amount=%out_amount,
                    sell_ok=true, 
                    est_tax_pct=0.0, 
                    "hot:sell_sim_check"
                );
                return Ok((true, 0.0));
            }
            _ => {
                // Try next router
            }
        }
    }

    // All attempts failed or returned zero out
    info!(
        ?pair, ?token, 
        routers_tried=routers.len(),
        sell_ok=false, 
        est_tax_pct=0.0, 
        reason="all_routers_failed",
        "hot:sell_sim_check"
    );
    Ok((false, 0.0))
}

pub async fn suspicious_code_check(
    provider: Arc<Provider<Http>>,
    token: H160,
) -> Result<Suspicion> {
    let code = provider.get_code(token, None).await?.0; // runtime bytecode
    let s = hex::encode(&code);

    // Common 4-byte selectors (all lowercase hex without 0x)
    // blacklist/whitelist
    const SEL_BLACKLIST_SET: &[&str] = &["8f4ffcb1", "c5cf02b1", "e01efe8e"]; // blacklist(address,bool), setBlacklist, addBlacklist
    const SEL_WHITELIST_SET: &[&str] = &["8b8f8ddf", "7ef3c0ba"];            // whitelist(address,bool), addWhitelist
    // trading gates
    const SEL_TRADING: &[&str]       = &["5c19a95c", "0ace38d1", "c9567bf9"]; // setTrading(bool), openTrading(), setSwapEnabled(bool)
    // fee/tax controls
    const SEL_FEES: &[&str]          = &["d5abeb01", "f2fde38b", "715018a6", "2fbebd38"]; // setTax(uint256), transferOwnership(address), renounceOwnership(), setFees(uint256)
    // max tx / wallet limits
    const SEL_LIMITS: &[&str]        = &["b5931f7c", "8a8c523c"];             // setMaxTxAmount(uint256), setMaxWallet(uint256)

    let mut hit = Vec::new();
    let mut has_blacklist = false;
    let mut has_whitelist = false;
    let mut has_trading_gate = false;
    let mut has_fee_controls = false;
    let mut has_max_tx_wallet = false;

    for sig in SEL_BLACKLIST_SET {
        if s.contains(sig) { hit.push(*sig); has_blacklist = true; }
    }
    for sig in SEL_WHITELIST_SET {
        if s.contains(sig) { hit.push(*sig); has_whitelist = true; }
    }
    for sig in SEL_TRADING {
        if s.contains(sig) { hit.push(*sig); has_trading_gate = true; }
    }
    for sig in SEL_FEES {
        if s.contains(sig) { hit.push(*sig); has_fee_controls = true; }
    }
    for sig in SEL_LIMITS {
        if s.contains(sig) { hit.push(*sig); has_max_tx_wallet = true; }
    }

    // All attempts failed or returned zero out
    info!(
        has_blacklist=has_blacklist,
        has_whitelist=has_whitelist,
        has_trading_gate=has_trading_gate,
        has_fee_controls=has_fee_controls,
        has_max_tx_wallet=has_max_tx_wallet,
        selectors=hit.join(","),
        "hot:suspicious_code_check"
    );

    Ok(Suspicion {
        has_blacklist,
        has_whitelist,
        has_trading_gate,
        has_fee_controls,
        has_max_tx_wallet,
        selectors: hit,
    })
}

fn reject(
    reason: &str,
    flags: &mut Vec<String>,
    liq_eth: Option<f64>,
    est_tax_pct: Option<f32>,
    price_impact_pct: Option<f32>,
) -> EngineResult {
    flags.push(reason.to_string());
    EngineResult {
        decision: Decision::Reject {
            reason: reason.to_string(),
        },
        total_score: 0,
        flags: flags.clone(),
        liq_eth,
        est_tax_pct,
        price_impact_pct,
    }
}

// =============== helpers ===============

fn alloy_to_h160(a: alloy_primitives::Address) -> H160 {
    H160::from_slice(a.as_slice())
}
fn u256_to_f64_eth(v: U256) -> f64 {
    v.to_string().parse::<f64>().unwrap_or(0.0) / 1e18_f64
}
fn u256_to_f64_raw(v: U256) -> f64 {
    v.to_string().parse::<f64>().unwrap_or(0.0)
}