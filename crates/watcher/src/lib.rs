

use anyhow::{Context, Result};
use futures_util::StreamExt;
use ethers::providers::{Http, Middleware, Provider, Ws};
use ethers::types::{Address as EthersAddress, BlockNumber, Filter, H256, U256};
use tracing::{error, info};
use alloy_primitives::Address as AlloyAddress;


use sniper_config::{load_routers_cfg, AppCfg};
use sniper_state::{now_ms, Candidate, SharedState};
use storage_hot::{HotStore, ValidationJob, PairInfo, PairSource, WethSide};


use std::sync::Arc;

#[derive(Debug, Clone)]
struct PairCreated {
    token0: EthersAddress,
    token1: EthersAddress,
    pair: EthersAddress,
}

#[derive(Debug, Clone)]
struct PoolCreated {
    token0: EthersAddress,
    token1: EthersAddress,
    fee: u32,
    pool: EthersAddress,
}

impl PairCreated {
    // keccak256("PairCreated(address,address,address,uint256)")
    const PAIR_CREATED_TOPIC: H256 = H256([
        0x0d, 0x36, 0x48, 0xbd, 0x0f, 0x6b, 0xa8, 0x01,
        0x34, 0xa3, 0x3b, 0xa9, 0x27, 0x5a, 0xc5, 0x85,
        0xd9, 0xd3, 0x15, 0xf0, 0xad, 0x83, 0x55, 0xcd,
        0xde, 0xfd, 0xe3, 0x1a, 0xfa, 0x28, 0xd0, 0xe9,
    ]);

    fn decode_from_log(data: &[u8], topics: &[H256]) -> Option<Self> {
        if topics.len() < 3 || topics[0] != Self::PAIR_CREATED_TOPIC {
            return None;
        }
        let token0 = EthersAddress::from_slice(&topics[1].as_bytes()[12..]);
        let token1 = EthersAddress::from_slice(&topics[2].as_bytes()[12..]);

        if data.len() >= 64 {
            let pair = EthersAddress::from_slice(&data[12..32]);
            Some(Self { token0, token1, pair })
        } else {
            None
        }
    }
}

impl PoolCreated {
    // keccak256("PoolCreated(address,address,uint24,int24,address)")
    const POOL_CREATED_TOPIC: H256 = H256([
        0x78, 0x3c, 0xca, 0x1c, 0x0a, 0x2c, 0x0f, 0x49,
        0xb6, 0x74, 0x49, 0x06, 0xb1, 0xca, 0xa6, 0xb9,
        0x7b, 0x73, 0x2b, 0x28, 0x4c, 0xa4, 0xa2, 0xb5,
        0x68, 0xd3, 0xf3, 0x0f, 0x3b, 0x01, 0x01, 0xfc,
    ]);

    fn decode_from_log(data: &[u8], topics: &[H256]) -> Option<Self> {
        if topics.len() < 4 || topics[0] != Self::POOL_CREATED_TOPIC {
            return None;
        }

        let token0 = EthersAddress::from_slice(&topics[1].as_bytes()[12..]);
        let token1 = EthersAddress::from_slice(&topics[2].as_bytes()[12..]);
        let fee = U256::from_big_endian(&topics[3].as_bytes()).as_u32();

        if data.len() >= 64 {
            // skip tickSpacing (first 32 bytes) and get pool address (next 32 bytes)
            let pool = EthersAddress::from_slice(&data[44..64]);
            Some(Self { token0, token1, fee, pool })
        } else {
            None
        }
    }
}

pub async fn start(app_cfg: AppCfg, state: SharedState, hot: Arc<HotStore>) -> Result<()> {
    if !app_cfg.watcher.enabled {
        info!("watcher: disabled");
        return Ok(());
    }

    info!("starting watcher...");

    let routers = load_routers_cfg("configs/eth/routers.mainnet.yaml")?;
    // let routers = load_routers_cfg("configs/eth/routers.sepolia.yaml")?;
    
    let cand_ttl_ms = (app_cfg.watcher.candidate_ttl_secs as i128) * 1000;

    let v2_factory: EthersAddress = routers
        .uniswap_v2
        .factory
        .parse()
        .context("parsing uniswap_v2.factory address")?;
    let v3_factory: EthersAddress = routers
        .uniswap_v3
        .factory
        .parse()
        .context("parsing uniswap_v3.factory address")?;

    let weth_addr: EthersAddress = routers.weth.parse()?;

    // Providers
    let ws = Ws::connect(app_cfg.ws.clone())
        .await
        .with_context(|| format!("connecting WS {}", app_cfg.ws))?;
    let provider_v2 = Provider::new(ws);

    let http_provider = Provider::<Http>::try_from(app_cfg.http.clone())
        .context("building HTTP provider")?;

    // Create filters for both V2 and V3
    let v2_filter = Filter::new()
        .address(v2_factory)
        .topic0(PairCreated::PAIR_CREATED_TOPIC);

    let v3_filter = Filter::new()
        .address(v3_factory)
        .topic0(PoolCreated::POOL_CREATED_TOPIC);

    // Backfill (optional informational logging)
    let latest = http_provider.get_block_number().await.context("blockNumber")?;
    let from = latest.saturating_sub(5000.into());

    let v2_hist_filter = v2_filter
        .clone()
        .from_block(BlockNumber::Number(from))
        .to_block(BlockNumber::Number(latest));
    let v2_past = http_provider
        .get_logs(&v2_hist_filter)
        .await
        .context("get_logs v2 backfill")?;
    info!(count = v2_past.len(), "watcher: backfill found {} V2 PairCreated events", v2_past.len());

    let v3_hist_filter = v3_filter
        .clone()
        .from_block(BlockNumber::Number(from))
        .to_block(BlockNumber::Number(latest));
    let v3_past = http_provider
        .get_logs(&v3_hist_filter)
        .await
        .context("get_logs v3 backfill")?;
    info!(count = v3_past.len(), "watcher: backfill found {} V3 PoolCreated events", v3_past.len());

    info!("watcher: subscribing to V2 PairCreated and V3 PoolCreated events");

    // ── V2 subscription ─────────────────────────────────────────────────────────
    {
        let state = state.clone();
        let hot = hot.clone();
        let v2_filter = v2_filter.clone();
        let weth_addr = weth_addr;

        tokio::spawn(async move {
            let mut stream = match provider_v2.subscribe_logs(&v2_filter).await {
                Ok(stream) => stream,
                Err(e) => {
                    error!(error = %e, "failed to subscribe to V2 logs");
                    return;
                }
            };
            info!("watcher: successfully subscribed to V2 PairCreated logs");

            while let Some(log) = stream.next().await {
                if let Some(evt) = PairCreated::decode_from_log(&log.data.0, &log.topics) {
                    let now = now_ms();

                    // Update in-memory candidates for your API/UI
                    state.upsert_candidate(Candidate {
                        pair: ethers_to_alloy_address(evt.pair),
                        token0: ethers_to_alloy_address(evt.token0),
                        token1: ethers_to_alloy_address(evt.token1),
                        first_seen: now,
                        expires_at: now + cand_ttl_ms,
                    });

                    // Persist PairInfo (idempotent)
                    let created_block = log.block_number.map(|b| b.as_u64()).unwrap_or(0);
                    let mut pinfo = PairInfo {
                        token0: ethers_to_alloy_address(evt.token0),
                        token1: ethers_to_alloy_address(evt.token1),
                        weth_side: None,
                        created_block,
                        created_ts_ms: 0, // optionally fill via block header timestamp
                        source: PairSource::WatcherV2,
                        status: Default::default(),
                    };
                    if evt.token0 == weth_addr { pinfo.weth_side = Some(WethSide::Token0); }
                    if evt.token1 == weth_addr { pinfo.weth_side = Some(WethSide::Token1); }

                    let _ = hot.put_pair_if_absent(app_cfg.chain_id, ethers_to_alloy_address(evt.pair), &pinfo);

                    // Only care about WETH pairs
                    let token = if evt.token0 == weth_addr {
                        evt.token1
                    } else if evt.token1 == weth_addr {
                        evt.token0
                    } else {
                        info!(token0 = %evt.token0, token1 = %evt.token1, pair = %evt.pair, "V2 PairCreated (no WETH side)");
                        continue;
                    };

                    // Enqueue ValidationJob (dedup via val_seen)
                    let vjob = ValidationJob {
                        ts_ms: now,
                        pair: ethers_to_alloy_address(evt.pair),
                        token: Some(ethers_to_alloy_address(token)),
                        source: Some(PairSource::WatcherV2),
                        block_number: Some(created_block),
                        token_deployer: None
                    };
                    match hot.mark_val_seen_if_new(app_cfg.chain_id, vjob.pair) {
                        Ok(true) => {
                            if let Err(e) = hot.enqueue_val_job(app_cfg.chain_id, &vjob) {
                                error!(error=%e, pair=?evt.pair, "watcher: failed to enqueue V2 validation job");
                            } else {
                                info!(pair=?evt.pair, token=?token, "watcher: enqueued validation job (V2)");
                            }
                        }
                        Ok(false) => { /* already enqueued by watcher/scanner */ }
                        Err(e) => error!(error=%e, pair=?evt.pair, "watcher: val_seen check failed (V2)"),
                    }

                    info!(token0 = %evt.token0, token1 = %evt.token1, pair = %evt.pair, "V2 PairCreated");
                } else {
                    error!("watcher: failed to decode V2 PairCreated log");
                }
            }
            error!("watcher: V2 PairCreated stream ended unexpectedly");
        });
    }

    // ── V3 subscription (separate WS to avoid backpressure) ─────────────────────
    {
        let state = state.clone();
        let hot = hot.clone();
        let v3_filter = v3_filter.clone();
        let weth_addr = weth_addr;
        let ws_v3 = Ws::connect(app_cfg.ws.clone())
            .await
            .with_context(|| format!("connecting WS for V3 {}", app_cfg.ws))?;
        let provider_v3 = Provider::new(ws_v3);

        tokio::spawn(async move {
            let mut stream = match provider_v3.subscribe_logs(&v3_filter).await {
                Ok(stream) => stream,
                Err(e) => {
                    error!(error = %e, "failed to subscribe to V3 logs");
                    return;
                }
            };
            info!("watcher: successfully subscribed to V3 PoolCreated logs");

            while let Some(log) = stream.next().await {
                if let Some(evt) = PoolCreated::decode_from_log(&log.data.0, &log.topics) {
                    let now = now_ms();

                    // Update in-memory candidates
                    state.upsert_candidate(Candidate {
                        pair: ethers_to_alloy_address(evt.pool),
                        token0: ethers_to_alloy_address(evt.token0),
                        token1: ethers_to_alloy_address(evt.token1),
                        first_seen: now,
                        expires_at: now + cand_ttl_ms,
                    });

                    // Persist PairInfo
                    let created_block = log.block_number.map(|b| b.as_u64()).unwrap_or(0);
                    let mut pinfo = PairInfo {
                        token0: ethers_to_alloy_address(evt.token0),
                        token1: ethers_to_alloy_address(evt.token1),
                        weth_side: None,
                        created_block,
                        created_ts_ms: 0,
                        source: PairSource::WatcherV3,
                        status: Default::default(),
                    };
                    if evt.token0 == weth_addr { pinfo.weth_side = Some(WethSide::Token0); }
                    if evt.token1 == weth_addr { pinfo.weth_side = Some(WethSide::Token1); }
                    let _ = hot.put_pair_if_absent(app_cfg.chain_id, ethers_to_alloy_address(evt.pool), &pinfo);

                    // Only care about WETH side pools
                    let token = if evt.token0 == weth_addr {
                        evt.token1
                    } else if evt.token1 == weth_addr {
                        evt.token0
                    } else {
                        info!(token0 = %evt.token0, token1 = %evt.token1, pool = %evt.pool, fee = evt.fee, "V3 PoolCreated (no WETH side)");
                        continue;
                    };

                    // Enqueue ValidationJob (dedup)
                    let vjob = ValidationJob {
                        ts_ms: now,
                        pair: ethers_to_alloy_address(evt.pool),
                        token: Some(ethers_to_alloy_address(token)),
                        source: Some(PairSource::WatcherV3),
                        block_number: Some(created_block),
                        token_deployer: None
                    };
                    match hot.mark_val_seen_if_new(app_cfg.chain_id, vjob.pair) {
                        Ok(true) => {
                            if let Err(e) = hot.enqueue_val_job(app_cfg.chain_id, &vjob) {
                                error!(error=%e, pool=?evt.pool, "watcher: failed to enqueue V3 validation job");
                            } else {
                                info!(pool=?evt.pool, token=?token, "watcher: enqueued validation job (V3)");
                            }
                        }
                        Ok(false) => { /* already enqueued */ }
                        Err(e) => error!(error=%e, pool=?evt.pool, "watcher: val_seen check failed (V3)"),
                    }

                    info!(token0 = %evt.token0, token1 = %evt.token1, pool = %evt.pool, fee = evt.fee, "V3 PoolCreated");
                } else {
                    error!("watcher: failed to decode V3 PoolCreated log");
                }
            }
            error!("watcher: V3 PoolCreated stream ended unexpectedly");
        });
    }

    Ok(())
}

// --- helpers ---
fn ethers_to_alloy_address(addr: EthersAddress) -> AlloyAddress {
    AlloyAddress::from_slice(addr.as_bytes())
}