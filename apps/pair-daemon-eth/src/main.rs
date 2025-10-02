use anyhow::Result;
use std::sync::Arc;
use alloy_primitives::Address;
use tracing::{info, warn};

use sniper_config::{load_chain_cfg, load_routers_cfg};
use sniper_state::SharedState;

use sniper_block_scanner as block_scanner;
use sniper_watcher as watcher;
use validator::start_validator_worker;
use sniper_trader::{start_worker as start_trader_worker, TraderCfg, RoutersCfg, GasCfg};

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string())
        )
        .init();

    info!("🚀 pair-daemon-eth starting (combined scanner + watcher)");

    // Load configuration
    // let app_cfg = load_chain_cfg("configs/eth/app.sepolia.eth.yaml")?;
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

    let univ3_factory_addr: Address = routers_cfg.uniswap_v3.factory
        .parse()
        .map_err(|e| anyhow::anyhow!("Failed to parse Uniswap V3 factory address: {}", e))?;

    info!(
        chain_id = app_cfg.chain_id,
        ws = %app_cfg.ws,
        http = %app_cfg.http,
        "daemon configuration loaded"
    );

    // Create shared state (in-memory candidates, armed tokens, etc.)
    let shared_state = SharedState::new();

    // Connect to analytics database (migrations should be run separately)
    let analytics = Arc::new(storage_analytics::Analytics::connect_from_env().await?);
    info!("analytics: connected to postgres");

    // API (in-memory views)
    api::start_server(app_cfg.api.bind.clone(), shared_state.clone()).await?;

    // Create hot storage (shared validation queue)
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
    info!("starting watcher...");
    watcher::start(app_cfg.clone(), shared_state.clone(), hot_store.clone()).await?;
    info!("watcher subscriptions established");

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

    // Start trader worker
    let trader_task = {
        let cfg = app_cfg.clone();
        let hot = hot_store.clone();
        let trader_deps = sniper_trader::TraderDeps { analytics: analytics.clone() };

        tokio::spawn(async move {
            info!("starting trader worker...");

            // Convert config GasCfg to trader GasCfg
            let gas_config = GasCfg {
                strategy: cfg.trader.gas.strategy.clone(),
                max_base_fee_gwei: cfg.trader.gas.max_base_fee_gwei,
                priority_fee_gwei: cfg.trader.gas.priority_fee_gwei,
                base_fee_multiplier: cfg.trader.gas.base_fee_multiplier,
                gas_limit: cfg.trader.gas.gas_limit,
                gas_limit_buffer_pct: cfg.trader.gas.gas_limit_buffer_pct,
            };

            let trader_cfg = TraderCfg {
                http_send: cfg.http.clone(),
                private_key_env: cfg.trader.private_key_env.clone(),
                slippage_bps: cfg.trader.slippage_bps,
                buy_amount_eth: cfg.trader.buy_amount_eth,
                deadline_secs: cfg.trader.deadline_secs,
                max_retries: cfg.trader.max_retries,
                gas_reserve_eth: cfg.trader.gas_reserve_eth,
                amount_eth_per_trade: cfg.trader.amount_eth_per_trade,
                gas: gas_config,
            };

            let router_cfg = RoutersCfg {
                weth: weth_addr,
                uniswap_v2_router02: univ2_router_addr,
            };

            if let Err(e) = start_trader_worker(cfg.chain_id, trader_cfg, router_cfg, hot, trader_deps).await {
                warn!(error = %e, "trader worker stopped with error");
            }
        })
    };

    // Periodic cleanup for in-memory state
    let cleanup_task = {
        let state = shared_state.clone();

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(60));

            loop {
                interval.tick().await;
                let now = sniper_state::now_ms();

                let candidates_cleaned = state.gc_candidates(now);
                let armed_cleaned = state.gc_armed(now);

                if candidates_cleaned > 0 || armed_cleaned > 0 {
                    info!(
                        candidates_cleaned,
                        armed_cleaned,
                        "cleaned up expired entries"
                    );
                }
            }
        })
    };

    info!("all components started - daemon running");

    // Wait for all tasks
    tokio::select! {
        result = scanner_task => {
            warn!("scanner task completed: {:?}", result);
        }
        result = validator_task => {
            warn!("validator task completed: {:?}", result);
        }
        result = trader_task => {
            warn!("trader task completed: {:?}", result);
        }
        result = cleanup_task => {
            warn!("cleanup task completed: {:?}", result);
        }
        _ = tokio::signal::ctrl_c() => {
            info!("received CTRL+C, shutting down");
        }
    }

    info!("pair-daemon-eth shutting down");
    Ok(())
}