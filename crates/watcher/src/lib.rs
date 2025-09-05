use anyhow::Result;
use tracing::info;

pub async fn start(_cfg: sniper_config::AppCfg) -> Result<()> {
    info!("watcher: (stub) subscribing to PairCreated and pending add-liquidity");
    Ok(())
}