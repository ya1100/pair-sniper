use anyhow::Result;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::Semaphore;
use tracing::{info, debug};
use alloy_primitives::{Address as AAddress, B256};

use sniper_state::{SharedState, Imminent, RouterKind, now_ms};
use sniper_config::{RecheckerCfg, AdvancedCfg}; // <-- pass AdvancedCfg separately
use ethers::types::Address as EAddress;


pub async fn start_rechecker(
    recfg: RecheckerCfg,              // only rechecker knobs
    adv: AdvancedCfg,                 // validator.advanced knobs (api url, chain id, etc.)
    state: SharedState,
    hp_client: reqwest::Client,
) -> Result<()> {
    if !recfg.enabled {
        debug!("rechecker: disabled");
        return Ok(());
    }

    let sem = std::sync::Arc::new(Semaphore::new(recfg.max_parallel));
    let mut backoff: HashMap<AAddress, i128> = HashMap::new();

    tokio::spawn(async move {
        let interval = Duration::from_millis(recfg.interval_ms);
        let min_usd = recfg.min_liquidity_usd.unwrap_or(0.0);

        loop {
            let snapshot = state.list_armed(); // implement this to return Vec<Armed>
            let now = now_ms();

            for arm in snapshot {
                // per-token backoff
                if let Some(next) = backoff.get(&arm.token) {
                    if now < *next { continue; }
                }

                let permit = match sem.clone().try_acquire_owned() {
                    Ok(p) => p,
                    Err(_) => break, // out of permits; try again on next tick
                };

                let state2 = state.clone();
                let hp_client2 = hp_client.clone();
                let recfg2 = recfg.clone();
                let adv2 = adv.clone();
                tokio::spawn(async move {
                    let _p = permit;

                    match recfg2.source.as_str() {
                        "honeypot" => {
                            // reuse your advanced checker; we only care about liquidity here
                            let token_e: EAddress = EAddress::from_slice(arm.token.as_slice());
                            let res = sniper_validator::advanced::check_with_honeypot_api(
                                &hp_client2,
                                &adv2.api,                      // from AdvancedCfg
                                adv2.chain_id,
                                token_e,
                                None,
                                adv2.simulate_liquidity,
                                adv2.force_simulate,
                            ).await;

                            match res {
                                Ok(rep) => {
                                    if rep.has_liquidity && rep.liquidity_usd.unwrap_or(0.0) >= min_usd {
                                        state2.push_imminent(Imminent {
                                            ts_ms: now_ms(),
                                            token: arm.token,
                                            pair_or_pool: arm.pair,       // you stored this when arming
                                            router: RouterKind::V2,       // choose V2/V3 if you track it
                                            tx_hash: B256::ZERO,          // unknown in recheck path
                                            liquidity_eth: rep.liquidity_eth,
                                            liquidity_usd: rep.liquidity_usd,
                                        });
                                        info!(token=?arm.token, usd=?rep.liquidity_usd, "rechecker: liquidity appeared -> imminent");
                                        // Optional: un-arm to avoid double trigger
                                        // state2.remove_armed(arm.token);
                                    }
                                }
                                Err(e) => {
                                    debug!(?e, token=?arm.token, "rechecker: honeypot check failed");
                                }
                            }
                        }
                        "onchain" => {
                            // TODO: implement quick on-chain check if/when you want it
                        }
                        "hybrid" => {
                            // TODO: quick on-chain existence, then Honeypot for USD
                        }
                        _ => {}
                    }
                });

                // mark backoff for this token
                backoff.insert(arm.token, now + (recfg.backoff_ms as i128));
            }

            tokio::time::sleep(interval).await;
        }
    });

    Ok(())
}

