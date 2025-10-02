use anyhow::{Context, Result};
use std::{sync::Arc, time::Duration};
use tokio::{task::JoinSet, time::sleep};
use tracing::{debug, error, info, warn};

use alloy_primitives::Address;
use ethers::types::Address as EthersAddress;

use storage_hot::{HotStore, ValidationJob, ValidationResult, TradeJob, PairSource, PairInfo};

use crate::{evaluate, fetch_erc20_info, rules_from_cfg};
use crate::advanced::{check_with_honeypot_api, decide_honeypot_ok};

use sniper_config::{AppCfg, ValidationMode};

// RouterKind from block-scanner since that's where it's defined
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouterKind {
    V2,
    V3,
}

/// Lightweight runtime config for the worker (derived from AppCfg).
#[derive(Clone)]
pub struct WorkerCfg {
    pub chain_id:          u64,
    pub http_url:          String,
    pub mode:              ValidationMode,
    pub basic_enabled:     bool,
    pub advanced_enabled:  bool,
    pub concurrency:       usize,
    pub batch_size:        usize,
    pub poll_sleep_ms:     u64,
    pub timeout_ms:        u64,

    // Honeypot API bits
    pub hp_api:            String,
    pub hp_chain_id:       Option<u64>,
    pub hp_simulate_liq:   bool,
    pub hp_force_sim:      bool,

    // Trade defaults
    pub trade_slippage_bps: u32,
}

impl From<&AppCfg> for WorkerCfg {
    fn from(app: &AppCfg) -> Self {
        Self {
            chain_id: app.chain_id,
            http_url: app.http.clone(),
            mode: app.validator.mode.clone(),
            basic_enabled: app.validator.basic.enabled,
            advanced_enabled: app.validator.advanced.enabled,
            concurrency: app.validator.concurrency.max(1),
            batch_size: 32,
            poll_sleep_ms: 100,
            timeout_ms: app.validator.timeout_ms.max(100),
            hp_api: app.validator.advanced.api.clone(),
            // hp_chain_id: Some(app.validator.advanced.chain_id),
            hp_chain_id: app.validator.advanced.chain_id,
            hp_simulate_liq: app.validator.advanced.simulate_liquidity,
            hp_force_sim: app.validator.advanced.force_simulate,
            trade_slippage_bps: 300,
        }
    }
}

/// Start the background validator worker.
pub async fn start_worker(hot: Arc<HotStore>, app_cfg: AppCfg) -> Result<()> {
    let cfg = WorkerCfg::from(&app_cfg);

    let hp_client = reqwest::Client::builder()
        .timeout(Duration::from_millis(cfg.timeout_ms))
        .build()
        .context("build reqwest client")?;

    let sem = Arc::new(tokio::sync::Semaphore::new(cfg.concurrency));

    info!(
        chain_id = cfg.chain_id,
        concurrency = cfg.concurrency,
        batch_size = cfg.batch_size,
        "validator-worker: started"
    );

    let worker_task = tokio::spawn({
        let hot = hot.clone();
        let cfg = cfg.clone();
        let hp_client = hp_client.clone();
        let sem = sem.clone();

        async move {
            let mut consecutive_errors = 0u32;
            let max_consecutive_errors = 5;

            loop {
                let batch = match hot.drain_val_jobs(cfg.chain_id, cfg.batch_size) {
                    Ok(v) => {
                        consecutive_errors = 0;
                        v
                    },
                    Err(e) => {
                        consecutive_errors += 1;
                        error!(error=%e, consecutive_errors, "validator-worker: drain_val_jobs failed");

                        let backoff_ms = cfg.poll_sleep_ms * (2_u64.pow(consecutive_errors.min(6)));
                        sleep(Duration::from_millis(backoff_ms)).await;

                        if consecutive_errors >= max_consecutive_errors {
                            error!("validator-worker: too many consecutive errors, restarting");
                            consecutive_errors = 0;
                        }
                        continue;
                    }
                };

                if batch.is_empty() {
                    sleep(Duration::from_millis(cfg.poll_sleep_ms)).await;
                    continue;
                }

                info!(batch_size = batch.len(), "validator-worker: processing batch");

                let mut set = JoinSet::new();
                let mut pending_jobs = Vec::new();

                // Fixed: change key type from &str to String
                for (key, job) in batch {
                    match sem.clone().try_acquire_owned() {
                        Ok(permit) => {
                            let hot = hot.clone();
                            let cfg = cfg.clone();
                            let hp_client = hp_client.clone();

                            set.spawn(async move {
                                let _permit = permit;

                                match handle_one(&hot, &cfg, &hp_client, &key, &job).await {
                                    Ok(()) => {
                                        debug!(pair=?job.pair, token=?job.token, "validator-worker: job completed successfully");
                                    }
                                    Err(e) => {
                                        // Fixed: use &key instead of key for tracing
                                        error!(%e, pair=?job.pair, token=?job.token, key=&key, "validator-worker: job failed");
                                    }
                                }
                            });
                        }
                        Err(_) => {
                            pending_jobs.push((key, job));
                        }
                    }
                }

                while !pending_jobs.is_empty() || !set.is_empty() {
                    tokio::select! {
                        Some(result) = set.join_next() => {
                            if let Err(e) = result {
                                error!(%e, "validator-worker: task panicked");
                            }

                            if let Some((key, job)) = pending_jobs.pop() {
                                if let Ok(permit) = sem.clone().try_acquire_owned() {
                                    let hot = hot.clone();
                                    let cfg = cfg.clone();
                                    let hp_client = hp_client.clone();

                                    set.spawn(async move {
                                        let _permit = permit;

                                        match handle_one(&hot, &cfg, &hp_client, &key, &job).await {
                                            Ok(()) => {
                                                debug!(pair=?job.pair, token=?job.token, "validator-worker: job completed successfully");
                                            }
                                            Err(e) => {
                                                error!(%e, pair=?job.pair, token=?job.token, key=&key, "validator-worker: job failed");
                                            }
                                        }
                                    });
                                } else {
                                    pending_jobs.push((key, job));
                                    break;
                                }
                            }
                        }

                        _ = sleep(Duration::from_millis(10)) => {
                            continue;
                        }
                    }
                }

                while let Some(result) = set.join_next().await {
                    if let Err(e) = result {
                        error!(%e, "validator-worker: task panicked");
                    }
                }

                debug!("validator-worker: batch processing completed");
            }
        }
    });

    match worker_task.await {
        Ok(()) => {
            warn!("validator-worker: task completed unexpectedly");
            Ok(())
        }
        Err(e) => {
            error!(%e, "validator-worker: task failed");
            Err(anyhow::anyhow!("validator worker task failed: {}", e))
        }
    }
}

async fn handle_one(
    hot: &HotStore,
    cfg: &WorkerCfg,
    hp_client: &reqwest::Client,
    key: &str,
    job: &ValidationJob,
) -> Result<()> {
    debug!(?job.pair, ?job.token, "validator-worker: handling job");

    let token = job.token.ok_or_else(|| anyhow::anyhow!("ValidationJob missing token"))?;

    // ----- BASIC -----
    let mut basic_ok = true;
    let mut basic_reason = None;

    if cfg.basic_enabled {
        let token_ethers = alloy_to_ethers_address(token);

        match fetch_erc20_info(&cfg.http_url, token_ethers).await {
            Ok(info) => {
                // Create default ValidationRules since it doesn't implement Default
                let rules = sniper_config::ValidationRules {
                    require_symbol: true,
                    require_name: true,
                    decimals_min: 6,
                    decimals_max: 18,
                    supply_min: "1000000".to_string(),
                    supply_max: "1000000000000000000000000000".to_string(),
                    deny_tokens: vec![],
                    allow_tokens: vec![],
                };
                let rules = rules_from_cfg(&rules);
                let rep = evaluate(token_ethers, &info, &rules);
                basic_ok = rep.ok;
                if !rep.ok {
                    basic_reason = rep.reason;
                }
            }
            Err(e) => {
                warn!(%e, token=?token, "basic fetch_erc20_info failed");
                basic_ok = false;
                basic_reason = Some("basic:erc20_info_error".to_string());
            }
        }
    }

    // ----- ADVANCED -----
    let mut adv_ok = true;
    let mut adv_reason = None;
    let mut has_liq = false;
    let mut liq_eth = None;
    let mut liq_usd = None;
    
    // ADD THESE NEW VARIABLES TO CAPTURE HONEYPOT DATA:
    let mut risk_level = None;
    let mut is_honeypot = None;
    let mut simulation_success = None;

    if cfg.advanced_enabled {
        let token_ethers = alloy_to_ethers_address(token);

        match check_with_honeypot_api(
            hp_client,
            &cfg.hp_api,
            cfg.hp_chain_id,
            token_ethers,
            None,
            cfg.hp_simulate_liq,
            cfg.hp_force_sim,
        ).await {
            Ok(rep) => {
                // Create default AdvancedRules since it doesn't implement Default
                let rules = sniper_config::AdvancedRules {
                    score_max: 51,
                    require_simulation_success: false,
                };
                let (ok, why) = decide_honeypot_ok(&rep, &rules);
                adv_ok = ok;
                adv_reason = why;
                has_liq = rep.has_liquidity;
                liq_eth = rep.liquidity_eth;
                liq_usd = rep.liquidity_usd;
                
                // CAPTURE THE HONEYPOT API DATA:
                risk_level = rep.risk_level;
                is_honeypot = rep.is_honeypot;
                simulation_success = rep.simulation_success;
            }
            Err(e) => {
                warn!(%e, token=?token, "advanced HP API failed");
                adv_ok = false;
                adv_reason = Some("advanced:hp_error".to_string());
            }
        }
    }

    // ----- MODE COMBINE -----
    let passes = match cfg.mode {
        ValidationMode::All => basic_ok && adv_ok,
        ValidationMode::Any => basic_ok || adv_ok,
    };

    let combined_reason = if !passes {
        let mut reasons = Vec::new();
        if !basic_ok {
            if let Some(br) = &basic_reason {
                reasons.push(format!("basic:{}", br));
            } else {
                reasons.push("basic:failed".to_string());
            }
        }
        if !adv_ok {
            if let Some(ar) = &adv_reason {
                reasons.push(format!("advanced:{}", ar));
            } else {
                reasons.push("advanced:failed".to_string());
            }
        }
        if !reasons.is_empty() {
            Some(reasons.join(", "))
        } else {
            Some("unknown_failure".to_string())
        }
    } else {
        None
    };

    // UPDATE THE ValidationResult TO INCLUDE THE HONEYPOT DATA:
    let res = ValidationResult {
        ok: passes,
        reason: combined_reason.clone(),
        basic_ok: Some(basic_ok),
        adv_ok: Some(adv_ok),
        risk_level,           // Now includes the actual risk level from API
        is_honeypot,          // Now includes the honeypot detection result
        simulation_success,   // Now includes the simulation result
        liquidity_eth: liq_eth,
        liquidity_usd: liq_usd,
    };

    // ADD DEBUG LOGGING TO VERIFY THE DATA IS BEING STORED:
    info!(
        pair=?job.pair,
        token=?token,
        risk_level=?res.risk_level,
        is_honeypot=?res.is_honeypot,
        simulation_success=?res.simulation_success,
        "validator: storing validation result"
    );

    hot.write_val_result(cfg.chain_id, job.pair, &res)
        .context("write_val_result")?;

    if passes {
        let trade = TradeJob {
            ts_ms: now_ms(),
            pair: job.pair,
            token,
            buy_amount_eth: None,
            strategy: None,
            source: job.source.unwrap_or(PairSource::WatcherV2),
        };

        hot.enqueue_trade_job(cfg.chain_id, &trade)
            .context("enqueue_trade_job")?;

        info!(
            pair=?job.pair, 
            token=?token, 
            liquidity_eth=?liq_eth,
            liquidity_usd=?liq_usd,
            "validator-worker: PASS → trade enqueued"
        );
    } else {
        info!(
            pair=?job.pair, 
            token=?token, 
            reason=?combined_reason,
            "validator-worker: FAIL"
        );
    }

    hot.ack_val_job(key).context("ack_val_job")?;
    Ok(())
}

fn alloy_to_ethers_address(addr: Address) -> EthersAddress {
    EthersAddress::from_slice(addr.as_slice())
}

fn now_ms() -> i128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    dur.as_millis() as i128
}