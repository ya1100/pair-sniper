use anyhow::{Context, Result};
use futures_util::StreamExt;
use ethers::providers::{Http, Middleware, Provider, Ws};
use ethers::types::{Address as EthersAddress, BlockNumber, Filter, H256, U256};
use tracing::{error, info};
use alloy_primitives::Address as AlloyAddress;
use tokio::sync::Semaphore;

use sniper_config::{load_routers_cfg, AppCfg, ValidationMode};
use sniper_state::{now_ms, Armed, Candidate, SharedState};
use sniper_validator::{evaluate, fetch_erc20_info, rules_from_cfg};
use sniper_validator::advanced::{check_with_honeypot_api, decide_honeypot_ok};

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

    // Clone all the configuration values we need for async tasks
    let basic_rules = rules_from_cfg(&app_cfg.validator.basic.rules);
    let advanced_rules = app_cfg.validator.advanced.rules.clone();
    let cand_ttl_ms = (app_cfg.watcher.candidate_ttl_secs * 1000) as i128;
    let armed_ttl_ms: i128 = (app_cfg.watcher.armed_ttl_secs as i128) * 1000;
    let timeout = std::time::Duration::from_millis(app_cfg.validator.timeout_ms);
    let sem = std::sync::Arc::new(Semaphore::new(app_cfg.validator.concurrency));
    let http_url = app_cfg.http.clone();
    let hp_cfg = app_cfg.validator.advanced.clone();
    let mode = app_cfg.validator.mode.clone();
    let validator_enabled = app_cfg.validator.enabled;
    let basic_validator_enabled = app_cfg.validator.basic.enabled;
    let advanced_validator_enabled = app_cfg.validator.advanced.enabled;

    let v2_factory: EthersAddress = routers.uniswap_v2.factory
        .parse()
        .context("parsing uniswap_v2.factory address")?;
    let v3_factory: EthersAddress = routers.uniswap_v3.factory
        .parse()
        .context("parsing uniswap_v3.factory address")?;

    let weth_addr: EthersAddress = routers.weth.parse()?;

    // WS + HTTP providers
    let ws = Ws::connect(app_cfg.ws.clone())
        .await
        .with_context(|| format!("connecting WS {}", app_cfg.ws))?;
    let provider = Provider::new(ws);
    let http_provider = Provider::<Http>::try_from(app_cfg.http.clone())
        .context("building HTTP provider")?;
    let hp_client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .unwrap();

    // Create filters for both V2 and V3
    let v2_filter = Filter::new()
        .address(v2_factory)
        .topic0(PairCreated::PAIR_CREATED_TOPIC);
    let v3_filter = Filter::new()
        .address(v3_factory)
        .topic0(PoolCreated::POOL_CREATED_TOPIC);

    // Backfill for both V2 and V3
    let latest = http_provider.get_block_number().await.context("blockNumber")?;
    let from = latest.saturating_sub(5000.into());
    let v2_hist_filter = v2_filter.clone()
        .from_block(BlockNumber::Number(from))
        .to_block(BlockNumber::Number(latest));
    let v2_past = http_provider.get_logs(&v2_hist_filter).await.context("get_logs v2 backfill")?;
    info!(count = v2_past.len(), "watcher: backfill found {} V2 PairCreated events", v2_past.len());

    let v3_hist_filter = v3_filter.clone()
        .from_block(BlockNumber::Number(from))
        .to_block(BlockNumber::Number(latest));
    let v3_past = http_provider.get_logs(&v3_hist_filter).await.context("get_logs v3 backfill")?;
    info!(count = v3_past.len(), "watcher: backfill found {} V3 PoolCreated events", v3_past.len());

    if v2_past.is_empty() {
        info!("watcher: uniswap_v2 backfill found 0 PairCreated in last ~5000 blocks");
    }
    if v3_past.is_empty() {
        info!("watcher: uniswap_v3 backfill found 0 PoolCreated in last ~5000 blocks");
    }
    info!("watcher: subscribing to V2 PairCreated and V3 PoolCreated events");

    // Spawn V2 watcher
    let v2_state = state.clone();
    let v2_sem = sem.clone();
    let v2_http_url = http_url.clone();
    let v2_weth_addr = weth_addr;
    let v2_basic_rules = basic_rules.clone();
    let v2_advanced_rules = advanced_rules.clone();
    let v2_hp_cfg = hp_cfg.clone();
    let v2_mode = mode.clone();
    let v2_hp_client = hp_client.clone();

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
                    expires_at: now + cand_ttl_ms,
                });

                // Choose non-WETH token
                let token = if evt.token0 == v2_weth_addr { evt.token1 }
                else if evt.token1 == v2_weth_addr { evt.token0 }
                else { continue }; // not a WETH pair

                if !validator_enabled {
                    let now = now_ms();
                    v2_state.upsert_armed(Armed {
                        token: ethers_to_alloy_address(token),
                        pair: ethers_to_alloy_address(evt.pair),
                        armed_at: now,
                        expires_at: now + armed_ttl_ms,
                    });
                    info!(token=?token, pair=?evt.pair, "Armed (validation disabled)");
                } else {
                    // Validate under timeout + concurrency
                    let permit = v2_sem.clone().acquire_owned().await.unwrap();
                    let state_clone = v2_state.clone();
                    let http_url_clone = v2_http_url.clone();
                    let basic_rules_clone = v2_basic_rules.clone();
                    let advanced_rules_clone = v2_advanced_rules.clone();
                    let hp_cfg_clone = v2_hp_cfg.clone();
                    let mode_clone = v2_mode.clone();
                    let hp_client_clone = v2_hp_client.clone();

                    tokio::spawn(async move {
                        let _p = permit;

                        let basic_ok = if basic_validator_enabled {
                            match fetch_erc20_info(&http_url_clone, token).await {
                                Ok(info) => {
                                    let report = evaluate(token, &info, &basic_rules_clone);
                                    if !report.ok {
                                        info!(?token, reason=?report.reason, "basic validation failed");
                                    }
                                    report.ok
                                }
                                Err(e) => {
                                    error!(?token, error=%e, "basic validation error");
                                    false
                                }
                            }
                        } else {
                            true // skip basic validation if disabled
                        };

                        let adv_ok = if advanced_validator_enabled {
                            match check_with_honeypot_api(
                                &hp_client_clone,
                                &hp_cfg_clone.api,
                                hp_cfg_clone.chain_id,
                                token,
                                None,
                                hp_cfg_clone.simulate_liquidity,
                                hp_cfg_clone.force_simulate,
                            ).await {
                                Ok(rep) => {
                                    let (ok, why) = decide_honeypot_ok(&rep, &advanced_rules_clone);
                                    if !ok {
                                        info!(?token, reason=?why, "advanced validation failed");
                                    }
                                    ok
                                }
                                Err(e) => {
                                    error!(?token, error=%e, "advanced validation API error");
                                    false
                                }
                            }
                        } else {
                            true // skip advanced validation if disabled
                        };

                        let passes = match mode_clone {
                            ValidationMode::All => basic_ok && adv_ok,
                            ValidationMode::Any => basic_ok || adv_ok,
                        };

                        if passes {
                            let now = now_ms();
                            state_clone.upsert_armed(Armed {
                                token: ethers_to_alloy_address(token),
                                pair: ethers_to_alloy_address(evt.pair),
                                armed_at: now,
                                expires_at: now + armed_ttl_ms,
                            });
                            info!(token=?token, pair=?evt.pair, basic_ok, adv_ok, "Armed");
                        } else {
                            info!(?token, basic_ok, adv_ok, "validation rejected");
                        }
                    });
                }
                info!(token0 = %evt.token0, token1 = %evt.token1, pair = %evt.pair, "V2 PairCreated");
            } else {
                error!("watcher: failed to decode V2 PairCreated log");
            }
        }
        error!("watcher: V2 PairCreated stream ended unexpectedly");
    });

    // Spawn V3 watcher
    let v3_state = state.clone();
    let v3_sem = sem.clone();
    let v3_http_url = http_url.clone();
    let v3_weth_addr = weth_addr;
    let v3_basic_rules = basic_rules.clone();
    let v3_advanced_rules = advanced_rules.clone();
    let v3_hp_cfg = hp_cfg.clone();
    let v3_mode = mode.clone();
    let v3_hp_client = hp_client.clone();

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
                    expires_at: now + cand_ttl_ms,
                });

                // Choose non-WETH token for V3 as well
                let token = if evt.token0 == v3_weth_addr { evt.token1 }
                else if evt.token1 == v3_weth_addr { evt.token0 }
                else {
                    info!(token0 = %evt.token0, token1 = %evt.token1, pool = %evt.pool, fee = evt.fee, "V3 PoolCreated (no WETH pair)");
                    continue;
                };

                if !validator_enabled {
                    let now = now_ms();
                    v3_state.upsert_armed(Armed {
                        token: ethers_to_alloy_address(token),
                        pair: ethers_to_alloy_address(evt.pool),
                        armed_at: now,
                        expires_at: now + armed_ttl_ms,
                    });
                    info!(token=?token, pool=?evt.pool, "V3 Armed (validation disabled)");
                } else {
                    // Validate under timeout + concurrency
                    let permit = v3_sem.clone().acquire_owned().await.unwrap();
                    let state_clone = v3_state.clone();
                    let http_url_clone = v3_http_url.clone();
                    let basic_rules_clone = v3_basic_rules.clone();
                    let advanced_rules_clone = v3_advanced_rules.clone();
                    let hp_cfg_clone = v3_hp_cfg.clone();
                    let mode_clone = v3_mode.clone();
                    let hp_client_clone = v3_hp_client.clone();

                    tokio::spawn(async move {
                        let _p = permit;

                        let basic_ok = if basic_validator_enabled {
                            match fetch_erc20_info(&http_url_clone, token).await {
                                Ok(info) => {
                                    let report = evaluate(token, &info, &basic_rules_clone);
                                    if !report.ok {
                                        info!(?token, reason=?report.reason, "V3 basic validation failed");
                                    }
                                    report.ok
                                }
                                Err(e) => {
                                    error!(?token, error=%e, "V3 basic validation error");
                                    false
                                }
                            }
                        } else {
                            true // skip basic validation if disabled
                        };

                        let adv_ok = if advanced_validator_enabled {
                            match check_with_honeypot_api(
                                &hp_client_clone,
                                &hp_cfg_clone.api,
                                hp_cfg_clone.chain_id,
                                token,
                                None,
                                hp_cfg_clone.simulate_liquidity,
                                hp_cfg_clone.force_simulate,
                            ).await {
                                Ok(rep) => {
                                    let (ok, why) = decide_honeypot_ok(&rep, &advanced_rules_clone);
                                    if !ok {
                                        info!(?token, reason=?why, "V3 advanced validation failed");
                                    }
                                    ok
                                }
                                Err(e) => {
                                    error!(?token, error=%e, "V3 advanced validation API error");
                                    false
                                }
                            }
                        } else {
                            true // skip advanced validation if disabled
                        };

                        let passes = match mode_clone {
                            ValidationMode::All => basic_ok && adv_ok,
                            ValidationMode::Any => basic_ok || adv_ok,
                        };

                        if passes {
                            let now = now_ms();
                            state_clone.upsert_armed(Armed {
                                token: ethers_to_alloy_address(token),
                                pair: ethers_to_alloy_address(evt.pool),
                                armed_at: now,
                                expires_at: now + armed_ttl_ms,
                            });
                            info!(token=?token, pool=?evt.pool, basic_ok, adv_ok, "V3 Armed");
                        } else {
                            info!(?token, basic_ok, adv_ok, "V3 validation rejected");
                        }
                    });
                }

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