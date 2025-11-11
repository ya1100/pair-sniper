use anyhow::{Context, Result};
use std::{sync::Arc, time::Duration};
use tokio::{task::JoinSet, time::sleep};
use tracing::{debug, error, info, warn};

use ethers::providers::{Http, Provider};

use storage_hot::{
    HotStore, ValidationJob, ValidationResult, TradeJob, PairSource, TradeSide,
};

use sniper_config::AppCfg;

// bring in the hot-only validator
// use crate::checks::{validate_job, Decision};
use crate::{validate_job, Decision};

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

/// Start the background validator worker (HOT checks only).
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

    let worker_task = tokio::spawn({
        let hot = hot.clone();
        let cfg = cfg.clone();
        let provider = provider.clone();
        let app_cfg = app_cfg.clone();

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

                            set.spawn(async move {
                                let _permit = permit;
                                if let Err(e) =
                                    handle_one(&hot, &cfg, &provider, &app_cfg, &key, &job).await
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

                                    set.spawn(async move {
                                        let _permit = permit;
                                        if let Err(e) = handle_one(&hot, &cfg, &provider, &app_cfg, &key, &job).await {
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
) -> Result<()> {
    debug!(?job.pair, ?job.token, "validator-worker: handling job");

    let token = job
        .token
        .ok_or_else(|| anyhow::anyhow!("ValidationJob missing token"))?;

    // ---- Run HOT validation ----
    let eng = validate_job(provider.clone(), app_cfg, job).await?;

    // Map EngineResult -> ValidationResult (current schema)
    let res = ValidationResult {
        ok: matches!(eng.decision, Decision::ProbeBuy | Decision::FullBuy),
        reason: match &eng.decision {
            Decision::Reject { reason } => Some(reason.clone()),
            _ => None,
        },
        // basic_ok: None,
        // adv_ok: None,
        risk_level: Some(eng.total_score as u32),
        is_honeypot: None,
        simulation_success: Some(matches!(eng.decision, Decision::ProbeBuy | Decision::FullBuy)),
        liquidity_eth: eng.liq_eth,
        liquidity_usd: None,
    };

    // info!(
    //     pair=?job.pair,
    //     token=?token,
    //     ok=?res.ok,
    //     reason=?res.reason,
    //     liq_eth=?res.liquidity_eth,
    //     price_impact_pct=?eng.price_impact_pct,
    //     est_tax_pct=?eng.est_tax_pct,
    //     "validator: storing validation result"
    // );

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
                buy_amount_eth: None, // trader module can default from config
                strategy: None,
                source: job.source.unwrap_or(PairSource::WatcherV2),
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

fn now_ms() -> i128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    dur.as_millis() as i128
}
