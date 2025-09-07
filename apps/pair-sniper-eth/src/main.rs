use anyhow::Result;
use tracing::info;


#[tokio::main]
async fn main() -> Result<()> {
    metrics::init_tracing();
    let cfg = config::load_chain_cfg("configs/eth/app.eth.yaml")?;
    info!("🚀 pair-sniper-eth starting");
    info!("chain_id={} ws={} http={}", cfg.chain_id, cfg.ws, cfg.http);

    let state = sniper_state::SharedState::new();

    let _hot = storage_hot::HotStore::new_default()?;
    let _analytics = storage_analytics::start_writer().await?;

    // pass state to watcher + api
    let _watch = watcher::start(cfg.clone(), state.clone()).await?;
    let _pos_mgr = positions::start_manager().await?;
    api::start_server(cfg.api.bind.clone(), state.clone()).await?;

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
