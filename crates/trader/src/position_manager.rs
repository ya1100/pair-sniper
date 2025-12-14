
use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use tracing::{debug, info, warn};
use tokio::sync::{Semaphore, Mutex};
use futures_util::stream::{FuturesUnordered, StreamExt};

use alloy_primitives::Address as AlloyAddress;
use alloy_primitives::U256 as AU256;
use ethers::{
    prelude::*,
    types::U256 as EU256,
    utils::parse_ether,
};

use storage_hot::{HotStore, SellJob, PairSource};
use sniper_state::{SharedState, HotPosition};

/// Config for position monitoring
#[derive(Clone, Debug)]
pub struct PositionManagerCfg {
    /// Read-only RPC for quotes.
    pub http_read: String,
    /// Poll every N milliseconds.
    pub poll_interval_ms: u64,
    /// Max positions evaluated concurrently per tick.
    pub max_concurrency: usize,
    /// Size of ETH used for quote (small, e.g., 0.001).
    pub quote_eth: f64,

    // Sell triggers (config-driven)
    /// Take-profit threshold (e.g., 0.10 = +10%)
    pub tp_pct: f64,
    /// Max hold time in seconds (e.g., 120 = 2 minutes)
    pub max_hold_time_secs: u64,
}

/// Router addresses - simplified struct that matches what we need
#[derive(Clone, Debug)]
pub struct RoutersCfg {
    pub weth: AlloyAddress,
    pub uniswap_v2_router02: AlloyAddress,
}

#[derive(Clone)]
pub struct Deps {
    pub chain_id: u64,
    pub hot: Arc<HotStore>,
    pub routers: RoutersCfg,
}

// Uniswap V2: only what we need for pricing
abigen!(
    IUniswapV2Router02,
    r#"[
      {
        "inputs":[
          {"internalType":"uint256","name":"amountIn","type":"uint256"},
          {"internalType":"address[]","name":"path","type":"address[]"}
        ],
        "name":"getAmountsOut",
        "outputs":[{"internalType":"uint256[]","name":"amounts","type":"uint256[]"}],
        "stateMutability":"view",
        "type":"function"
      }
    ]"#
);

#[derive(Default, Clone)]
struct RuntimeState {
    /// True if we already enqueued a sell for this token (avoid duplicates)
    signaled: bool,
}

pub struct PositionManager {
    cfg: PositionManagerCfg,
    deps: Deps,
    state: SharedState,
    // Use shared state to persist decisions across tasks and ticks
    rt: Arc<Mutex<HashMap<AlloyAddress, RuntimeState>>>,
}

impl PositionManager {
    pub fn new(cfg: PositionManagerCfg, deps: Deps, state: SharedState) -> Self {
        Self {
            cfg,
            deps,
            state,
            rt: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn run(self) -> Result<()> {
        // Fix 1: Properly parse URL
        let url: url::Url = self.cfg.http_read.parse()
            .with_context(|| format!("invalid URL: {}", self.cfg.http_read))?;

        let provider = Provider::<Http>::new(
            ethers::providers::Http::new(url)
        ).interval(Duration::from_millis(250));

        let client = std::sync::Arc::new(provider);

        let router = IUniswapV2Router02::new(
            to_h160(self.deps.routers.uniswap_v2_router02),
            client.clone(),
        );

        let quote_wei = parse_ether(self.cfg.quote_eth)
            .with_context(|| format!("parse quote_eth={}", self.cfg.quote_eth))?;

        let semaphore = Arc::new(Semaphore::new(self.cfg.max_concurrency));
        let poll = Duration::from_millis(self.cfg.poll_interval_ms);

        info!(
            http=%self.cfg.http_read,
            poll_ms=self.cfg.poll_interval_ms,
            max_concurrency=self.cfg.max_concurrency,
            quote_eth=self.cfg.quote_eth,
            tp_pct=self.cfg.tp_pct,
            max_hold_secs=self.cfg.max_hold_time_secs,
            "position-manager: started"
        );

        loop {
            // Read open positions from memory (not DB!)
            let positions = self.state.list_open_positions();

            if positions.is_empty() {
                debug!("position-manager: no open positions");
                tokio::time::sleep(poll).await;
                continue;
            }

            info!(count=positions.len(), "position-manager: evaluating open positions");

            // Capture only what we need per iteration
            let rt = Arc::clone(&self.rt);
            let routers = self.deps.routers.clone();
            let hot = Arc::clone(&self.deps.hot);
            let chain_id = self.deps.chain_id;
            let tp_pct = self.cfg.tp_pct;
            let max_hold_ms = (self.cfg.max_hold_time_secs * 1000) as i128;
            let router_cloned = router.clone();
            let quote_wei_val = quote_wei;
            let sem = Arc::clone(&semaphore);

            let mut futs = FuturesUnordered::new();

            for pos in positions {
                let rt = Arc::clone(&rt);
                let routers = routers.clone();
                let hot = Arc::clone(&hot);
                let router_local = router_cloned.clone();
                let sem = Arc::clone(&sem);
                let quote_wei = quote_wei_val;

                futs.push(async move {
                    let _permit = sem.acquire_owned().await.expect("semaphore");
                    if let Err(e) = evaluate_position(
                        rt,
                        &router_local,
                        routers,
                        hot,
                        chain_id,
                        quote_wei,
                        tp_pct,
                        max_hold_ms,
                        pos,
                    ).await {
                        warn!(error=%e, "position-manager: evaluation error");
                    }
                });
            }

            while futs.next().await.is_some() {}

            tokio::time::sleep(poll).await;
        }
    }
}

/// Evaluate a single position for sell triggers
async fn evaluate_position(
    rt: Arc<Mutex<HashMap<AlloyAddress, RuntimeState>>>,
    router: &IUniswapV2Router02<Provider<Http>>,
    routers: RoutersCfg,
    hot: Arc<HotStore>,
    chain_id: u64,
    _quote_wei: EU256,  // We'll ignore this now
    tp_pct: f64,
    max_hold_ms: i128,
    pos: HotPosition,
) -> Result<()> {
    // Skip if we've already signaled for this token
    {
        let mut guard = rt.lock().await;
        let entry = guard.entry(pos.token).or_default();
        if entry.signaled {
            return Ok(());
        }
    }

    let now_ms = now_ms_i128();
    let age_ms = now_ms - pos.buy_ts_ms;
    let age_secs = age_ms / 1000;

    // ═══════════════════════════════════════════════════════════
    // TRIGGER 1: Time-based exit (max hold time reached)
    // ═══════════════════════════════════════════════════════════
    if age_ms >= max_hold_ms {
        info!(
            token=?pos.token,
            age_secs=age_secs,
            max_hold_secs=(max_hold_ms / 1000),
            "position-manager: MAX HOLD TIME reached → enqueue sell"
        );

        enqueue_sell(rt, hot, chain_id, pos, "time_exit", None).await?;
        return Ok(());
    }

    // ═══════════════════════════════════════════════════════════
    // TRIGGER 2: Profit-based exit (TP% reached)
    // ═══════════════════════════════════════════════════════════

    // Get actual token balance to sell
    let token_balance = match pos.buy_tokens_out {
        Some(bal) => au256_to_eu256(bal),
        None => {
            warn!(token=?pos.token, "position-manager: no token balance recorded");
            return Ok(());
        }
    };

    if token_balance.is_zero() {
        warn!(token=?pos.token, "position-manager: zero token balance");
        return Ok(());
    }

    // CORRECT: Quote selling THE ACTUAL token balance
    let path = vec![to_h160(pos.token), to_h160(routers.weth)];
    let amounts = match router.get_amounts_out(token_balance, path).call().await {
        Ok(a) if a.len() >= 2 => a,
        Ok(_) => {
            warn!(token=?pos.token, "getAmountsOut returned short array");
            return Ok(());
        }
        Err(e) => {
            warn!(error=%e, token=?pos.token, "getAmountsOut failed");
            return Ok(());
        }
    };

    let eth_out = *amounts.last().unwrap();

    if eth_out.is_zero() {
        warn!(token=?pos.token, "zero ETH quote (no liquidity?)");
        return Ok(());
    }

    // Calculate actual P&L
    let entry_cost_eth = au256_to_eth(pos.buy_eth_in);
    let current_value_eth = u256_to_f64(eth_out) / 1e18;  // Convert wei to ETH

    // Calculate P&L %
    let pnl_pct = if entry_cost_eth > 0.0 {
        (current_value_eth - entry_cost_eth) / entry_cost_eth
    } else {
        0.0
    };

    debug!(
        token=?pos.token,
        age_secs=age_secs,
        pnl=fmt_pct(pnl_pct),
        entry_eth=format!("{:.6}", entry_cost_eth),
        current_eth=format!("{:.6}", current_value_eth),
        token_balance=?token_balance,
        "position-manager: monitoring"
    );

    if pnl_pct >= tp_pct {
        info!(
            token=?pos.token,
            pair=?pos.pair,
            pnl=fmt_pct(pnl_pct),
            tp_target=fmt_pct(tp_pct),
            age_secs=age_secs,
            entry_eth=format!("{:.6}", entry_cost_eth),
            current_eth=format!("{:.6}", current_value_eth),
            "position-manager: TAKE-PROFIT hit → enqueue sell"
        );

        enqueue_sell(rt, hot, chain_id, pos, "tp_hit", Some(pnl_pct)).await?;
        return Ok(());
    }

    Ok(())
}

/// Enqueue a sell job and mark as signaled
async fn enqueue_sell(
    rt: Arc<Mutex<HashMap<AlloyAddress, RuntimeState>>>,
    hot: Arc<HotStore>,
    chain_id: u64,
    pos: HotPosition,
    reason: &str,
    pnl_pct: Option<f64>,
) -> Result<()> {

    let token_amount = pos.buy_tokens_out
        .or_else(|| {
            // Fallback: if buy_tokens_out is not set, we can't sell
            // This should be set during buy, but as a safety measure log it
            warn!(
                token=?pos.token,
                "enqueue_sell: buy_tokens_out is None, cannot determine sell amount"
            );
            None
        });

    let job = SellJob {
        ts_ms: now_ms_i128(),
        pair: pos.pair,
        token: pos.token,
        entry_tx: Some(format!("{:?}", pos.buy_tx)),
        entry_amount_token_wei: token_amount.map(|v| v.to_string()),  // FIX: Use actual token amount
        plan: Some(reason.to_string()),
        tp_pct: pnl_pct,
        sl_pct: None,
        source: PairSource::Manual,
        retry_count: 0,
        last_error: None
    };


    if let Err(e) = hot.enqueue_sell_job(chain_id, &job) {
        warn!(error=%e, token=?pos.token, "position-manager: enqueue_sell_job failed");
        return Err(e);
    }

    // Mark as signaled to avoid duplicate sells
    let mut guard = rt.lock().await;
    if let Some(state) = guard.get_mut(&pos.token) {
        state.signaled = true;
    } else {
        let mut new_state = RuntimeState::default();
        new_state.signaled = true;
        guard.insert(pos.token, new_state);
    }

    info!(
        token=?pos.token,
        reason=reason,
        pnl=pnl_pct.map(|p| fmt_pct(p)),
        amount=token_amount.map(|v| v.to_string()).as_deref().unwrap_or("unknown"),
        "position-manager: sell job enqueued"
    );

    Ok(())
}

// ═══════════════════════════════════════════════════════════
// Helpers
// ═══════════════════════════════════════════════════════════

fn to_h160(a: AlloyAddress) -> H160 {
    H160::from_slice(a.as_slice())
}

fn now_ms_i128() -> i128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i128
}

/// Convert Alloy U256 to ETH (f64)
fn au256_to_eth(wei: AU256) -> f64 {
    // Convert Alloy U256 to string, then parse
    let wei_str = wei.to_string();
    let wei_u128: u128 = wei_str.parse().unwrap_or(0);
    (wei_u128 as f64) / 1e18
}

/// Convert Alloy U256 to f64 (for token amounts)
// fn au256_to_f64(v: AU256) -> f64 {
//     let s = v.to_string();
//     let base = 1_000_000_000_000_000_000u128; // 1e18
//     let val: u128 = s.parse().unwrap_or(0);
//     let hi = (val / base) as f64;
//     let lo = (val % base) as f64 / 1e18;
//     hi + lo
// }

/// Convert ethers U256 to f64
fn u256_to_f64(v: EU256) -> f64 {
    let base = EU256::from(1_000_000_000_000_000_000u128);
    let hi = (v / base).as_u128() as f64;
    let lo = (v % base).as_u128() as f64 / 1e18;
    hi + lo
}

/// Divide two U256 and return f64 result
// fn u256_div_to_f64(num: EU256, den: EU256) -> f64 {
//     if den.is_zero() {
//         return 0.0;
//     }
//     // Scale numerator by 1e18 for precision
//     let scale = EU256::from(1_000_000_000_000_000_000u128);
//     let q = num.saturating_mul(scale) / den;
//     u256_to_f64(q)
// }

/// Format percentage for logging
fn fmt_pct(p: f64) -> String {
    format!("{:+.2}%", p * 100.0)
}

// Helper to convert Alloy U256 to Ethers U256
fn au256_to_eu256(au: AU256) -> EU256 {
    let bytes = au.to_be_bytes::<32>();
    EU256::from_big_endian(&bytes)
}


/// Convenience entrypoint
pub async fn start_position_manager(
    cfg: PositionManagerCfg,
    deps: Deps,
    state: SharedState,
) -> Result<()> {
    PositionManager::new(cfg, deps, state).run().await
}