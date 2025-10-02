use std::sync::Arc;
use anyhow::Result;
use tracing::info;
// use sniper_state::{SharedState, Imminent, RouterKind, now_ms};

use watcher::rechecker;

#[tokio::main]
async fn main() -> Result<()> {
    metrics::init_tracing();
    let cfg = config::load_chain_cfg("configs/eth/app.sepolia.eth.yaml")?;
    info!("🚀 pair-watcher-eth starting");
    info!("chain_id={} ws={} http={}", cfg.chain_id, cfg.ws, cfg.http);

    // shared state
    let state = sniper_state::SharedState::new();

    // stores / analytics
    let hot = Arc::new(storage_hot::HotStore::new_default()?);
    // let _analytics = storage_analytics::start_writer().await?;

    // watcher (pair/pool subscriptions → enqueue validation jobs)
    let _watch = watcher::start(cfg.clone(), state.clone(), hot.clone()).await?;

    // positions (stub)
    let _pos_mgr = positions::start_manager().await?;

    // API (in-memory views)
    api::start_server(cfg.api.bind.clone(), state.clone()).await?;

    // HONEYPOT client (for rechecker/validator)
    let hp_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(cfg.validator.timeout_ms))
        .build()?;

    // Rechecker (optional)
    if let Some(recfg) = &cfg.rechecker {
        if recfg.enabled {
            rechecker::start_rechecker(
                recfg.clone(),
                cfg.validator.advanced.clone(),
                state.clone(),
                hp_client.clone(),
            ).await?;
        }
    }

    // simple GC loop
    tokio::spawn({
        let state = state.clone();
        let gc_every = std::time::Duration::from_secs(cfg.watcher.gc_interval_secs);
        async move {
            loop {
                let now = sniper_state::now_ms();
                let c = state.gc_candidates(now);
                let a = state.gc_armed(now);
                if c + a > 0 {
                    tracing::debug!(candidates_removed = c, armed_removed = a, "GC sweep");
                }
                tokio::time::sleep(gc_every).await;
            }
        }
    });

    tokio::signal::ctrl_c().await?;
    Ok(())
}
