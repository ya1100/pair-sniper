
use anyhow::Result;
use tracing::info;
// use alloy_primitives::Address;

#[tokio::main]
async fn main() -> Result<()> {
    // metrics::init_tracing();
    // //
    // let cfg = config::load_chain_cfg("configs/eth/app.eth.yaml")?;
    // let routers_cfg = config::load_routers_cfg("configs/eth/routers.mainnet.yaml")?;
    //
    // info!("🚀 pair-scanner-eth starting");
    // info!("chain_id={} ws={} http={}", cfg.chain_id, cfg.ws, cfg.http);
    //
    // // Parse addresses from config
    // let weth_addr: Address = routers_cfg.weth
    //     .parse()
    //     .map_err(|e| anyhow::anyhow!("Failed to parse WETH address: {}", e))?;
    //
    // let univ2_factory_addr: Address = routers_cfg.uniswap_v2.factory
    //     .parse()
    //     .map_err(|e| anyhow::anyhow!("Failed to parse Uniswap V2 factory address: {}", e))?;
    //
    // let univ3_factory_addr: Address = routers_cfg.uniswap_v3.factory
    //     .parse()
    //     .map_err(|e| anyhow::anyhow!("Failed to parse Uniswap V3 factory address: {}", e))?;
    //
    // info!(
    //     weth = %weth_addr,
    //     univ2_factory = %univ2_factory_addr,
    //     univ3_factory = %univ3_factory_addr,
    //     "Loaded router configuration"
    // );
    //
    // let scanner_cfg = block_scanner::ScannerCfg {
    //     enabled: true,
    //     confirmations: 0,
    //     swap_window_blocks: 0,
    //     min_liquidity_eth: 0.5,
    //     concurrency_checks: 6,
    //     timeout_ms_check: 300,
    //     log_http: cfg.http.clone(),
    //     read_http: cfg.http.clone(),
    // };
    //
    // let storage = storage_hot::HotStore::new_default()?;
    //
    // let factories = block_scanner::Factories {
    //     univ2_factory: univ2_factory_addr,
    //     univ3_factory: univ3_factory_addr,
    // };
    //
    // let deps = block_scanner::Deps {
    //     chain_id: cfg.chain_id,
    //     storage,
    //     weth: weth_addr,
    //     factories,
    // };
    //
    info!("scanner: configuration loaded, starting scan loop...");
    //
    // // Start the scanner
    // block_scanner::start(scanner_cfg, deps).await?;
    //
    Ok(())
}