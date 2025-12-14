use anyhow::{Context, Result};
use std::{sync::Arc, time::Duration};
use tokio::{task::JoinSet, time::sleep};
use tracing::{debug, error, info, warn};
use alloy_primitives::Address as AlloyAddress;

use ethers::providers::{Http, Provider, Middleware};
use storage_hot::{
    HotStore, ValidationJob, ValidationResult, TradeJob, PairSource, TradeSide,
};

use sniper_config::{AppCfg, ValidatorHotCfg};

// validator -- old validation logic
// use crate::hot::{validate_job, Decision};
use crate::{validate_job, Decision};
use simulator::{SimulatorManager, SimulatorConfig};
use crate::sim::ValidatorSimulator;

// new validator
// use crate::hot::types::Decision;
// use crate::validate_job_v2;
// use simulator::{SimulatorManager, SimulatorConfig};
// use crate::sim::ValidatorSimulator;



/// (Optional) keep this if other code refers to it
// #[derive(Clone, Debug, PartialEq, Eq)]
// pub enum RouterKind {
//     V2,
//     V3,
// }

/// Lightweight runtime config for the worker (derived from AppCfg).
#[derive(Clone)]
pub struct WorkerCfg {
    pub chain_id: u64,
    pub http_url: String,
    pub concurrency: usize,
    pub batch_size: usize,
    pub poll_sleep_ms: u64,
    // pub timeout_ms: u64,
}

impl From<&AppCfg> for WorkerCfg {
    fn from(app: &AppCfg) -> Self {
        Self {
            chain_id: app.chain_id,
            http_url: app.http.clone(),
            concurrency: app.validator.concurrency.max(1),
            batch_size: 32,
            poll_sleep_ms: 100,
            // timeout_ms: app.validator.timeout_ms.max(100),
        }
    }
}

/// Start the background validator worker (HOT hot only).
pub async fn start_worker(hot: Arc<HotStore>, app_cfg: AppCfg) -> Result<()> {
    let cfg = WorkerCfg::from(&app_cfg);

    // Single shared provider for all reads
    let provider = Arc::new(
        Provider::<Http>::try_from(cfg.http_url.clone())
            .context("build http provider")?,
    );

    let sem = Arc::new(tokio::sync::Semaphore::new(cfg.concurrency));

    info!(
        chain_id = cfg.chain_id,
        concurrency = cfg.concurrency,
        batch_size = cfg.batch_size,
        "validator-worker (hot-only): started"
    );

    // ========== INITIALIZE SIMULATOR (if enabled) ==========
    let simulator = if let Some(hot_cfg) = &app_cfg.validator.hot {
        if let Some(sim_cfg) = &hot_cfg.simulation {
            if sim_cfg.enabled {
                info!("initializing simulator manager");

                // Load router config to get addresses
                let routers_cfg = sniper_config::load_routers_cfg("configs/eth/routers.mainnet.yaml")
                    .context("failed to load routers config")?;

                let router_addr: AlloyAddress = routers_cfg.routers.uniswap_v2_router02
                    .parse()
                    .context("parse router address")?;

                let weth_addr: AlloyAddress = routers_cfg.weth
                    .parse()
                    .context("parse weth address")?;

                info!(
                    router = ?router_addr,
                    weth = ?weth_addr,
                    fork_url = %sim_cfg.fork_url,
                    "simulator addresses loaded"
                );

                let sim_config = SimulatorConfig {
                    pool_size: sim_cfg.pool_size,
                    base_port: sim_cfg.base_port,
                    fork_url: sim_cfg.fork_url.clone(),
                    test_buy_eth: sim_cfg.test_buy_eth,
                    max_round_trip_loss_pct: sim_cfg.max_round_trip_loss_pct,
                    simulate_sell: sim_cfg.simulate_sell,
                    timeout_ms: sim_cfg.timeout_ms,
                    min_tokens_threshold: sim_cfg.min_tokens_threshold.clone(),
                };

                let manager = SimulatorManager::new(sim_config, router_addr, weth_addr)
                    .await
                    .context("failed to initialize simulator manager")?;

                let manager = Arc::new(manager);

                // Spawn block monitor task
                let manager_clone = manager.clone();
                let fork_url = sim_cfg.fork_url.clone();
                tokio::spawn(async move {
                    if let Err(e) = run_block_monitor(manager_clone, fork_url).await {
                        warn!(error = %e, "block monitor task failed");
                    }
                });

                let validator_sim = ValidatorSimulator::new(
                    manager,
                    sim_cfg.max_round_trip_loss_pct,
                );

                info!("simulator initialized successfully");
                Some(Arc::new(validator_sim))
            } else {
                info!("simulator disabled in config");
                None
            }
        } else {
            info!("no simulation config found");
            None
        }
    } else {
        info!("no hot config found");
        None
    };


    let worker_task = tokio::spawn({
        let hot = hot.clone();
        let cfg = cfg.clone();
        let provider = provider.clone();
        let app_cfg = app_cfg.clone();
        let simulator = simulator.clone();

        async move {
            let mut consecutive_errors = 0u32;
            let max_consecutive_errors = 5;

            loop {
                let batch = match hot.drain_val_jobs(cfg.chain_id, cfg.batch_size) {
                    Ok(v) => {
                        consecutive_errors = 0;
                        v
                    }
                    Err(e) => {
                        consecutive_errors += 1;
                        error!(error=%e, consecutive_errors, "validator-worker: drain_val_jobs failed");

                        let backoff_ms =
                            cfg.poll_sleep_ms * (2_u64.pow(consecutive_errors.min(6)));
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

                for (key, job) in batch {
                    match sem.clone().try_acquire_owned() {
                        Ok(permit) => {
                            let hot = hot.clone();
                            let cfg = cfg.clone();
                            let provider = provider.clone();
                            let app_cfg = app_cfg.clone();
                            let simulator = simulator.clone();

                            set.spawn(async move {
                                let _permit = permit;
                                if let Err(e) =
                                    handle_one(&hot, &cfg, &provider, &app_cfg, &key, &job, simulator).await
                                {
                                    error!(%e, pair=?job.pair, token=?job.token, key=&key, "validator-worker: job failed");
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
                                    let provider = provider.clone();
                                    let app_cfg = app_cfg.clone();
                                    let simulator = simulator.clone();

                                    set.spawn(async move {
                                        let _permit = permit;
                                        if let Err(e) = handle_one(&hot, &cfg, &provider, &app_cfg, &key, &job, simulator).await {
                                            error!(%e, pair=?job.pair, token=?job.token, key=&key, "validator-worker: job failed");
                                        }
                                    });
                                } else {
                                    pending_jobs.push((key, job));
                                    break;
                                }
                            }
                        }

                        _ = sleep(Duration::from_millis(10)) => {}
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
    provider: &Arc<Provider<Http>>,
    app_cfg: &AppCfg,
    key: &str,
    job: &ValidationJob,
    simulator: Option<Arc<ValidatorSimulator>>,
) -> Result<()> {
    debug!(?job.pair, ?job.token, "validator-worker: handling job");

    let token = job
        .token
        .ok_or_else(|| anyhow::anyhow!("ValidationJob missing token"))?;

    // ---- Run HOT validation ---- Old logic
    let eng = validate_job(provider.clone(), app_cfg, job, simulator).await?;

    // --- New validation logic ---
    // let eng = validate_job_v2(provider.clone(), app_cfg, job, simulator).await?;

    // Map EngineResult -> ValidationResult (current schema)
    let res = ValidationResult {
        ok: matches!(eng.decision, Decision::ProbeBuy | Decision::FullBuy),
        reason: match &eng.decision {
            Decision::Reject { reason } => Some(reason.clone()),
            _ => None,
        },
        risk_level: Some(eng.total_score),
        is_honeypot: None,
        simulation_success: Some(matches!(eng.decision, Decision::ProbeBuy | Decision::FullBuy)),
        liquidity_eth: eng.liq_eth,
        buy_simulation_success: Some(matches!(eng.decision, Decision::ProbeBuy | Decision::FullBuy)),
        sell_simulation_success: Some(matches!(eng.decision, Decision::ProbeBuy | Decision::FullBuy)),
        simulated_tokens_received: None,
        simulated_round_trip_loss_pct: eng.price_impact_pct.map(|p| p as f64),
    };

    
    hot.write_val_result(cfg.chain_id, job.pair, &res)
        .context("write_val_result")?;

    info!("validator: stored validation result");

    info!(
      pair=?job.pair, token=?token,
      decision=?eng.decision, score=?eng.total_score, flags=?eng.flags,
      liq_eth=?eng.liq_eth, price_impact_pct=?eng.price_impact_pct, est_tax_pct=?eng.est_tax_pct,
      "validator: full hot-check results"
    );

    // Enqueue buy when decision is positive
    match eng.decision {
        Decision::FullBuy | Decision::ProbeBuy => {
            let trade = TradeJob {
                ts_ms: now_ms(),
                pair: job.pair,
                token,
                buy_amount_eth: None,
                strategy: None,
                source: job.source.unwrap_or(PairSource::Scanner),  // FIXED: Use Scanner as default
                side: TradeSide::Buy,
            };

            hot.enqueue_trade_job(cfg.chain_id, &trade)
                .context("enqueue_trade_job")?;

            info!(
                pair=?job.pair,
                token=?token,
                "validator-worker: PASS → trade enqueued"
            );
        }
        Decision::Reject { ref reason } => {
            info!(pair=?job.pair, token=?token, reason, "validator-worker: FAIL");
        }
    }

    hot.ack_val_job(key).context("ack_val_job")?;
    Ok(())
}

/// Background task to monitor block updates and update simulator
async fn run_block_monitor(
    simulator: Arc<SimulatorManager>,
    fork_url: String,
) -> Result<()> {
    use tokio::time::{sleep, Duration};

    let provider = ethers::providers::Provider::<ethers::providers::Http>::try_from(fork_url.as_str())
        .context("failed to create provider for block monitoring")?;

    info!("block monitor started");

    loop {
        match provider.get_block_number().await {
            Ok(block) => {
                let block_num = block.as_u64();
                simulator.update_network_block(block_num);
            }
            Err(e) => {
                warn!(error = %e, "failed to fetch block number");
            }
        }

        sleep(Duration::from_secs(2)).await;
    }
}

fn now_ms() -> i128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    dur.as_millis() as i128
}
