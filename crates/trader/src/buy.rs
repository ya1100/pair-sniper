use std::{sync::Arc, time::{SystemTime, UNIX_EPOCH}};
use anyhow::{Context, Result};
use tracing::{info, warn, error};
use alloy_primitives::{Uint, B256};
use ethers::types::{H256, U256 as EU256};
use alloy_primitives::Address as AlloyAddress;
use ethers::{
    prelude::*,
    utils::parse_ether,
};

use crate::{TraderCfg, RoutersCfg, TraderDeps};
use crate::gas::{GasOptimizer, GasParams};
use storage_hot::{HotStore};
use sniper_state::SharedState;
use notification::{BuyInfo, TradeEvent};


// --- Uniswap V2 ABI: just what we need ---
abigen!(
    IUniswapV2Router02,
    r#"[
      {
        "type": "function",
        "name": "getAmountsOut",
        "stateMutability": "view",
        "inputs": [
          { "name": "amountIn", "type": "uint256" },
          { "name": "path", "type": "address[]" }
        ],
        "outputs": [
          { "name": "amounts", "type": "uint256[]" }
        ]
      },
      {
        "type": "function",
        "name": "swapExactETHForTokensSupportingFeeOnTransferTokens",
        "stateMutability": "payable",
        "inputs": [
          { "name": "amountOutMin", "type": "uint256" },
          { "name": "path", "type": "address[]" },
          { "name": "to", "type": "address" },
          { "name": "deadline", "type": "uint256" }
        ],
        "outputs": []
      }
    ]"#
);

abigen!(
    IERC20,
    r#"[
      { "type":"function","name":"balanceOf","stateMutability":"view","inputs":[{"name":"a","type":"address"}], "outputs":[{"name":"","type":"uint256"}] }
    ]"#
);


fn alloy_to_h160(a: AlloyAddress) -> H160 {
    H160::from_slice(a.as_slice())
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn now_ms_i128() -> i128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i128
}

/// Decide target buy percent of wallet based on risk level from Honeypot.is validation.
/// Returns `None` to skip trading.
///
/// Risk-based allocation strategy:
/// - Risk 0: 10% (lowest risk)
/// - Risk 1-19: 8% (low risk)
/// - Risk 20-59: 6% (medium risk)
/// - Risk 60-79: 4% (high risk)
/// - Risk 80-89: 1% (very high risk)
/// - Risk 90-100: skip (honeypot territory)
/// - Risk >100 or None: skip (too risky)
/// - Honeypot detected: skip
/// - Simulation failed (if required): skip
///
/// Never allocate more than 10% of wallet balance.
fn decide_buy_pct(
    risk_score: Option<i32>,
    is_honeypot: Option<bool>,
    simulation_success: Option<bool>,
    require_simulation: bool,
) -> Option<f64> {
    // Hard rejects
    if is_honeypot == Some(true) {
        return None;
    }
    if require_simulation && simulation_success == Some(false) {
        return None;
    }

    // Risk-based allocation (lower score = better token)
    match risk_score {
        Some(score) if score <= -50 => Some(0.30),  // 15% - excellent (owner renounced + LP burned, etc.)
        Some(score) if score <= -20 => Some(0.20),  // 10% - very good (strong positive signals)
        Some(score) if score <= 0 => Some(0.07),    // 7% - good (slight bonuses or neutral)
        Some(score) if score <= 20 => Some(0.10),   // 5% - acceptable (FullBuy max threshold)
        Some(score) if score <= 40 => Some(0.03),   // 3% - caution (ProbeBuy threshold)
        Some(score) if score <= 60 => Some(0.02),   // 2% - high risk (still tradeable but risky)
        Some(score) if score <= 80 => Some(0.01),   // 1% - very high risk (speculative only)
        Some(_) => None,                             // skip - score > 80 (way above reject threshold)
        None => None,                          // skip - no score (honeypot detected)
    }
}


/// Decide buy amount in ETH based on risk, liquidity, and wallet balance
///
/// Strategy:
/// 1. Calculate base allocation from risk score percentage
/// 2. Adjust for liquidity to avoid excessive slippage
/// 3. Apply safety caps (20% of total balance, minimum trade size)
/// 4. Respect job-specific overrides if provided
fn decide_buy_amount(
    risk_score: Option<i32>,
    is_honeypot: Option<bool>,
    simulation_success: Option<bool>,
    require_simulation: bool,
    liquidity_eth: Option<f64>,
    spendable_eth: f64,
) -> Option<f64> {
    // Get base percentage from risk score
    let base_pct = decide_buy_pct(risk_score, is_honeypot, simulation_success, require_simulation)?;

    let mut buy_amount = spendable_eth * base_pct;

    // Adjust for liquidity to prevent excessive price impact
    if let Some(liq) = liquidity_eth {
        if liq < 0.5 {
            // Tiny liquidity: absolute minimum (avoid entirely unless very confident)
            buy_amount = buy_amount.min(0.001);
        } else if liq < 1.0 {
            // Very low liquidity: cap at 5% of liquidity
            buy_amount = buy_amount.min(liq * 0.05);
        } else if liq < 3.0 {
            // Low liquidity: cap at 10% of liquidity
            buy_amount = buy_amount.min(liq * 0.20);
        } else if liq < 10.0 {
            // Medium liquidity: cap at 15% of liquidity
            buy_amount = buy_amount.min(liq * 0.25);
        }
        // For liquidity >= 10 ETH, use full calculated percentage
    }

    // Final amount should be reasonable
    if buy_amount <= 0.0 {
        return None;
    }

    Some(buy_amount)
}


/// Convert wei -> ETH as f64 (for sizing/logging only).
fn wei_to_eth(wei: EU256) -> f64 {
    let base = 1_000_000_000_000_000_000u128;
    let hi = (wei / EU256::from(base)).as_u128() as f64;
    let lo = (wei % EU256::from(base)).as_u128() as f64 / base as f64;
    hi + lo
}

/// Convert ethers U256 to alloy U256
fn ethers_u256_to_alloy(ethers_u256: EU256) -> Uint<256, 4> {
    let mut bytes = [0u8; 32];
    ethers_u256.to_big_endian(&mut bytes);
    Uint::<256, 4>::from_be_bytes(bytes)
}

/// Convert ethers H256 to alloy B256
fn ethers_h256_to_alloy(ethers_h256: H256) -> B256 {
    B256::from_slice(ethers_h256.as_bytes())
}

/// BUY worker implementation moved from lib.rs
pub async fn start_buy_worker(
    chain_id: u64,
    cfg: TraderCfg,
    routers: RoutersCfg,
    hot: Arc<HotStore>,
    deps: TraderDeps,
    state: SharedState,
    shared_client: Option<Arc<NonceManagerMiddleware<SignerMiddleware<Provider<Http>, LocalWallet>>>>,
) -> Result<()> {
    // let pk_hex: String = cfg.private_key_env.parse()
    //     .map_err(|e| anyhow::anyhow!("Failed to parse private_key_env address: {}", e))?;
    //
    // let wallet: LocalWallet = pk_hex.parse::<LocalWallet>()
    //     .context("invalid private key")?
    //     .with_chain_id(chain_id);
    //
    // let wallet_address = wallet.address();
    //
    // let provider = Provider::<Http>::try_from(cfg.http_send.clone())
    //     .with_context(|| format!("http provider {}", cfg.http_send))?
    //     .interval(std::time::Duration::from_millis(200));
    //
    // let client = SignerMiddleware::new(provider, wallet);
    // let client = NonceManagerMiddleware::new(client, wallet_address);
    // let client = std::sync::Arc::new(client);


    let (client, wallet_address) = if let Some(client) = shared_client {
        info!("buy-worker: using shared nonce-managed client");
        // Extract wallet address: NonceManagerMiddleware -> SignerMiddleware -> get signer
        let wallet_address = client.inner().signer().address();
        (client, wallet_address)
    } else {
        info!("buy-worker: creating own client");
        let pk_hex: String = cfg.private_key_env.parse()
            .map_err(|e| anyhow::anyhow!("Failed to parse private_key_env address: {}", e))?;

        let wallet: LocalWallet = pk_hex.parse::<LocalWallet>()
            .context("invalid private key")?
            .with_chain_id(chain_id);

        let wallet_address = wallet.address();

        let provider = Provider::<Http>::try_from(cfg.http_send.clone())
            .with_context(|| format!("http provider {}", cfg.http_send))?
            .interval(std::time::Duration::from_millis(200));

        let signer = SignerMiddleware::new(provider, wallet);
        let nonce_mgr = NonceManagerMiddleware::new(signer, wallet_address);
        (Arc::new(nonce_mgr), wallet_address)
    };


    // let wallet_address = client.address();
    let router = IUniswapV2Router02::new(alloy_to_h160(routers.uniswap_v2_router02), client.clone());

    let gas_optimizer = GasOptimizer::new(cfg.gas.clone());
    let require_simulation = true;

    // Parse whitelist into a HashSet for O(1) lookups
    let whitelist: std::collections::HashSet<AlloyAddress> = if cfg.whitelist_enabled {
        cfg.whitelisted_tokens
            .iter()
            .filter_map(|s| {
                match s.parse::<AlloyAddress>() {
                    Ok(addr) => {
                        info!(token=?addr, "Loaded whitelisted token");
                        Some(addr)
                    }
                    Err(e) => {
                        warn!(token=%s, error=%e, "Invalid token address in whitelist");
                        None
                    }
                }
            })
            .collect()
    } else {
        std::collections::HashSet::new()
    };

    info!(
        http_send = %cfg.http_send,
        router_v2 = ?routers.uniswap_v2_router02,
        gas_strategy = %cfg.gas.strategy,
        whitelist_enabled = cfg.whitelist_enabled,
        whitelist_count = whitelist.len(),
        "buy-worker: started",
    );


    loop {
        let jobs = match hot.drain_trade_jobs(chain_id, 16) {
            Ok(v) => v,
            Err(e) => {
                warn!(error=%e, "buy-worker: drain_trade_jobs failed");
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                continue;
            }
        };

        if jobs.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            continue;
        }

        info!(count = jobs.len(), "buy-worker: dequeued jobs");

        for (key, job) in jobs {
            if cfg.whitelist_enabled {
                if !whitelist.contains(&job.token) {
                    info!(
                        token=?job.token,
                        pair=?job.pair,
                        "buy-worker: skipping non-whitelisted token"
                    );
                    if let Err(e) = hot.ack_trade_job(&key) {
                        warn!(%e, "buy-worker: ack_trade_job failed (non-whitelisted)");
                    }
                    continue;
                }
            }
            match hot.mark_trade_sent_if_new(chain_id, job.pair) {
                Ok(true) => {
                    info!(pair=?job.pair, "buy-worker: processing new trade job");
                }
                Ok(false) => {
                    if let Err(e) = hot.ack_trade_job(&key) {
                        warn!(%e, "buy-worker: ack_trade_job failed (dup)");
                    }
                    info!(pair=?job.pair, "buy-worker: skipped duplicate");
                    continue;
                }
                Err(e) => {
                    warn!(error=%e, "buy-worker: mark_trade_sent_if_new failed; skipping");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            }

            let val_res = {
                let mut result = hot.get_val_result(chain_id, job.pair).unwrap_or(None);
                if result.is_none() {
                    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
                    result = hot.get_val_result(chain_id, job.pair).unwrap_or(None);
                }
                if result.is_none() {
                    tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
                    result = hot.get_val_result(chain_id, job.pair).unwrap_or(None);
                }
                result
            };

            match &val_res {
                Some(res) => {
                    info!(
                        pair=?job.pair,
                        risk_level=?res.risk_level,
                        is_honeypot=?res.is_honeypot,
                        simulation_success=?res.simulation_success,
                        ok=res.ok,
                        "buy-worker: found validation result"
                    );
                }
                None => {
                    warn!(pair=?job.pair, "buy-worker: NO validation result found in storage");
                    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                    let retry_res = hot.get_val_result(chain_id, job.pair).unwrap_or_else(|e| {
                        warn!(error=%e, "buy-worker: retry get_val_result also failed");
                        None
                    });
                    if retry_res.is_some() {
                        info!(pair=?job.pair, "buy-worker: found validation result on retry");
                    } else {
                        warn!(pair=?job.pair, "buy-worker: still no validation result after retry");
                    }
                }
            }

            let risk_level = val_res.as_ref().and_then(|r| r.risk_level);
            let is_honeypot = val_res.as_ref().and_then(|r| r.is_honeypot);
            let simulation_success = val_res.as_ref().and_then(|r| r.simulation_success);
            let liq_eth = val_res.as_ref()
                .and_then(|r| r.liquidity_eth)
                .and_then(|liq| {
                    if liq > 100_000.0 || liq < 0.0 {
                        warn!(reported_liquidity = liq, "buy-worker: ignoring unrealistic liquidity value");
                        None
                    } else {
                        Some(liq)
                    }
                });

            if let Some(liq) = liq_eth {
                if liq < 0.0001 {
                    warn!(
                        pair=?job.pair,
                        token=?job.token,
                        liquidity_eth=liq,
                        "buy-worker: skipping token with insufficient liquidity"
                    );
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            } else {
                warn!(
                    pair=?job.pair,
                    token=?job.token,
                    "buy-worker: skipping token with unknown liquidity"
                );
                let _ = hot.ack_trade_job(&key);
                continue;
            }

            let balance_wei = match client.get_balance(wallet_address, None).await {
                Ok(b) => b,
                Err(e) => {
                    warn!(error=%e, "buy-worker: get_balance failed");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            };

            let bal_eth = wei_to_eth(balance_wei);
            let reserve = cfg.gas_reserve_eth.max(0.0);
            let spendable_eth = (bal_eth - reserve).max(0.0);

            if spendable_eth <= 0.0 {
                warn!(bal_eth, reserve, "buy-worker: no spendable balance after gas reserve");
                let _ = hot.ack_trade_job(&key);
                continue;
            }

            let buy_eth = match decide_buy_amount(
                risk_level,
                is_honeypot,
                simulation_success,
                require_simulation,
                liq_eth,
                spendable_eth
            ) {
                Some(amount) => amount,
                None => {
                    info!(?risk_level, ?is_honeypot, ?simulation_success, "buy-worker: policy → skip (risk too high or honeypot detected)");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            };

            // Allow job to override with explicit amount (still capped by spendable)
            let mut final_buy_eth = if let Some(explicit) = job.buy_amount_eth {
                info!(
                    calculated_eth=buy_eth,
                    explicit_eth=explicit,
                    "buy-worker: using explicit buy amount from job"
                );
                explicit.min(spendable_eth)
            } else {
                buy_eth
            };

            // let cap25 = bal_eth * 0.25;
            // final_buy_eth = final_buy_eth.min(cap25).max(0.0);

            // Safety cap: never spend more than 20% of total balance in a single trade
            // This protects against edge cases even with percentage-based sizing
            let safety_cap = bal_eth * 0.20;
            if final_buy_eth > safety_cap {
                warn!(
                    calculated=final_buy_eth,
                    capped_to=safety_cap,
                    "buy-worker: applying 20% safety cap"
                );
                final_buy_eth = safety_cap;
            }

            // Minimum viable trade size (avoid dust trades) -- update in prod
            // let min_trade_size = 0.001; // 0.001 ETH minimum
            // if final_buy_eth < min_trade_size {
            //     warn!(
            //         calculated=final_buy_eth,
            //         min_required=min_trade_size,
            //         "buy-worker: trade size below minimum, skipping"
            //     );
            //     let _ = hot.ack_trade_job(&key);
            //     continue;
            // }


            if final_buy_eth <= 0.0 {
                warn!("buy-worker: computed buy_eth <= 0, skipping");
                let _ = hot.ack_trade_job(&key);
                continue;
            }

            let token = job.token;
            let value_wei = match parse_ether(final_buy_eth) {
                Ok(v) => v,
                Err(e) => {
                    warn!(error=%e, final_buy_eth, "buy-worker: parse_ether failed");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            };

            let path = vec![alloy_to_h160(routers.weth), alloy_to_h160(token)];
            let amounts_out = match router.get_amounts_out(value_wei, path.clone()).call().await {
                Ok(a) if a.len() >= 2 => {
                    let quoted_out = *a.last().unwrap();
                    let max_reasonable_tokens = EU256::from(10u128.pow(30));
                    if quoted_out > max_reasonable_tokens {
                        warn!(quoted_out = ?quoted_out, "buy-worker: getAmountsOut returned unrealistic token amount");
                        let _ = hot.ack_trade_job(&key);
                        continue;
                    }
                    a
                },
                Ok(_) => {
                    warn!("buy-worker: getAmountsOut returned short array");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
                Err(e) => {
                    warn!(error=%e, "buy-worker: getAmountsOut failed");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            };
            let quoted_out = *amounts_out.last().unwrap();
            let slip = cfg.slippage_bps as u64;
            let min_out = quoted_out.saturating_mul(EU256::from(10_000u64 - slip)) / EU256::from(10_000u64);

            let deadline = now_unix() + cfg.deadline_secs;

            info!(
                pair=?job.pair, token=?job.token,
                buy_eth=final_buy_eth, amount_out_min=?min_out,
                risk_level=?risk_level, liq_eth=?liq_eth,
                "buy-worker: preparing buy swap transaction"
            );

            let gas_params = match gas_optimizer.calculate_params(&*client).await {
                Ok(params) => params,
                Err(e) => {
                    warn!(error=%e, "buy-worker: failed to calculate gas params, skipping trade");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            };

            let gas_limit = if gas_optimizer.config().gas_limit > 0 {
                info!(gas_limit = gas_optimizer.config().gas_limit, "using fixed gas limit");
                EU256::from(gas_optimizer.config().gas_limit)
            } else {
                let temp_call = router
                    .swap_exact_eth_for_tokens_supporting_fee_on_transfer_tokens(
                        min_out,
                        path.clone(),
                        wallet_address,
                        deadline.into(),
                    )
                    .value(value_wei);

                match gas_optimizer.estimate_gas_limit(&temp_call.tx, &*client).await {
                    Ok(limit) => limit,
                    Err(e) => {
                        warn!(error=%e, "buy-worker: gas estimation failed, using default 300k");
                        EU256::from(300_000u64)
                    }
                }
            };

            let tx_request = router
                .swap_exact_eth_for_tokens_supporting_fee_on_transfer_tokens(
                    min_out,
                    path.clone(),
                    wallet_address,
                    deadline.into(),
                )
                .value(value_wei)
                .tx;

            let gas_params_with_limit = GasParams {
                gas_limit: Some(gas_limit),
                ..gas_params
            };
            let tx_request = gas_optimizer.apply_to_transaction(tx_request, &gas_params_with_limit);

            info!(
                pair=?job.pair,
                token=?job.token,
                wallet_balance_eth=bal_eth,
                spendable_eth=spendable_eth,
                calculated_pct=buy_eth/spendable_eth*100.0,
                final_buy_eth=final_buy_eth,
                risk_score=?risk_level,  // Will now show negative values correctly
                liq_eth=?liq_eth,
                "buy-worker: final buy amount determined"
            );

            info!(
                gas_limit = gas_limit.as_u64(),
                max_fee_gwei = crate::gas::wei_to_gwei(gas_params_with_limit.max_fee_per_gas),
                priority_fee_gwei = crate::gas::wei_to_gwei(gas_params_with_limit.max_priority_fee_per_gas),
                "buy-worker: sending transaction"
            );

            match client.send_transaction(tx_request, None).await {
                Ok(pending) => {
                    let tx_hash = pending.tx_hash();
                    info!(?tx_hash, "buy-worker: tx submitted");

                    if let Err(e) = hot.ack_trade_job(&key) {
                        warn!(error=%e, "buy-worker: ack_trade_job failed after submit");
                    }

                    let tx_hash_alloy = ethers_h256_to_alloy(tx_hash);
                    let value_wei_alloy = ethers_u256_to_alloy(value_wei);

                    let receipt = match pending.await {
                        Ok(Some(r)) => r,
                        Ok(None) => {
                            warn!(?tx_hash, "buy-worker: tx dropped");
                            continue;
                        }
                        Err(e) => {
                            error!(error=%e, ?tx_hash, "buy-worker: receipt error");
                            continue;
                        }
                    };

                    let success = receipt.status.map(|s| s.as_u64() == 1).unwrap_or(false);

                    if success {
                        info!(?tx_hash, "buy-worker: buy completed successfully");

                        // Calculate gas used in ETH
                        let gas_used_eth = receipt.gas_used.map(|g| {
                            let gas_price = receipt.effective_gas_price.unwrap_or_else(|| {
                                gas_params.max_fee_per_gas.into()
                            });
                            wei_to_eth(g * gas_price)
                        });

                        // Get expected tokens (you may need to adjust based on your actual code)
                        // let expected_tokens = amounts_out.last().map(|v| v.to_string());

                        let expected_tokens = amounts_out.last().map(|v| {
                            let raw = v.to_string();
                            // If the number is huge, it's likely in wei units
                            // Try to format it better
                            if let Ok(parsed) = raw.parse::<f64>() {
                                if parsed >= 1e18 {
                                    // Likely raw wei, convert to human readable
                                    format!("{:.2}", parsed / 1e18)
                                } else {
                                    format!("{:.2}", parsed)
                                }
                            } else {
                                raw
                            }
                        });

                        // Send buy notification
                        if let Some(notifier) = &deps.notifier {
                            notifier.notify(TradeEvent::BuyExecuted(BuyInfo {
                                token_address: format!("{:?}", job.token),
                                pair_address: format!("{:?}", job.pair),
                                amount_eth: final_buy_eth,
                                expected_tokens,
                                gas_used_eth,
                                tx_hash: format!("{:?}", tx_hash),
                                timestamp_ms: now_ms_i128() as i64,
                            }));
                        }
                    } else {
                        warn!(?tx_hash, "buy-worker: tx reverted");
                    }

                    // if !success {
                    //     warn!(?tx_hash, "buy-worker: tx reverted");
                    //     continue;
                    // }

                    // Get the actual token balance we received
                    let token_contract = IERC20::new(alloy_to_h160(job.token), client.clone());
                    let token_balance = match token_contract.balance_of(wallet_address).call().await {
                        Ok(bal) => {
                            info!(?tx_hash, balance=?bal, "buy-worker: token balance after buy");
                            ethers_u256_to_alloy(bal)
                        }
                        Err(e) => {
                            warn!(error=%e, ?tx_hash, "buy-worker: failed to get token balance, using min_out estimate");
                            ethers_u256_to_alloy(min_out)
                        }
                    };

                    // Store position in memory ONLY
                    let hot_pos = sniper_state::HotPosition {
                        token: job.token,
                        pair: job.pair,
                        chain_id,
                        buy_tx: tx_hash_alloy,
                        buy_ts_ms: now_ms_i128(),
                        buy_block: receipt.block_number.map(|v| v.as_u64()),
                        buy_eth_in: value_wei_alloy,
                        buy_tokens_out: Some(token_balance),  // Set the actual balance
                        buy_gas_used: receipt.gas_used.map(|g| g.as_u64()),
                        sell_tx: None,
                        sell_ts_ms: None,
                        sell_block: None,
                        sell_tokens_in: None,
                        sell_eth_out: None,
                        sell_gas_used: None,
                        open: true,
                    };

                    state.open_position(hot_pos);

                    info!(
                        ?tx_hash,
                        token=?job.token,
                        tokens_received=?token_balance,
                        "buy-worker: position opened in memory"
                    );

                    info!(?tx_hash, success=receipt.status.map(|s| s.as_u64() == 1).unwrap_or(false), "buy-worker: buy completed");
                }
                Err(e) => {
                    error!(error=%e, "buy-worker: send failed");
                    let _ = hot.ack_trade_job(&key);
                }
            }
        }
    }
}