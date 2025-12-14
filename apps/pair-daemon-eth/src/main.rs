use anyhow::Result;
use std::sync::Arc;
use alloy_primitives::Address;
use tracing::{info, warn, error};

use sniper_config::{load_chain_cfg, load_routers_cfg};
use sniper_state::SharedState;

use sniper_block_scanner as block_scanner;
use sniper_watcher as watcher;
use validator::start_validator_worker;
use sniper_notification::NotificationService;
use ethers::prelude::*;
use ethers::middleware::{NonceManagerMiddleware, SignerMiddleware};

use sniper_trader::{
    start_buy_worker,
    start_sell_worker,
    start_position_manager,
    TraderCfg, GasCfg, RoutersCfg,
    PositionManagerCfg,
    Deps as PMDeps,
};


#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string())
        )
        .init();

    info!("🚀 pair-daemon-eth starting (combined scanner + watcher)");

    // let app_cfg = load_chain_cfg("configs/eth/app.sepolia.eth.yaml")?;
    // let routers_cfg = load_routers_cfg("configs/eth/routers.sepolia.yaml")?;
    let app_cfg = load_chain_cfg("configs/eth/app.mainnet.eth.yaml")?;
    let routers_cfg = load_routers_cfg("configs/eth/routers.mainnet.yaml")?;

    let weth_addr: Address = routers_cfg.weth
        .parse()
        .map_err(|e| anyhow::anyhow!("Failed to parse WETH address: {}", e))?;

    let univ2_factory_addr: Address = routers_cfg.uniswap_v2.factory
        .parse()
        .map_err(|e| anyhow::anyhow!("Failed to parse Uniswap V2 factory address: {}", e))?;

    let univ3_factory_addr: Address = routers_cfg.uniswap_v3.factory
        .parse()
        .map_err(|e| anyhow::anyhow!("Failed to parse Uniswap V3 factory address: {}", e))?;

    let univ2_router_addr: Address = routers_cfg.routers.uniswap_v2_router02
        .parse()
        .map_err(|e| anyhow::anyhow!("Failed to parse Uniswap V2 router address: {}", e))?;

    let notifier = if let Some(ref notification_config) = app_cfg.notification {
        Some(Arc::new(NotificationService::new(notification_config.clone())?))
    } else {
        None
    };
    
    info!(
        chain_id = app_cfg.chain_id,
        ws = %app_cfg.ws,
        http = %app_cfg.http,
        "daemon configuration loaded"
    );

    // ========== CREATE SHARED WALLET CLIENT ==========
    info!("🔑 Creating shared wallet client for buy/sell workers...");

    let pk_hex: String = app_cfg.trader.private_key_env.clone();
    let wallet: LocalWallet = pk_hex.parse::<LocalWallet>()?
        .with_chain_id(app_cfg.chain_id);
    let wallet_address = wallet.address();

    let provider = Provider::<Http>::try_from(app_cfg.http.clone())?
        .interval(std::time::Duration::from_millis(200));

    let signer_client = SignerMiddleware::new(provider, wallet);
    let nonce_managed_client = NonceManagerMiddleware::new(signer_client, wallet_address);
    let shared_client = Arc::new(nonce_managed_client);

    info!("✅ Shared wallet client initialized: {:?}", wallet_address);


    let shared_state = SharedState::new();

    let analytics = Arc::new(storage_analytics::Analytics::connect_from_env().await?);
    info!("analytics: connected to postgres");

    api::start_server(app_cfg.api.bind.clone(), shared_state.clone()).await?;

    let hot_store = Arc::new(storage_hot::HotStore::new_default()?);
    info!("hot storage opened at: data/");

    // Start both scanner and watcher concurrently, sharing the same validation queue
    let scanner_task = {
        let cfg = app_cfg.clone();
        let storage = hot_store.clone();

        let scfg = block_scanner::ScannerCfg {
            enabled: app_cfg.scanner.enabled,
            confirmations: app_cfg.scanner.confirmations,
            swap_window_blocks: app_cfg.scanner.swap_window_blocks,
            min_liquidity_eth: app_cfg.scanner.min_liquidity_eth,
            concurrency_checks: app_cfg.scanner.concurrency_checks,
            timeout_ms_check: app_cfg.scanner.timeout_ms_check,
            log_http: app_cfg.scanner.log_http.clone(),
            read_http: app_cfg.scanner.read_http.clone(),
        };

        let factories = block_scanner::Factories {
            univ2_factory: univ2_factory_addr,
            univ3_factory: univ3_factory_addr,
        };

        let deps = block_scanner::Deps {
            chain_id: cfg.chain_id,
            storage: (*storage).clone(),
            weth: weth_addr,
            factories,
        };

        tokio::spawn(async move {
            info!("starting block scanner...");
            if let Err(e) = block_scanner::start(scfg, deps).await {
                warn!(error = %e, "scanner task failed");
            }
        })
    };

    // Start watcher
    watcher::start(app_cfg.clone(), shared_state.clone(), hot_store.clone()).await?;

    // Start validation worker
    let validator_task = {
        let cfg = app_cfg.clone();
        let hot = hot_store.clone();

        tokio::spawn(async move {
            info!("starting validator worker...");
            if let Err(e) = start_validator_worker(hot, cfg).await {
                warn!(error = %e, "validator worker stopped with error");
            }
        })
    };

    // Build shared trader config and routers
    let gas_config = GasCfg {
        strategy: app_cfg.trader.gas.strategy.clone(),
        max_base_fee_gwei: app_cfg.trader.gas.max_base_fee_gwei,
        priority_fee_gwei: app_cfg.trader.gas.priority_fee_gwei,
        base_fee_multiplier: app_cfg.trader.gas.base_fee_multiplier,
        gas_limit: app_cfg.trader.gas.gas_limit,
        gas_limit_buffer_pct: app_cfg.trader.gas.gas_limit_buffer_pct,
    };

    let trader_cfg = TraderCfg {
        http_send: app_cfg.http.clone(),
        private_key_env: app_cfg.trader.private_key_env.clone(),
        slippage_bps: app_cfg.trader.slippage_bps,
        buy_amount_eth: app_cfg.trader.buy_amount_eth,
        deadline_secs: app_cfg.trader.deadline_secs,
        max_retries: app_cfg.trader.max_retries,
        gas_reserve_eth: app_cfg.trader.gas_reserve_eth,
        amount_eth_per_trade: app_cfg.trader.amount_eth_per_trade,
        whitelist_enabled: app_cfg.trader.whitelist_enabled,
        whitelisted_tokens: app_cfg.trader.whitelisted_tokens,
        gas: gas_config.clone(),
    };

    let router_cfg = RoutersCfg {
        weth: weth_addr,
        uniswap_v2_router02: univ2_router_addr,
    };

    let trader_deps = sniper_trader::TraderDeps {
        analytics: analytics.clone(),
        notifier
    };

    let buy_task = {
        let hot = hot_store.clone();
        let cfg = trader_cfg.clone();
        let routers = router_cfg.clone();
        let deps = trader_deps.clone();
        let state_clone = shared_state.clone();
        let client = shared_client.clone();
        let chain_id = app_cfg.chain_id;

        tokio::spawn(async move {
            info!("starting trader BUY worker...");
            if let Err(e) = start_buy_worker(
                chain_id,
                cfg.clone(),
                routers.clone(),
                hot.clone(),
                deps.clone(),
                state_clone,
                Some(client)
            ).await {
                error!(error=%e, "buy worker failed");
            }
        })
    };

    let pm_task = {
        let pm_cfg = PositionManagerCfg {
            http_read: app_cfg.position_manager.http_read.clone(),
            poll_interval_ms: app_cfg.position_manager.poll_interval_ms,
            max_concurrency: app_cfg.position_manager.max_concurrency,
            quote_eth: app_cfg.position_manager.quote_eth,
            tp_pct: app_cfg.position_manager.tp_pct,
            max_hold_time_secs: app_cfg.position_manager.max_hold_time_secs
        };
    
        let chain_id = app_cfg.chain_id.clone();
        let hot = hot_store.clone();
    
        let pm_deps = PMDeps {
            chain_id,
            hot: hot.clone(),
            routers: sniper_trader::position_manager::RoutersCfg {
                weth: router_cfg.weth,
                uniswap_v2_router02: router_cfg.uniswap_v2_router02,
            },
        };
    
        let state_clone = shared_state.clone();
    
        tokio::spawn(async move {
            info!("starting Position Manager (TP 10%)...");
            if let Err(e) = start_position_manager(
                pm_cfg,
                pm_deps,
                state_clone
            ).await {
                error!(error=%e, "position manager failed");
            }
        })
    };
    
    let sell_task = {
        let hot = hot_store.clone();
        let cfg = trader_cfg.clone();
        let routers = router_cfg.clone();
        let deps = trader_deps.clone();
        let state_clone = shared_state.clone();
        let client = shared_client.clone();
        let chain_id = app_cfg.chain_id.clone();
    
        tokio::spawn(async move {
            info!("starting SELL worker...");
            if let Err(e) = start_sell_worker(
                chain_id,
                cfg.clone(),
                routers.clone(),
                hot.clone(),
                deps.clone(),
                state_clone,
                Some(client)
            ).await {
                error!(error=%e, "sell worker failed");
            }
        })
    };

    info!("all components started - daemon running");

    tokio::select! {
        result = scanner_task => {
            warn!("scanner task completed: {:?}", result);
        }
        result = validator_task => {
            warn!("validator task completed: {:?}", result);
        }
        result = buy_task => {
            warn!("BUY worker completed: {:?}", result);
        }
        result = pm_task => {
            warn!("Position Manager completed: {:?}", result);
        }
        result = sell_task => {
            warn!("SELL worker completed: {:?}", result);
        }
        _ = tokio::signal::ctrl_c() => {
            info!("received CTRL+C, shutting down");
        }
    }

    info!("pair-daemon-eth shutting down");
    Ok(())

}