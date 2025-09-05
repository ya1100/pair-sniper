use anyhow::Result;
use tracing::info;

#[tokio::main]
async fn main() -> Result<()> {
    metrics::init_tracing();

    let cfg = config::load_chain_cfg("configs/eth/app.eth.yaml")?;
    info!("🚀 pair-sniper-eth starting");
    info!("chain_id={} ws={} http={}", cfg.chain_id, cfg.ws, cfg.http);

    // Wire minimal tasks (stubs compile; fill implementations incrementally)
    let _hot = storage_hot::HotStore::new_default()?;
    let _analytics = storage_analytics::start_writer().await?;

    let _watch = watcher::start(cfg.clone()).await?;
    let _pos_mgr = positions::start_manager().await?;

    // Start HTTP status server (don’t start twice)
    api::start_server(cfg.api.bind.clone()).await?;

    // Wait for Ctrl-C
    tokio::signal::ctrl_c().await?;
    Ok(())
}
