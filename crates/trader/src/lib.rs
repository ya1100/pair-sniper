
mod gas;
mod sell;
mod buy;
pub mod position_manager;

use std::{sync::Arc};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use alloy_primitives::Address as AlloyAddress;
use ethers::middleware::{NonceManagerMiddleware, SignerMiddleware};
use ethers::prelude::{Http, LocalWallet, Provider};
use storage_hot::{HotStore};
pub use gas::{GasCfg, GasOptimizer, GasParams};
pub use buy::start_buy_worker;
pub use sell::start_sell_worker;

pub use position_manager::{
    PositionManager,
    PositionManagerCfg,
    Deps,
    start_position_manager,
};

/// Minimal runtime config passed from the app.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TraderCfg {
    pub http_send: String,
    pub private_key_env: String,
    pub slippage_bps: u16,
    pub buy_amount_eth: f64,
    pub deadline_secs: u64,
    pub max_retries: u8,
    pub gas_reserve_eth: f64,
    pub amount_eth_per_trade: f64,
    pub whitelist_enabled: bool,
    pub whitelisted_tokens: Vec<String>,
    pub gas: GasCfg,
}

/// Router addresses we need (MVP = only V2).
#[derive(Clone)]
pub struct RoutersCfg {
    pub weth: AlloyAddress,
    pub uniswap_v2_router02: AlloyAddress,
}

#[derive(Clone)]
pub struct TraderDeps {
    pub analytics: std::sync::Arc<storage_analytics::Analytics>,
    pub notifier: Option<std::sync::Arc<notification::NotificationService>>,
}


/// Start the trader worker loop.
pub async fn start_worker(
    chain_id: u64,
    cfg: TraderCfg,
    routers: RoutersCfg,
    hot: Arc<HotStore>,
    deps: TraderDeps,
    shared_client: Option<Arc<NonceManagerMiddleware<SignerMiddleware<Provider<Http>, LocalWallet>>>>,
) -> Result<()> {
    buy::start_buy_worker(chain_id, cfg, routers, hot, deps, sniper_state::SharedState::new(), shared_client).await
}
