use anyhow::Result;
use tracing::info;

#[tokio::main]
async fn main() -> Result<()> {
    metrics::init_tracing();
    let cfg = config::load_chain_cfg("configs/base/app.base.yaml")?;
    info!("🚀 pair-sniper-base starting");
    info!("chain_id={} ws={} http={}", cfg.chain_id, cfg.ws, cfg.http);
    tokio::signal::ctrl_c().await?;
    Ok(())
}