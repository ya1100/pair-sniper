use anyhow::{Context, Result};
use futures_util::StreamExt;
use ethers::providers::{Provider, Ws, Middleware};
use ethers::types::{Address as EthersAddress, Filter, H256};
use sniper_config::{load_routers_cfg, AppCfg};
use sniper_state::{now_ms, Candidate, SharedState};
use tracing::{error, info};
use alloy_primitives::Address as AlloyAddress;


#[derive(Debug, Clone)]
struct PairCreated {
    token0: EthersAddress,
    token1: EthersAddress,
    pair: EthersAddress,
}

impl PairCreated {
    // keccak256("PairCreated(address,address,address,uint256)")
    const PAIR_CREATED_TOPIC: H256 = H256([
        0x0d, 0x64, 0x5d, 0x85, 0x7b, 0x68, 0x87, 0xf0,
        0x8b, 0xc1, 0x1f, 0xb3, 0x72, 0x6f, 0x7f, 0x2d,
        0x09, 0x59, 0x7b, 0x71, 0xc0, 0x6a, 0x3f, 0xd1,
        0x25, 0x0b, 0x0b, 0x63, 0xe0, 0x6b, 0xb6, 0x02,
    ]);

    fn decode_from_log(data: &[u8], topics: &[H256]) -> Option<Self> {
        if topics.len() < 3 || topics[0] != Self::PAIR_CREATED_TOPIC {
            return None;
        }
        let token0 = EthersAddress
        ::from_slice(&topics[1].as_bytes()[12..]);
        let token1 = EthersAddress
        ::from_slice(&topics[2].as_bytes()[12..]);
        if data.len() >= 32 {
            let pair = EthersAddress
            ::from_slice(&data[12..32]);
            Some(Self { token0, token1, pair })
        } else {
            None
        }
    }
}

pub async fn start(app_cfg: AppCfg, state: SharedState) -> Result<()> {
    let routers = load_routers_cfg("configs/eth/routers.mainnet.yaml")?;
    let ttl_ms = (app_cfg.watcher.candidate_ttl_secs * 1000) as i128;
    let factory_addr: EthersAddress = routers.uniswap_v2.factory
        .parse()
        .context("parsing uniswap_v2.factory address")?;

    let ws = Ws::connect(app_cfg.ws.clone())
        .await
        .with_context(|| format!("connecting WS {}", app_cfg.ws))?;
    let provider = Provider::new(ws);
    
    let filter = Filter::new()
        .address(factory_addr)
        .topic0(PairCreated::PAIR_CREATED_TOPIC);

    info!("watcher: subscribing to PairCreated on {}", routers.uniswap_v2.factory);

    tokio::spawn(async move {
        let mut stream = match provider.subscribe_logs(&filter).await {
            Ok(stream) => stream,
            Err(e) => {
                error!(error = %e, "failed to subscribe to logs");
                return;
            }
        };

        info!("watcher: successfully subscribed to PairCreated logs");

        while let Some(log) = stream.next().await {
            if let Some(evt) = PairCreated::decode_from_log(&log.data.0, &log.topics) {
                let now = now_ms();
                state.upsert_candidate(Candidate {
                    pair: ethers_to_alloy_address(evt.pair),
                    token0: ethers_to_alloy_address(evt.token0),
                    token1: ethers_to_alloy_address(evt.token1),
                    first_seen: now,
                    expires_at: now + ttl_ms,
                });
                info!(token0 = %evt.token0, token1 = %evt.token1, pair = %evt.pair, "PairCreated");
            } else {
                error!(?log, "failed to decode PairCreated log");
            }
        }
        info!("watcher: PairCreated stream ended");
    });

    Ok(())
}

// Helper function to convert ethers Address to alloy Address
fn ethers_to_alloy_address(addr: EthersAddress) -> AlloyAddress {
    AlloyAddress::from_slice(addr.as_bytes())
}
