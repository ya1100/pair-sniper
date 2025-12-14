use anyhow::{Context, Result};
use alloy_primitives::Address as AlloyAddress;
use ethers::providers::Middleware;
use storage_hot::{PairInfo, ValidationJob, PairSource, PairStatus, WethSide, HotStore};
use ethers::prelude::*;
use serde::Deserialize;
use std::sync::Arc;
use tracing::{debug, info, warn};

#[derive(Debug, Clone, Deserialize)]
pub struct ScannerCfg {
    pub enabled: bool,
    pub confirmations: u64,        // e.g., 2
    pub swap_window_blocks: u64,   // 0 => same block only
    pub min_liquidity_eth: f64,    // e.g., 0.5
    pub concurrency_checks: usize, // e.g., 6
    pub timeout_ms_check: u64,     // e.g., 300
    pub log_http: String,
    pub read_http: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouterKind {
    V2,
    V3,
}

#[derive(Debug, Clone)]
pub struct Factories {
    pub univ2_factory: AlloyAddress,
    pub univ3_factory: AlloyAddress,
}

#[derive(Debug, Clone)]
pub struct Deps {
    pub chain_id: u64,
    pub storage: HotStore,
    pub weth: AlloyAddress,
    pub factories: Factories,
}

abigen!(UniV2Pair, r#"[
    function getReserves() view returns (uint112,uint112,uint32)
    function token0() view returns (address)
    function token1() view returns (address)
]"#);

abigen!(UniV3Pool, r#"[
    function liquidity() view returns (uint128)
    function token0() view returns (address)
    function token1() view returns (address)
]"#);

const TOPIC_V2_PAIR_CREATED: H256 = H256([
    0x0d, 0x36, 0x48, 0xbd, 0x0f, 0x6b, 0xa8, 0x01,
    0x34, 0xa3, 0x3b, 0xa9, 0x27, 0x5a, 0xc5, 0x85,
    0xd9, 0xd3, 0x15, 0xf0, 0xad, 0x83, 0x55, 0xcd,
    0xde, 0xfd, 0xe3, 0x1a, 0xfa, 0x28, 0xd0, 0xe9,
]);

const TOPIC_V3_POOL_CREATED: H256 = H256([
    0x78,0x3c,0xca,0x1c,0x0a,0x2c,0x0f,0x49,0xb6,0x74,0x49,0x06,0xb1,0xca,0xa6,0xb9,
    0x7b,0x73,0x2b,0x28,0x4c,0xa4,0xa2,0xb5,0x68,0xd3,0xf3,0x0f,0x3b,0x01,0x01,0xfc,
]); // keccak("PoolCreated(address,address,uint24,int24,address)") - THIS IS CORRECT

const TOPIC_V2_SWAP: H256 = H256([
    0xd7,0x8a,0xd9,0x5f,0xa4,0x6c,0x99,0x4b,0x6c,0x6e,0x8c,0x47,0x39,0x76,0x4c,0xf5,
    0x10,0x41,0x78,0xf5,0xe3,0x52,0x4e,0x77,0xf1,0x25,0x2e,0x87,0xa9,0x6a,0x96,0xc8,
]); // keccak("Swap(address,uint256,uint256,uint256,uint256,address)")

const TOPIC_V3_SWAP: H256 = H256([
    0xc4,0x2f,0x5b,0x89,0x10,0xac,0x96,0x54,0xad,0x2b,0x86,0x14,0x90,0x5a,0x6a,0xd5,
    0x30,0xf3,0xe1,0x3b,0xd6,0xf3,0xe7,0xdc,0xf5,0x3c,0x88,0xcd,0x22,0xf7,0x4f,0x05,
]); // keccak("Swap(address,address,int256,int256,uint160,uint128,int24)")

pub async fn start(cfg: ScannerCfg, deps: Deps) -> Result<()> {
    if !cfg.enabled {
        info!("scanner: disabled");
        return Ok(());
    }

    let http_logs = Provider::<Http>::try_from(cfg.log_http.clone())?;
    let http_reads = Provider::<Http>::try_from(cfg.read_http.clone())?.interval(std::time::Duration::from_millis(20));
    let http_logs = Arc::new(http_logs);
    let http_reads = Arc::new(http_reads);

    let mut last_scanned: Option<U64> = None;
    let min_eth = cfg.min_liquidity_eth;

    info!("scanner: starting block scanning loop");

    loop {
        let head = match http_logs.get_block_number().await {
            Ok(block) => block,
            Err(e) => {
                warn!("scanner: failed to get block number: {}", e);
                tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
                continue;
            }
        };

        let start = match last_scanned {
            None => head.saturating_sub(cfg.confirmations.into()),
            Some(prev) => (prev + 1).min(head.saturating_sub(cfg.confirmations.into())),
        };
        let end = head.saturating_sub(cfg.confirmations.into());

        // Check if there are actually new blocks to scan
        if start > end {
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            continue;
        }

        // Check if we have new blocks compared to what we last scanned
        let has_new_blocks = match last_scanned {
            None => true, // First run, always scan
            Some(last) => start > last, // Only if start is beyond what we last scanned
        };

        if !has_new_blocks {
            // No new blocks to scan, just wait
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            continue;
        }

        // Log the scanning activity
        let blocks_to_scan = end.as_u64().saturating_sub(start.as_u64()) + 1;
        if blocks_to_scan == 1 {
            info!("scanner: scanning block {}", start);
        } else {
            info!("scanner: scanning blocks {} to {} ({} blocks)", start, end, blocks_to_scan);
        }

        // Scan the blocks
        for b in start.as_u64()..=end.as_u64() {
            if let Err(e) = scan_block(b, &cfg, &deps, http_logs.clone(), http_reads.clone(), min_eth).await {
                warn!("scanner: error scanning block {}: {}", b, e);
            }
            last_scanned = Some(U64::from(b));
        }

        // Short sleep before next iteration
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}



async fn scan_block(
    block: u64,
    cfg: &ScannerCfg,
    deps: &Deps,
    http_logs: Arc<Provider<Http>>,
    http_reads: Arc<Provider<Http>>,
    min_eth: f64,
) -> Result<()> {
    use ethers::types::Filter;

    debug!("scanner: scanning block {} for events", block);

    // V2 PairCreated (factory-only, topic0, exact block)
    let v2_logs = http_logs
        .get_logs(
            &Filter::new()
                .address(H160::from_slice(deps.factories.univ2_factory.as_slice()))
                .topic0(TOPIC_V2_PAIR_CREATED)
                .from_block(block)
                .to_block(block),
        )
        .await
        .context("getLogs v2 PairCreated")?;

    // V3 PoolCreated
    let v3_logs = http_logs
        .get_logs(
            &Filter::new()
                .address(H160::from_slice(deps.factories.univ3_factory.as_slice()))
                .topic0(TOPIC_V3_POOL_CREATED)
                .from_block(block)
                .to_block(block),
        )
        .await
        .context("getLogs v3 PoolCreated")?;

    debug!("scanner: block {} - found {} V2 logs, {} V3 logs", block, v2_logs.len(), v3_logs.len());

    // Process V2
    for lg in v2_logs {
        if let Some((token0, token1, pair)) = decode_v2_pair_created(&lg) {
            info!(block, token0=?token0, token1=?token1, pair=?pair, "scanner: V2 candidate identified, checking liquidity");

            let (is_weth_pair, non_weth, weth_side) = weth_filter(token0, token1, deps.weth);
            if !is_weth_pair { 
                debug!(token0=?token0, token1=?token1, "scanner: skipping non-WETH pair");
                continue; 
            }

            // Try multiple times to catch liquidity being added
            // temp fix, I might be missing something here and need to enhance this logic later
            for attempt in 0..10 {
                if attempt > 0 {
                    // Wait before retrying (liquidity might be added in next tx/block)
                    tokio::time::sleep(tokio::time::Duration::from_millis(100 * attempt)).await;
                }

                if let Some(liq) = v2_liquidity_eth(http_reads.clone(), pair, token0, token1, deps.weth).await {
                    if liq > 0.0 {
                        break;
                    }
                }
            }


            // quick on-chain liquidity check
            if let Some(liq_eth) = v2_liquidity_eth(http_reads.clone(), pair, token0, token1, deps.weth).await {
                info!(block, liq_eth=?liq_eth, token1=?token1, pair=?pair, "scanner: V2 liquidity");

                if liq_eth >= min_eth {

                    let token_deployer_opt: Option<ethers::types::H160> = match lg.transaction_hash {
                        Some(tx_hash) => {
                            match http_logs.get_transaction(tx_hash).await? {
                                Some(tx) => Some(tx.from),
                                None => {
                                    warn!(?tx_hash, "scanner: tx not found for PairCreated; token_deployer unavailable");
                                    None
                                }
                            }
                        }
                        None => {
                            warn!("scanner: PairCreated log missing transaction_hash; token_deployer unavailable");
                            None
                        }
                    };

                    info!(block, pair=?pair, token_deployer=?token_deployer_opt, "scanner: resolved token_deployer");

                    // optional first-swap check (same block)
                    let swapped = if cfg.swap_window_blocks == 0 {
                        saw_swap_in_block(http_logs.clone(), pair, block, RouterKind::V2).await?
                    } else { 
                        debug!("scanner: skipping swap check due to swap_window_blocks > 0");
                        true 
                    };

                    if swapped {
                        debug!(block, pair=?pair, "scanner: about to enqueue validation");
                        if let Err(e) = enqueue_validation(
                            block,
                            token0,
                            token1,
                            pair,
                            non_weth,
                            weth_side,
                            RouterKind::V2,
                            "scanner",
                            liq_eth,
                            token_deployer_opt,
                            deps).await {
                            warn!(error=%e, block, pair=?pair, "scanner: failed to enqueue validation");
                        } else {
                            info!(block, pair=?pair, non_weth=?non_weth, liq_eth, "scanner: V2 candidate queued");
                        }
                    } else {
                        debug!(block, pair=?pair, "scanner: no swap found in block, skipping");
                    }
                } else {
                    debug!(block, pair=?pair, liq_eth, min_eth, "scanner: liquidity below minimum threshold");
                }
            } else {
                debug!(block, pair=?pair, "scanner: failed to get liquidity");
            }
        }
    }

    // TODO: Enhance v3 logic
    // Process V3
    // for lg in v3_logs {
    //     if let Some((token0, token1, fee, pool)) = decode_v3_pool_created(&lg) {
    //         let (is_weth_pair, non_weth, weth_side) = weth_filter(token0, token1, deps.weth);
    //         if !is_weth_pair { continue; }
    //
    //         if let Some(liq_eth) = v3_liquidity_any(http_reads.clone(), pool).await {
    //             if liq_eth > 0.0 && liq_eth >= min_eth {
    //                 let swapped = if cfg.swap_window_blocks == 0 {
    //                     saw_swap_in_block(http_logs.clone(), pool, block, RouterKind::V3).await?
    //                 } else { true };
    //
    //                 if swapped {
    //                     enqueue_validation(block, token0, token1, pool, non_weth, weth_side, RouterKind::V3, "scanner", liq_eth, deps).await?;
    //                     info!(block, pool=?pool, fee, non_weth=?non_weth, liq_eth, "scanner: V3 candidate queued");
    //                 }
    //             }
    //         }
    //     }
    // }

    Ok(())
}

// -------- decode helpers --------
fn decode_v2_pair_created(lg: &Log) -> Option<(H160, H160, H160)> {
    if lg.topics.len() < 3 || lg.topics[0] != TOPIC_V2_PAIR_CREATED { return None; }
    let t0 = H160::from_slice(&lg.topics[1].as_bytes()[12..]);
    let t1 = H160::from_slice(&lg.topics[2].as_bytes()[12..]);
    if lg.data.0.len() < 64 { return None; }
    let pair = H160::from_slice(&lg.data.0[12..32]);
    Some((t0, t1, pair))
}

// for v3 enhancement
// fn decode_v3_pool_created(lg: &Log) -> Option<(H160, H160, u32, H160)> {
//     if lg.topics.len() < 4 || lg.topics[0] != TOPIC_V3_POOL_CREATED { return None; }
//     let t0 = H160::from_slice(&lg.topics[1].as_bytes()[12..]);
//     let t1 = H160::from_slice(&lg.topics[2].as_bytes()[12..]);
//     let fee = U256::from_big_endian(lg.topics[3].as_bytes()).as_u32();
//     if lg.data.0.len() < 64 { return None; }
//     // skip tickSpacing (first 32); pool at the tail 20 bytes of second slot
//     let pool = H160::from_slice(&lg.data.0[44..64]);
//     Some((t0, t1, fee, pool))
// }

fn weth_filter(t0: H160, t1: H160, weth: AlloyAddress) -> (bool, H160, Option<WethSide>) {
    let w = H160::from_slice(weth.as_slice());
    if t0 == w {
        (true, t1, Some(WethSide::Token0))
    } else if t1 == w {
        (true, t0, Some(WethSide::Token1))
    } else {
        (false, H160::zero(), None)
    }
}

// -------- on-chain hot --------
async fn v2_liquidity_eth(http_reads: Arc<Provider<Http>>, pair: H160, t0: H160, t1: H160, weth: AlloyAddress) -> Option<f64> {
    let pairc = UniV2Pair::new(pair, http_reads);
    if let Ok((r0, r1, _)) = pairc.get_reserves().call().await {
        let w = H160::from_slice(weth.as_slice());
        let weth_res = if t0 == w { r0 } else if t1 == w { r1 } else { return None };
        // convert to ETH as f64 (best-effort; no decimals here since WETH is 18)
        let wei: ethers::types::U256 = weth_res.into();
        let eth = wei.to_string().parse::<f64>().ok()? / 1e18_f64;
        return Some(eth);
    }
    None
}

// V3 enhancement
// async fn v3_liquidity_any(http_reads: Arc<Provider<Http>>, pool: H160) -> Option<f64> {
//     let poolc = UniV3Pool::new(pool, http_reads);
//     if let Ok(liq) = poolc.liquidity().call().await {
//         // v3's liquidity is not directly ETH; treat >0 as positive and return a dummy small >0 value
//         if liq > u128::try_from(U256::zero()).unwrap() { return Some(0.1); } // Return a reasonable default
//     }
//     None
// }

async fn saw_swap_in_block(http_logs: Arc<Provider<Http>>, addr: H160, block: u64, kind: RouterKind) -> Result<bool> {
    let topic = match kind { RouterKind::V2 => TOPIC_V2_SWAP, RouterKind::V3 => TOPIC_V3_SWAP };
    let logs = http_logs.get_logs(
        &ethers::types::Filter::new()
            .address(addr)
            .topic0(topic)
            .from_block(block).to_block(block)
    ).await?;
    Ok(!logs.is_empty())
}

// -------- enqueue job --------
async fn enqueue_validation(
    created_block: u64,
    token0: H160,
    token1: H160,
    pair_or_pool: H160,
    non_weth: H160,
    weth_side: Option<WethSide>,
    _kind: RouterKind,
    _reason: &str,
    _liq_eth: f64,
    token_deployer: Option<H160>,
    deps: &Deps
) -> Result<()> {
    let pair_ax = AlloyAddress::from_slice(pair_or_pool.as_bytes());
    let token0_ax = AlloyAddress::from_slice(token0.as_bytes());
    let token1_ax = AlloyAddress::from_slice(token1.as_bytes());
    let non_weth_ax = AlloyAddress::from_slice(non_weth.as_bytes());
    let token_deployer_ax = token_deployer.map(|addr| AlloyAddress::from_slice(addr.as_bytes()));

    let pair_info = PairInfo::new(
        token0_ax,
        token1_ax,
        weth_side,
        created_block,
        now_ms(),
        PairSource::Scanner,
        PairStatus::New,
    );

    let _new = deps.storage.put_pair_if_absent(
        deps.chain_id,
        pair_ax,
        &pair_info
    )?;

    // Use the same approach as watcher - handle the enqueuing more gracefully
    match deps.storage.mark_val_seen_if_new(deps.chain_id, pair_ax)? {
        true => {
            let job = ValidationJob::new(
                now_ms(),
                pair_ax,
                Some(non_weth_ax),
                Some(PairSource::Scanner),
                Some(created_block),
                token_deployer_ax,
            );

            if let Err(e) = deps.storage.enqueue_val_job(deps.chain_id, &job) {
                warn!(error=%e, pair=?pair_or_pool, "scanner: failed to enqueue validation job");
                return Err(e.into());
            } else {
                info!(pair=?pair_or_pool, token=?non_weth, "scanner: enqueued validation job");
            }
        }
        false => {
            debug!(?pair_or_pool, "scanner: validation already queued");
        }
    }

    Ok(())
}

fn now_ms() -> i128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    dur.as_millis() as i128
}