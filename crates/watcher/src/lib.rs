
use anyhow::{Context, Result};
use futures_util::StreamExt;
use ethers::providers::{Provider, Ws, Middleware, Http};
use ethers::types::{Address as EthersAddress, Filter, H256, U256, BlockNumber};
use tracing::{error, info};
use alloy_primitives::Address as AlloyAddress;

use sniper_config::{load_routers_cfg, AppCfg};
use sniper_state::{now_ms, Candidate, SharedState};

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
            // Skip tickSpacing (first 32 bytes) and get pool address (next 32 bytes)
            let pool = EthersAddress::from_slice(&data[44..64]);
            Some(Self { token0, token1, fee, pool })
        } else {
            None
        }
    }
}


pub async fn start(app_cfg: AppCfg, state: SharedState) -> Result<()> {
    let routers = load_routers_cfg("configs/eth/routers.mainnet.yaml")?;
    let ttl_ms = (app_cfg.watcher.candidate_ttl_secs * 1000) as i128;

    let v2_factory: EthersAddress = routers.uniswap_v2.factory
        .parse()
        .context("parsing uniswap_v2.factory address")?;

    let v3_factory: EthersAddress = routers.uniswap_v3.factory
        .parse()
        .context("parsing uniswap_v3.factory address")?;
    
    let ws = Ws::connect(app_cfg.ws.clone())
        .await
        .with_context(|| format!("connecting WS {}", app_cfg.ws))?;
    let provider = Provider::new(ws);

    // Create filters for both V2 and V3
    let v2_filter = Filter::new()
        .address(v2_factory)
        .topic0(PairCreated::PAIR_CREATED_TOPIC);

    let v3_filter = Filter::new()
        .address(v3_factory)
        .topic0(PoolCreated::POOL_CREATED_TOPIC);

    // Backfill for both V2 and V3
    let http = Provider::<Http>::try_from(app_cfg.http.clone())
        .context("building HTTP provider for backfill")?;
    let latest = http.get_block_number().await.context("blockNumber")?;
    let from = latest.saturating_sub(5000.into());

    // Backfill V2 pairs
    let v2_hist_filter = v2_filter.clone()
        .from_block(BlockNumber::Number(from))
        .to_block(BlockNumber::Number(latest));

    let v2_past = http.get_logs(&v2_hist_filter).await.context("get_logs v2 backfill")?;
    info!(count = v2_past.len(), "watcher: backfill found {} V2 PairCreated events", v2_past.len());

    // Backfill V3 pools
    let v3_hist_filter = v3_filter.clone()
        .from_block(BlockNumber::Number(from))
        .to_block(BlockNumber::Number(latest));
    
    let v3_past = http.get_logs(&v3_hist_filter).await.context("get_logs v3 backfill")?;
    info!(count = v3_past.len(), "watcher: backfill found {} V3 PoolCreated events", v3_past.len());
    
    if v2_past.is_empty() {
        info!("watcher: uniswap_v2 backfill found 0 PairCreated in last ~5000 blocks");
    } else if v3_past.is_empty() {
        info!("watcher: uniswap_v3 backfill found 0 PairCreated in last ~5000 blocks");
    }
    info!("watcher: subscribing to V2 PairCreated and V3 PoolCreated events");

    // Spawn V2 watcher
    let v2_state = state.clone();
    tokio::spawn(async move {
        let mut stream = match provider.subscribe_logs(&v2_filter).await {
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
                v2_state.upsert_candidate(Candidate {
                    pair: ethers_to_alloy_address(evt.pair),
                    token0: ethers_to_alloy_address(evt.token0),
                    token1: ethers_to_alloy_address(evt.token1),
                    first_seen: now,
                    expires_at: now + ttl_ms,
                });

                info!(token0 = %evt.token0, token1 = %evt.token1, pair = %evt.pair, "V2 PairCreated");
            } else {
                error!("watcher: failed to decode V2 PairCreated log");
            }
        }

        error!("watcher: V2 PairCreated stream ended unexpectedly");
    });

    // Spawn V3 watcher
    let v3_state = state.clone();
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
                v3_state.upsert_candidate(Candidate {
                    pair: ethers_to_alloy_address(evt.pool),
                    token0: ethers_to_alloy_address(evt.token0),
                    token1: ethers_to_alloy_address(evt.token1),
                    first_seen: now,
                    expires_at: now + ttl_ms,
                });

                info!(token0 = %evt.token0, token1 = %evt.token1, pool = %evt.pool, fee = evt.fee, "V3 PoolCreated");
            } else {
                error!("watcher: failed to decode V3 PoolCreated log");
            }
        }

        error!("watcher: V3 PoolCreated stream ended unexpectedly");
    });

    Ok(())
}


fn ethers_to_alloy_address(addr: EthersAddress) -> AlloyAddress {
    AlloyAddress::from_slice(addr.as_bytes())
}