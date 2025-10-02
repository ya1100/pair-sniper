mod gas;

use std::{sync::Arc, time::{SystemTime, UNIX_EPOCH}};
use anyhow::{Context, Result};
use tracing::{info, warn, error};
use serde::{Deserialize, Serialize};
use alloy_primitives::{FixedBytes, Uint, B256};
use ethers::types::{H256, U256 as EU256};
use alloy_primitives::Address as AlloyAddress;
use ethers::{
    prelude::*,
    utils::parse_ether,
};


use storage_hot::{HotStore, TradeJob}; // ← use your storage-hot models

pub use gas::{GasCfg, GasOptimizer, GasParams};


/// Minimal runtime config passed from the app.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TraderCfg {
    pub http_send: String,
    /// Name of the env var that holds the hex private key (e.g. "TRADER_PK").
    pub private_key_env: String,
    pub slippage_bps: u16,
    /// Fallback buy size (ETH) if we can't derive % (rare). Usually unused.
    pub buy_amount_eth: f64,
    pub deadline_secs: u64,
    pub max_retries: u8,
    /// Keep this much ETH in wallet as a gas reserve (e.g. 0.01)
    pub gas_reserve_eth: f64,
    pub amount_eth_per_trade: f64, // Add this field to match related file
    pub gas: GasCfg,
}


/// Router addresses we need (MVP = only V2).
#[derive(Clone)]
pub struct RoutersCfg {
    pub weth: AlloyAddress,
    pub uniswap_v2_router02: AlloyAddress,
}

#[derive(Clone)]
pub struct TraderDeps {
    pub analytics: std::sync::Arc<storage_analytics::Analytics>,
}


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




fn alloy_to_h160(a: AlloyAddress) -> H160 {
    H160::from_slice(a.as_slice())
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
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
    risk_level: Option<u32>,
    is_honeypot: Option<bool>,
    simulation_success: Option<bool>,
    require_simulation: bool,
) -> Option<f64> {
    // Skip if definitely a honeypot
    if is_honeypot == Some(true) {
        return None;
    }

    // Skip if simulation is required but failed
    if require_simulation && simulation_success == Some(false) {
        return None;
    }

    // Risk-based allocation (Honeypot.is uses 0-100 scale, but typically 0-10)
    // match risk_level {
    //     Some(0) => Some(0.10),          // very_low
    //     Some(1..=19) => Some(0.08),     // low
    //     Some(20..=59) => Some(0.06),    // medium
    //     Some(60..=79) => Some(0.04),    // high
    //     Some(80..=89) => Some(0.01),    // very_high
    //     Some(90..=100) => None,         // honeypot -> do not trade
    //     _ => None,                      // unknown or out of range -> skip
    // }

    match risk_level {
        Some(0) => Some(0.01),          // very_low
        Some(1..=19) => Some(0.01),     // low
        Some(20..=59) => Some(0.01),    // medium
        Some(60..=79) => Some(0.01),    // high
        Some(80..=89) => Some(0.001),    // very_high
        Some(90..=100) => None,         // honeypot -> do not trade
        _ => None,                      // unknown or out of range -> skip
    }
}

/// Decide buy amount in ETH based on risk, liquidity, and wallet balance
fn decide_buy_amount(
    risk_level: Option<u32>,
    is_honeypot: Option<bool>,
    simulation_success: Option<bool>,
    require_simulation: bool,
    liquidity_eth: Option<f64>,
    spendable_eth: f64,
) -> Option<f64> {
    // First check if we should trade at all
    let pct = decide_buy_pct(risk_level, is_honeypot, simulation_success, require_simulation)?;

    // Special case: low liquidity = fixed small amount
    if let Some(liq) = liquidity_eth {
        if liq < 3.0 {
            return Some(0.005_f64.min(spendable_eth));
        }
    }

    // Normal percentage-based allocation
    Some(spendable_eth * pct)
}

/// Start the trader worker loop.
/// - Drains trade jobs
/// - Dedupes via `mark_trade_sent_if_new`
/// - Sizes buy from wallet based on ValidationResult (risk/liquidity) with caps
/// - Sends V2 swap (ETH -> TOKEN)
pub async fn start_worker(
    chain_id: u64,
    cfg: TraderCfg,
    routers: RoutersCfg,
    hot: Arc<HotStore>,
    deps: TraderDeps,
) -> Result<()> {
    // Build signer + provider (send-only)
    let pk_hex: String = cfg.private_key_env.parse()
        .map_err(|e| anyhow::anyhow!("Failed to parse private_key_env address: {}", e))?;

    let wallet: LocalWallet = pk_hex.parse::<LocalWallet>()
        .context("invalid private key")?
        .with_chain_id(chain_id);

    let wallet_address = wallet.address();

    let provider = Provider::<Http>::try_from(cfg.http_send.clone())
        .with_context(|| format!("http provider {}", cfg.http_send))?
        .interval(std::time::Duration::from_millis(200));

    let client = SignerMiddleware::new(provider, wallet);
    let client = NonceManagerMiddleware::new(client, wallet_address);
    let client = std::sync::Arc::new(client);

    let router = IUniswapV2Router02::new(alloy_to_h160(routers.uniswap_v2_router02), client.clone());

    // Initialize gas optimizer
    let gas_optimizer = GasOptimizer::new(cfg.gas.clone());

    let require_simulation = true;

    info!(
        http_send = %cfg.http_send,
        router_v2 = ?routers.uniswap_v2_router02,
        gas_strategy = %cfg.gas.strategy,
        "trader: started",
    );


    loop {
        // Drain a small batch
        let jobs = match hot.drain_trade_jobs(chain_id, 16) {
            Ok(v) => v,
            Err(e) => {
                warn!(error=%e, "trader: drain_trade_jobs failed");
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                continue;
            }
        };

        if jobs.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            continue;
        }

        info!(count = jobs.len(), "trader: dequeued jobs");

        for (key, job) in jobs {

            // Dedup: ensure we only send once per pair
            match hot.mark_trade_sent_if_new(chain_id, job.pair) {
                Ok(true) => {
                    // First time seeing this pair - proceed with trade
                    info!(pair=?job.pair, "trader: processing new trade job");
                }
                Ok(false) => {
                    // Already seen before → ack & skip
                    if let Err(e) = hot.ack_trade_job(&key) {
                        warn!(%e, "trader: ack_trade_job failed (dup)");
                    }
                    info!(pair=?job.pair, "trader: skipped duplicate");
                    continue;
                }
                Err(e) => {
                    warn!(error=%e, "trader: mark_trade_sent_if_new failed; skipping");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            }

            // Pull the latest validation result to size the trade
            // let val_res = hot.get_val_result(chain_id, job.pair).unwrap_or_else(|e| {
            //     warn!(error=%e, "trader: get_val_result failed; using fallback");
            //     None
            // });
            let val_res = {
                let mut result = hot.get_val_result(chain_id, job.pair).unwrap_or(None);

                // If no result found, wait a bit and retry (race condition fix)
                if result.is_none() {
                    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
                    result = hot.get_val_result(chain_id, job.pair).unwrap_or(None);
                }

                // If still no result, wait longer and retry once more
                if result.is_none() {
                    tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
                    result = hot.get_val_result(chain_id, job.pair).unwrap_or(None);
                }

                result
            };


            // For Debugging:
            match &val_res {
                Some(res) => {
                    info!(
                        pair=?job.pair,
                        risk_level=?res.risk_level,
                        is_honeypot=?res.is_honeypot,
                        simulation_success=?res.simulation_success,
                        ok=res.ok,
                        "trader: found validation result"
                    );
                }
                None => {
                    warn!(pair=?job.pair, "trader: NO validation result found in storage");

                    // Try to wait a bit and retry once
                    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                    let retry_res = hot.get_val_result(chain_id, job.pair).unwrap_or_else(|e| {
                        warn!(error=%e, "trader: retry get_val_result also failed");
                        None
                    });

                    match &retry_res {
                        Some(res) => {
                            info!(pair=?job.pair, "trader: found validation result on retry");
                            // Use retry_res instead of val_res
                        }
                        None => {
                            warn!(pair=?job.pair, "trader: still no validation result after retry");
                        }
                    }
                }
            }



            // Extract relevant fields for decision making
            // Extract relevant fields for decision making
            let risk_level = val_res.as_ref().and_then(|r| r.risk_level);
            let is_honeypot = val_res.as_ref().and_then(|r| r.is_honeypot);
            let simulation_success = val_res.as_ref().and_then(|r| r.simulation_success);
            // Add validation for liquidity values before using them
            let liq_eth = val_res.as_ref()
                .and_then(|r| r.liquidity_eth)
                .and_then(|liq| {
                    // Sanity check: reject impossible liquidity values
                    if liq > 100_000.0 || liq < 0.0 {
                        warn!(reported_liquidity = liq, "trader: ignoring unrealistic liquidity value");
                        None
                    } else {
                        Some(liq)
                    }
                });

            // Get requirement from config (you might want to pass this in)
            let require_simulation = true; // or get from cfg.validator.advanced.rules.require_simulation_success

            // Fetch wallet balance FIRST
            let balance_wei = match client.get_balance(wallet_address, None).await {
                Ok(b) => b,
                Err(e) => {
                    warn!(error=%e, "trader: get_balance failed");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            };

            // Convert to ETH (f64) for sizing. (Rounding safely down later.)
            let bal_eth = wei_to_eth(balance_wei);
            let reserve = cfg.gas_reserve_eth.max(0.0);
            let spendable_eth = (bal_eth - reserve).max(0.0);

            if spendable_eth <= 0.0 {
                warn!(bal_eth, reserve, "trader: no spendable balance after gas reserve");
                let _ = hot.ack_trade_job(&key);
                continue;
            }

            // Use the validated liquidity
            let buy_eth = match decide_buy_amount(
                risk_level,
                is_honeypot,
                simulation_success,
                require_simulation,
                liq_eth, // Use validated liquidity
                spendable_eth
            ) {
                Some(amount) => amount,
                None => {
                    info!(?risk_level, ?is_honeypot, ?simulation_success, "trader: policy → skip (risk too high or honeypot detected)");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            };
            // // Convert to ETH (f64) for sizing. (Rounding safely down later.)
            // let bal_eth = wei_to_eth(balance_wei);
            // let reserve = cfg.gas_reserve_eth.max(0.0);
            // let spendable_eth = (bal_eth - reserve).max(0.0);
            //
            // if spendable_eth <= 0.0 {
            //     warn!(bal_eth, reserve, "trader: no spendable balance after gas reserve");
            //     let _ = hot.ack_trade_job(&key);
            //     continue;
            // }
            //
            // // Use the validated liquidity
            // let buy_eth = match decide_buy_amount(
            //     risk_level,
            //     is_honeypot,
            //     simulation_success,
            //     require_simulation,
            //     liq_eth, // Use validated liquidity
            //     spendable_eth
            // ) {
            //     Some(amount) => amount,
            //     None => {
            //         info!(?risk_level, ?is_honeypot, ?simulation_success, "trader: policy → skip (risk too high or honeypot detected)");
            //         let _ = hot.ack_trade_job(&key);
            //         continue;
            //     }
            // };

            // Fallback if someone explicitly set a job size
            let mut final_buy_eth = if let Some(explicit) = job.buy_amount_eth {
                explicit.min(spendable_eth)
            } else {
                buy_eth
            };

            // Extra safety: never exceed 25% of *total* wallet
            let cap25 = bal_eth * 0.25;
            final_buy_eth = final_buy_eth.min(cap25).max(0.0);

            if final_buy_eth <= 0.0 {
                warn!("trader: computed buy_eth <= 0, skipping");
                let _ = hot.ack_trade_job(&key);
                continue;
            }

            // Prepare params
            let token = job.token;
            let value_wei = match parse_ether(final_buy_eth) {
                Ok(v) => v,
                Err(e) => {
                    warn!(error=%e, final_buy_eth, "trader: parse_ether failed");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            };

            // Quote → amountOutMin with slippage
            let path = vec![alloy_to_h160(routers.weth), alloy_to_h160(token)];
            // Add validation for getAmountsOut result
            let amounts_out = match router.get_amounts_out(value_wei, path.clone()).call().await {
                Ok(a) if a.len() >= 2 => {
                    let quoted_out = *a.last().unwrap();

                    // Sanity check: reject impossible token amounts
                    let max_reasonable_tokens = EU256::from(10u128.pow(30)); // 1 trillion with 18 decimals
                    if quoted_out > max_reasonable_tokens {
                        warn!(quoted_out = ?quoted_out, "trader: getAmountsOut returned unrealistic token amount");
                        let _ = hot.ack_trade_job(&key);
                        continue;
                    }
                    a
                },
                Ok(_) => {
                    warn!("trader: getAmountsOut returned short array");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
                Err(e) => {
                    warn!(error=%e, "trader: getAmountsOut failed");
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
                "trader: preparing swap transaction"
            );

            // Calculate optimal gas parameters using the optimizer
            let gas_params = match gas_optimizer.calculate_params(&*client).await {
                Ok(params) => params,
                Err(e) => {
                    warn!(error=%e, "failed to calculate gas params, skipping trade");
                    let _ = hot.ack_trade_job(&key);
                    continue;
                }
            };

            // Estimate gas limit
            let gas_limit = if gas_optimizer.config().gas_limit > 0 {
                info!(gas_limit = gas_optimizer.config().gas_limit, "using fixed gas limit");
                EU256::from(gas_optimizer.config().gas_limit)
            } else {
                // Build a temporary tx for estimation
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
                        warn!(error=%e, "gas estimation failed, using default 300k");
                        EU256::from(300_000u64)
                    }
                }
            };

            // Build the transaction
            let tx_request = router
                .swap_exact_eth_for_tokens_supporting_fee_on_transfer_tokens(
                    min_out,
                    path.clone(),
                    wallet_address,
                    deadline.into(),
                )
                .value(value_wei)
                .tx;

            // Create gas params with limit
            let gas_params_with_limit = gas::GasParams {
                gas_limit: Some(gas_limit),
                ..gas_params
            };
            
            // Apply gas parameters using the optimizer
            let tx_request = gas_optimizer.apply_to_transaction(tx_request, &gas_params_with_limit);

            info!(
                gas_limit = gas_limit.as_u64(),
                max_fee_gwei = gas::wei_to_gwei(gas_params_with_limit.max_fee_per_gas),
                priority_fee_gwei = gas::wei_to_gwei(gas_params_with_limit.max_priority_fee_per_gas),
                "trader: sending transaction"
            );

            // Send transaction
            match client.send_transaction(tx_request, None).await {
                Ok(pending) => {
                    let tx_hash = pending.tx_hash();
                    info!(?tx_hash, "trader: tx submitted");

                    if let Err(e) = hot.ack_trade_job(&key) {
                        warn!(error=%e, "trader: ack_trade_job failed after submit");
                    }

                    // Convert types for analytics
                    let tx_hash_alloy = ethers_h256_to_alloy(tx_hash);
                    let value_wei_alloy = ethers_u256_to_alloy(value_wei);
                    let min_out_alloy = ethers_u256_to_alloy(min_out);

                    // analytics: submitted
                    if let Err(e) = deps.analytics.insert_trade_tx(
                        now_ms_i128(),
                        chain_id,
                        tx_hash_alloy,
                        job.pair,
                        job.token,
                        "buy",
                        value_wei_alloy,
                        min_out_alloy
                    ).await {
                        error!(error=%e, ?tx_hash, "trader: insert_trade_tx failed");
                        // Don't return error - tx is already submitted, continue to wait for receipt
                    }

                    // await mining
                    let receipt = match pending.await {
                        Ok(Some(r)) => r,
                        Ok(None) => {
                            warn!(?tx_hash, "trader: tx dropped from mempool");
                            continue;
                        }
                        Err(e) => {
                            error!(error=%e, ?tx_hash, "trader: error waiting for receipt");
                            continue;
                        }
                    };

                    // analytics: fill
                    if let Err(e) = deps.analytics.insert_trade_fill(
                        now_ms_i128(),
                        tx_hash_alloy,
                        receipt.block_number.map(|v| v.as_u64()),
                        receipt.status.map(|s| s.as_u64() == 1).unwrap_or(false),
                        receipt.gas_used.map(|g| g.as_u64()),
                        None,
                    ).await {
                        error!(
                            error=%e, 
                            ?tx_hash, 
                            block=?receipt.block_number,
                            status=?receipt.status,
                            "trader: insert_trade_fill failed - THIS IS THE ERROR"
                        );
                        // Log the full context for debugging
                        error!(
                            tx_hash_hex = %format!("{:?}", tx_hash),
                            tx_hash_alloy_hex = %format!("{:?}", tx_hash_alloy),
                            "trader: conversion check"
                        );
                        // Continue - we want to update position even if fill write fails
                    }

                    // positions: open
                    if let Err(e) = deps.analytics.upsert_position_open(
                        chain_id,
                        job.token,
                        job.pair,
                        now_ms_i128(),
                        tx_hash_alloy,
                        value_wei_alloy,
                    ).await {
                        error!(error=%e, ?tx_hash, "trader: upsert_position_open failed");
                    }

                    info!(?tx_hash, success=receipt.status.map(|s| s.as_u64() == 1).unwrap_or(false), "trader: trade completed");
                }

                Err(e) => {
                    error!(error=%e, have_eth = bal_eth, final_buy_eth, "trader: send failed");
                    let _ = hot.ack_trade_job(&key);
                }
            }
        }
    }
}

/// Convert wei -> ETH as f64 (for sizing/logging only).
fn wei_to_eth(wei: EU256) -> f64 {
    // 1 ether = 1e18 wei
    let base = 1_000_000_000_000_000_000u128;
    // Split into big chunks to avoid precision loss too much; OK for sizing heuristics.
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

fn now_ms_i128() -> i128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    (SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i128)
}
