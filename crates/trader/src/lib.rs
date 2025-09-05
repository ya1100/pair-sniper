use anyhow::Result;
use tracing::info;

pub async fn buy_stub() -> Result<()> {
    info!("trader: (stub) sending buy");
    Ok(())
}