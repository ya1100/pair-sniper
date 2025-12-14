use std::sync::Arc;

use anyhow::{Context, Result};
use tracing::{info, warn, error};
use alloy_primitives::{Uint, B256};
use alloy_primitives::Address as AlloyAddress;
use ethers::{
    prelude::*,
    types::U256 as EU256,
};
// use notification::{SellInfo, TradeEvent};
use notification::{SellInfo, SellFailedInfo, TradeEvent};
use crate::{TraderCfg, RoutersCfg, TraderDeps};
use crate::gas::{GasOptimizer, GasParams};
use storage_hot::{HotStore};
use sniper_state::SharedState;

const MAX_SELL_RETRIES: u32 = 2;

// Uniswap V2 (sell path needs token->ETH + getAmountsOut)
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
        "name": "swapExactTokensForETHSupportingFeeOnTransferTokens",
        "stateMutability": "nonpayable",
        "inputs": [
          { "name": "amountIn", "type": "uint256" },
          { "name": "amountOutMin", "type": "uint256" },
          { "name": "path", "type": "address[]" },
          { "name": "to", "type": "address" },
          { "name": "deadline", "type": "uint256" }
        ],
        "outputs": []
      }
    ]"#
);

// Minimal ERC20 for allowance/approve
abigen!(
    IERC20,
    r#"[
      { "type":"function","name":"decimals","stateMutability":"view","inputs":[], "outputs":[{"name":"","type":"uint8"}] },
      { "type":"function","name":"balanceOf","stateMutability":"view","inputs":[{"name":"a","type":"address"}], "outputs":[{"name":"","type":"uint256"}] },
      { "type":"function","name":"allowance","stateMutability":"view","inputs":[{"name":"o","type":"address"},{"name":"s","type":"address"}], "outputs":[{"name":"","type":"uint256"}] },
      { "type":"function","name":"approve","stateMutability":"nonpayable","inputs":[{"name":"spender","type":"address"},{"name":"value","type":"uint256"}], "outputs":[{"name":"","type":"bool"}] }
    ]"#
);

fn alloy_to_h160(a: AlloyAddress) -> H160 {
    H160::from_slice(a.as_slice())
}

fn now_unix() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn now_ms_i128() -> i128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i128
    // (SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i128)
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

/// SELL worker: executes token->ETH with slippage protection
pub async fn start_sell_worker(
    chain_id: u64,
    cfg: TraderCfg,
    routers: RoutersCfg,
    hot: Arc<HotStore>,
    deps: TraderDeps,
    state: SharedState,
    shared_client: Option<Arc<NonceManagerMiddleware<SignerMiddleware<Provider<Http>, LocalWallet>>>>,

) -> Result<()> {
    // Build signer + provider (send-only)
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
        info!("sell-worker: using shared nonce-managed client");
        // Extract wallet address: NonceManagerMiddleware -> SignerMiddleware -> get signer
        let wallet_address = client.inner().signer().address();
        (client, wallet_address)
    } else {
        info!("sell-worker: creating own client");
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

    info!(
        http_send = %cfg.http_send,
        router_v2 = ?routers.uniswap_v2_router02,
        "sell: started",
    );

    loop {
        // Drain pending sell jobs
        let jobs = match hot.drain_sell_jobs(chain_id, 16) {
            Ok(v) => v,
            Err(e) => {
                warn!(error=%e, "sell-worker: drain failed");
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                continue;
            }
        };

        if jobs.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            continue;
        }

        info!(count = jobs.len(), "sell-worker: dequeued jobs");

        for (key, mut job) in jobs {

            if job.retry_count >= MAX_SELL_RETRIES {
                error!(
                    token=?job.token,
                    retry_count=job.retry_count,
                    "sell-worker: max retries exceeded, marking as failed"
                );

                // Send failure notification
                if let Some(notifier) = &deps.notifier {
                    notifier.notify(TradeEvent::SellFailed(SellFailedInfo {
                        token_address: format!("{:?}", job.token),
                        pair_address: format!("{:?}", job.pair),
                        retry_attempts: job.retry_count,
                        last_error: job.last_error.clone().unwrap_or_else(|| "Unknown error".to_string()),
                        tokens_amount: job.entry_amount_token_wei.clone().unwrap_or_else(|| "0".to_string()),
                        timestamp_ms: now_ms_i128() as i64,
                    }));
                }

                // Remove from hot storage AND in-memory state
                if let Err(e) = hot.ack_sell_job(&key) {
                    warn!(error=%e, "sell-worker: failed to ack failed job");
                }
                state.remove_position(job.token);

                warn!(
                    token=?job.token,
                    "sell-worker: position removed from queue after max retries"
                );
                continue;
            }

            // Dedup by side + optional entry_tx tag
            let tag_hex = job.entry_tx.as_deref();
            match hot.mark_trade_sent_if_new_ext(chain_id, job.pair, "SELL", tag_hex) {
                Ok(true) => {
                    info!(pair=?job.pair, token=?job.token, "sell-worker: processing new sell job");
                }
                Ok(false) => {
                    if let Err(e) = hot.ack_sell_job(&key) {
                        warn!(%e, "sell-worker: ack_sell_job failed (dup)");
                    }
                    info!(pair=?job.pair, token=?job.token, "sell-worker: skipped duplicate");
                    continue;
                }
                Err(e) => {
                    warn!(error=%e, "sell-worker: mark_trade_sent_if_new_ext failed; skipping");
                    let _ = hot.ack_sell_job(&key);
                    continue;
                }
            }

            // Determine amount to sell (expect full size in entry_amount_token_wei for now)
            // let amount_in = match &job.entry_amount_token_wei {
            //     Some(s) => match EU256::from_dec_str(s) {
            //         Ok(v) => v,
            //         Err(e) => {
            //             warn!(error=%e, "sell-worker: invalid entry_amount_token_wei; skipping");
            //             let _ = hot.ack_sell_job(&key);
            //             continue;
            //         }
            //     },
            //     None => {
            //         warn!("sell-worker: no entry_amount_token_wei provided; skipping");
            //         let _ = hot.ack_sell_job(&key);
            //         continue;
            //     }
            // };

            let amount_in = match &job.entry_amount_token_wei {
                Some(s) => match EU256::from_dec_str(s) {
                    Ok(v) => v,
                    Err(e) => {
                        warn!(error=%e, "sell-worker: invalid entry_amount_token_wei");

                        // Increment retry and re-enqueue
                        job.retry_count += 1;
                        job.last_error = Some(format!("Invalid token amount: {}", e));

                        if let Err(e) = hot.update_sell_job(&key, &job) {
                            error!(error=%e, "sell-worker: failed to update job retry count");
                        }

                        let _ = hot.ack_sell_job(&key);
                        continue;
                    }
                },
                None => {
                    warn!("sell-worker: no entry_amount_token_wei provided");

                    // Increment retry and re-enqueue
                    job.retry_count += 1;
                    job.last_error = Some("Missing token amount".to_string());

                    if let Err(e) = hot.update_sell_job(&key, &job) {
                        error!(error=%e, "sell-worker: failed to update job retry count");
                    }

                    let _ = hot.ack_sell_job(&key);
                    continue;
                }
            };


            // if amount_in.is_zero() {
            //     warn!("sell-worker: amount_in is zero; skipping");
            //     let _ = hot.ack_sell_job(&key);
            //     continue;
            // }

            if amount_in.is_zero() {
                warn!("sell-worker: amount_in is zero");
                job.retry_count += 1;
                job.last_error = Some("Zero token amount".to_string());
                let _ = hot.update_sell_job(&key, &job);
                let _ = hot.ack_sell_job(&key);
                continue;
            }


            // Ensure allowance for router
            let token_addr = alloy_to_h160(job.token);
            let erc20 = IERC20::new(token_addr, client.clone());
            let router_addr = alloy_to_h160(routers.uniswap_v2_router02);

            let allowance = match erc20.allowance(wallet_address, router_addr).call().await {
                Ok(a) => a,
                Err(e) => {
                    warn!(error=%e, token=?job.token, "sell-worker: allowance fetch failed");
                    let _ = hot.ack_sell_job(&key);
                    continue;
                }
            };

            // if allowance < amount_in {
            //     // Approve max to reduce future approves
            //     let max_u256 = EU256::max_value();
            //     info!(token=?job.token, "sell-worker: approving router");
            //     match erc20.approve(router_addr, max_u256).send().await {
            //         Ok(pending) => {
            //             let txh = pending.tx_hash();
            //             info!(?txh, "sell-worker: approve submitted");
            //             let _ = pending.await; // best-effort wait
            //         }
            //         Err(e) => {
            //             warn!(error=%e, "sell-worker: approve failed");
            //             // Do not ack the job; let it retry later
            //             continue;
            //         }
            //     }
            // }

            if allowance < amount_in {
                let max_u256 = EU256::max_value();
                info!(token=?job.token, "sell-worker: approving router");

                match erc20.approve(router_addr, max_u256).send().await {
                    Ok(pending) => {
                        let txh = pending.tx_hash();
                        info!(?txh, "sell-worker: approve submitted");

                        match pending.await {
                            Ok(Some(receipt)) => {
                                if receipt.status.map(|s| s.as_u64()) == Some(1) {
                                    info!(?txh, "sell-worker: approve confirmed");
                                } else {
                                    warn!(?txh, "sell-worker: approve reverted");
                                    job.retry_count += 1;
                                    job.last_error = Some("Approve transaction reverted".to_string());
                                    let _ = hot.update_sell_job(&key, &job);
                                    continue;
                                }
                            }
                            Ok(None) => {
                                warn!(?txh, "sell-worker: approve dropped");
                                job.retry_count += 1;
                                job.last_error = Some("Approve transaction dropped".to_string());
                                let _ = hot.update_sell_job(&key, &job);
                                continue;
                            }
                            Err(e) => {
                                warn!(error=%e, "sell-worker: approve receipt error");
                                job.retry_count += 1;
                                job.last_error = Some(format!("Approve error: {}", e));
                                let _ = hot.update_sell_job(&key, &job);
                                continue;
                            }
                        }
                    }
                    Err(e) => {
                        let err_msg = format!("{:?}", e);
                        warn!(error=%e, "sell-worker: approve failed");

                        // Increment retry count
                        job.retry_count += 1;
                        job.last_error = Some(format!("Approve failed: {}", err_msg));

                        if let Err(e) = hot.update_sell_job(&key, &job) {
                            error!(error=%e, "sell-worker: failed to update job");
                        }

                        // Wait before retry if nonce conflict
                        if err_msg.contains("nonce") {
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        }

                        continue;
                    }
                }
            }


            // Quote TOKEN->WETH out and set amountOutMin via slippage
            let path = vec![token_addr, alloy_to_h160(routers.weth)];
            let amounts_out = match router.get_amounts_out(amount_in, path.clone()).call().await {
                Ok(a) if a.len() >= 2 => a,
                Ok(_) => {
                    warn!("sell-worker: getAmountsOut returned short array");
                    let _ = hot.ack_sell_job(&key);
                    continue;
                }
                Err(e) => {
                    warn!(error=%e, "sell-worker: getAmountsOut failed");
                    let _ = hot.ack_sell_job(&key);
                    continue;
                }
            };

            let quoted_eth_out = *amounts_out.last().unwrap();
            if quoted_eth_out.is_zero() {
                warn!("sell-worker: getAmountsOut returned zero");
                let _ = hot.ack_sell_job(&key);
                continue;
            }

            let slip = cfg.slippage_bps as u64;
            let amount_out_min = quoted_eth_out
                .saturating_mul(EU256::from(10_000u64 - slip))
                / EU256::from(10_000u64);

            let deadline = now_unix() + cfg.deadline_secs;

            info!(
                pair=?job.pair, token=?job.token,
                amount_in=?amount_in, min_eth_out=?amount_out_min,
                "sell-worker: preparing swap"
            );

            // Gas params
            let gas_params = match gas_optimizer.calculate_params(&*client).await {
                Ok(params) => params,
                Err(e) => {
                    warn!(error=%e, "sell-worker: failed to calculate gas params");
                    // Do not ack; let retry pick it up later
                    continue;
                }
            };

            // Estimate gas limit
            let gas_limit = if gas_optimizer.config().gas_limit > 0 {
                info!(gas_limit = gas_optimizer.config().gas_limit, "sell-worker: using fixed gas limit");
                EU256::from(gas_optimizer.config().gas_limit)
            } else {
                let temp_call = router
                    .swap_exact_tokens_for_eth_supporting_fee_on_transfer_tokens(
                        amount_in,
                        amount_out_min,
                        path.clone(),
                        wallet_address,
                        deadline.into(),
                    );
                match gas_optimizer.estimate_gas_limit(&temp_call.tx, &*client).await {
                    Ok(limit) => limit,
                    Err(e) => {
                        warn!(error=%e, "sell-worker: gas estimation failed, using default 300k");
                        EU256::from(300_000u64)
                    }
                }
            };

            // Build tx
            let tx_request = router
                .swap_exact_tokens_for_eth_supporting_fee_on_transfer_tokens(
                    amount_in,
                    amount_out_min,
                    path.clone(),
                    wallet_address,
                    deadline.into(),
                )
                .tx;

            let gas_params_with_limit = GasParams { gas_limit: Some(gas_limit), ..gas_params };
            let tx_request = gas_optimizer.apply_to_transaction(tx_request, &gas_params_with_limit);

            info!(
                gas_limit = gas_limit.as_u64(),
                max_fee_gwei = crate::gas::wei_to_gwei(gas_params_with_limit.max_fee_per_gas),
                priority_fee_gwei = crate::gas::wei_to_gwei(gas_params_with_limit.max_priority_fee_per_gas),
                "sell-worker: sending transaction"
            );

            // Send tx
            match client.send_transaction(tx_request, None).await {
                Ok(pending) => {
                    let tx_hash = pending.tx_hash();
                    info!(?tx_hash, "sell-worker: tx submitted");

                    // Ack after submit
                    if let Err(e) = hot.ack_sell_job(&key) {
                        warn!(error=%e, "sell-worker: ack_sell_job failed after submit");
                    }

                    // Analytics: submit
                    let tx_hash_alloy = ethers_h256_to_alloy(tx_hash);
                    let amount_in_alloy = ethers_u256_to_alloy(amount_in);

                    // Wait for receipt
                    // let receipt = match pending.await {
                    //     Ok(Some(r)) => r,
                    //     Ok(None) => {
                    //         warn!(?tx_hash, "sell-worker: tx dropped");
                    //         continue;
                    //     }
                    //     Err(e) => {
                    //         error!(error=%e, ?tx_hash, "sell-worker: receipt error");
                    //         continue;
                    //     }
                    // };
                    let receipt = match pending.await {
                        Ok(Some(r)) => r,
                        Ok(None) => {
                            warn!(?tx_hash, "sell-worker: tx dropped");

                            // Re-enqueue with incremented retry
                            job.retry_count += 1;
                            job.last_error = Some("Transaction dropped from mempool".to_string());

                            if let Err(e) = hot.enqueue_sell_job(chain_id, &job) {
                                error!(error=%e, "sell-worker: failed to re-enqueue dropped tx");
                            }

                            continue;
                        }
                        Err(e) => {
                            error!(error=%e, ?tx_hash, "sell-worker: receipt error");

                            // Re-enqueue with incremented retry
                            job.retry_count += 1;
                            job.last_error = Some(format!("Receipt error: {}", e));

                            if let Err(e) = hot.enqueue_sell_job(chain_id, &job) {
                                error!(error=%e, "sell-worker: failed to re-enqueue after receipt error");
                            }

                            continue;
                        }
                    };


                    // In the sell worker, fix the close_position call:
                    // let success = receipt.status.map(|s| s.as_u64() == 1).unwrap_or(false);
                    //
                    // if !success {
                    //     warn!(?tx_hash, "sell-worker: tx reverted");
                    //     continue;
                    // }

                    let success = receipt.status.map(|s| s.as_u64() == 1).unwrap_or(false);

                    if !success {
                        warn!(?tx_hash, "sell-worker: tx reverted");

                        // Re-enqueue with incremented retry
                        job.retry_count += 1;
                        job.last_error = Some("Transaction reverted on-chain".to_string());

                        if let Err(e) = hot.enqueue_sell_job(chain_id, &job) {
                            error!(error=%e, "sell-worker: failed to re-enqueue reverted tx");
                        }

                        continue;
                    }


                    // // Parse actual ETH received from logs (more accurate)
                    // let eth_out_actual = receipt.logs.iter()
                    //     .find_map(|log| {
                    //         // Look for Transfer event from WETH to wallet
                    //         if log.topics.len() >= 3
                    //             && log.topics[0] == ethers::abi::Topic::Transfer
                    //             && log.address == alloy_to_h160(routers.weth) {
                    //             // Parse amount from log data
                    //             if log.data.len() >= 32 {
                    //                 return Some(EU256::from_big_endian(&log.data[0..32]));
                    //             }
                    //         }
                    //         None
                    //     })
                    //     .unwrap_or(eth_out_estimate);
                    
                    // Calculate actual ETH received (use amount_out_min as estimate)
                    // In production, you'd parse this from logs for exact amount
                    // check code above
                    let eth_out_estimate = amount_out_min;
                    
                    // Close position in memory
                    if let Some(closed_pos) = state.close_position(
                        job.token,
                        tx_hash_alloy,
                        now_ms_i128(),
                        receipt.block_number.map(|v| v.as_u64()),
                        amount_in_alloy,
                        ethers_u256_to_alloy(eth_out_estimate),
                        receipt.gas_used.map(|g| g.as_u64()),
                    ) {
                        info!(
                            ?tx_hash,
                            token=?job.token,
                            "sell-worker: position closed in memory, persisting to DB"
                        );

                        // NOW persist complete trade to database
                        if let Err(e) = persist_complete_trade(&deps.analytics, &closed_pos).await {
                            error!(
                                error=%e,
                                token=?job.token,
                                "sell-worker: FAILED to persist to DB - keeping in memory"
                            );
                            // Don't remove from memory if DB write fails
                            continue;
                        }

                        // Calculate profit metrics for notification
                        // let entry_eth = u256_to_f64(&closed_pos.buy_eth_in);
                        // let exit_eth = u256_to_f64(&closed_pos.sell_eth_out);

                        // let entry_eth = u256_to_f64(&closed_pos.buy_eth_in);
                        // let exit_eth = u256_to_f64(&closed_pos.sell_eth_out);


                        // if let Some(eth_out) = &closed_pos.sell_eth_out {
                        //     let exit_eth = u256_to_f64(eth_out);
                        // } else {
                        //     // handle missing value (e.g. skip or log)
                        // }


                        // let entry_eth = closed_pos.buy_eth_in;
                        // let exit_eth = wei_to_eth(ethers_u256_to_alloy(eth_out_estimate));
                        // let exit_eth = wei_to_eth(eth_out_estimate);
                        // let profit_eth = exit_eth - entry_eth;


                        // let profit_eth = closed_pos.sell_eth_out.as_ref().map(u256_to_f64).unwrap_or(0.0) - closed_pos.buy_eth_in as f64;
                        // let profit_eth = closed_pos.sell_eth_out.as_ref().map(u256_to_f64).unwrap_or(0.0) - closed_pos.buy_eth_in.as_ref().map(u256_to_f64).unwrap_or(0.0);

                        let profit_eth =
                            closed_pos
                                .sell_eth_out
                                .as_ref()
                                .map(u256_to_f64)
                                .unwrap_or(0.0)
                                - u256_to_f64(&closed_pos.buy_eth_in);

                        let profit_percent = if closed_pos.buy_eth_in.is_zero() {
                            0.0
                        } else {
                            (profit_eth / u256_to_f64(&closed_pos.buy_eth_in)) * 100.0
                        };


                        // let hold_duration_secs = if let Some(sell_ts) = closed_pos.sell_ts_ms {
                        //     sell_ts - closed_pos.buy_ts_ms
                        // } else {
                        //     0
                        // } as u64;


                        // let buy_eth_amount_f = u256_to_f64(&buy_eth_in);
                        // let sell_eth_amount_f = u256_to_f64(&sell_eth_out);
                        // let token_amount_f = buy_tokens_out.map(|t| u256_to_f64(&t));
                        //
                        // // Calculate hold duration
                        // let hold_duration_ms = sell_ts_ms - buy_ts_ms;
                        // let hold_duration_seconds = (hold_duration_ms / 1000) as i32;
                        //
                        // // Calculate P&L
                        // let gross_pnl_eth_f = sell_eth_amount_f - buy_eth_amount_f;
                        // let gross_pnl_pct_f = if buy_eth_amount_f > 0.0 {
                        //     (gross_pnl_eth_f / buy_eth_amount_f) * 100.0
                        // } else { 0.0 };

                        // Calculate hold duration
                        // let hold_duration_secs = if let Some(entry_ts) = closed_pos.buy_ts_ms {
                        //     let duration_ms = closed_pos.sell_ts_ms.unwrap_or(now_ms_i128()) - entry_ts;
                        //     (duration_ms / 1000).max(0) as u64
                        // } else {
                        //     0
                        // };

                        // let hold_duration_ms = closed_pos.sell_ts_ms - closed_pos.buy_ts_ms;
                        // let hold_duration_secs = (hold_duration_ms / 1000) as u64;

                        let hold_duration_secs = if let Some(sell_ts) = closed_pos.sell_ts_ms {
                            sell_ts - closed_pos.buy_ts_ms
                        } else {
                            0
                        } as u64;


                        // if let Some(notifier) = &deps.notifier {
                        //     notifier.notify(TradeEvent::SellCompleted(SellInfo {
                        //         token_address: format!("{:?}", job.token),
                        //         pair_address: format!("{:?}", job.pair),
                        //         tokens_sold: amount_in.to_string(),
                        //         eth_received: closed_pos.sell_eth_out.as_ref().map(u256_to_f64).unwrap_or(0.0),
                        //         profit_eth,
                        //         profit_percent,
                        //         hold_duration_secs,
                        //         tx_hash: format!("{:?}", tx_hash),
                        //         timestamp_ms: now_ms_i128() as i64,
                        //     }));
                        // }

                        if let Some(notifier) = &deps.notifier {
                            notifier.notify(TradeEvent::SellCompleted(SellInfo {
                                token_address: format!("{:?}", job.token),
                                pair_address: format!("{:?}", job.pair),
                                tokens_sold: amount_in.to_string(),
                                eth_received: closed_pos.sell_eth_out.as_ref().map(u256_to_f64).unwrap_or(0.0),
                                profit_eth,
                                profit_percent,
                                hold_duration_secs,
                                tx_hash: format!("{:?}", tx_hash),
                                timestamp_ms: now_ms_i128() as i64,
                            }));
                        }


                        // Successfully persisted, remove from memory
                        state.remove_position(job.token);
                        info!(token=?job.token, "sell-worker: trade persisted, removed from memory");
                    } else {
                        warn!(token=?job.token, "sell-worker: no position found in memory");
                    }

                    info!(
                        ?tx_hash,
                        success = receipt.status.map(|s| s.as_u64() == 1).unwrap_or(false),
                        "sell-worker: sell completed"
                    );
                }
                // Err(e) => {
                //     error!(error=%e, "sell-worker: send failed");
                // }
                Err(e) => {
                    let err_msg = format!("{:?}", e);
                    error!(error=%e, "sell-worker: send failed");

                    // Increment retry count
                    job.retry_count += 1;
                    job.last_error = Some(format!("Send failed: {}", err_msg));

                    // Re-enqueue for retry
                    if let Err(e) = hot.enqueue_sell_job(chain_id, &job) {
                        error!(error=%e, "sell-worker: failed to re-enqueue after send error");
                    } else {
                        info!(
                            token=?job.token,
                            retry_count=job.retry_count,
                            "sell-worker: job re-enqueued for retry"
                        );
                    }
                }

            }
        }
    }
}

/// Persist a complete trade (buy + sell) to database
async fn persist_complete_trade(
    analytics: &storage_analytics::Analytics,
    pos: &sniper_state::HotPosition
) -> Result<()> {

    // Calculate P&L
    // let buy_cost = pos.buy_eth_in;
    // let sell_revenue = pos.sell_eth_out.unwrap_or(AU256::ZERO);
    // let buy_gas_cost = pos.buy_gas_used.unwrap_or(0) as u128 * 20_000_000_000u128; // estimate
    // let sell_gas_cost = pos.sell_gas_used.unwrap_or(0) as u128 * 20_000_000_000u128;
    // let total_gas = AU256::from(buy_gas_cost + sell_gas_cost);

    // PnL = sell_revenue - buy_cost - gas_costs
    // let pnl = if sell_revenue > buy_cost + total_gas {
    //     (sell_revenue - buy_cost - total_gas).to_string()
    // } else {
    //     format!("-{}", (buy_cost + total_gas - sell_revenue))
    // };
    // Single database write with complete trade data
    analytics.insert_complete_trade(
        pos.chain_id,
        pos.token,
        pos.pair,
        pos.buy_tx,
        pos.buy_ts_ms,
        pos.buy_block,
        pos.buy_eth_in,
        pos.buy_tokens_out,
        pos.buy_gas_used,
        pos.sell_tx.unwrap(),
        pos.sell_ts_ms.unwrap(),
        pos.sell_block,
        pos.sell_tokens_in.unwrap(),
        pos.sell_eth_out.unwrap(),
        pos.sell_gas_used
    ).await?;

    Ok(())
}


// helper funtions
// fn wei_to_eth(wei: EU256) -> f64 {
//     let base = 1_000_000_000_000_000_000u128;
//     let hi = (wei / EU256::from(base)).as_u128() as f64;
//     let lo = (wei % EU256::from(base)).as_u128() as f64 / base as f64;
//     hi + lo
// }

fn u256_to_f64(v: &alloy_primitives::U256) -> f64 {
    let s = v.to_string();
    let val: f64 = s.parse().unwrap_or(0.0);
    val / 1e18
}

// fn u256_to_f64(opt_value: &Option<U256>) -> f64 {
//     match opt_value {
//         Some(value) => value.to::<f64>(), // adjust conversion logic as needed
//         None => 0.0,
//     }
// }