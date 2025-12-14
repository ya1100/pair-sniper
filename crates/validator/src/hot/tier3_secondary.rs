// 
// //! Tier 3: Secondary & Bonus Analysis
// //!
// //! Additional checks that don't hard-fail but influence the final decision:
// //! 1. LP holder analysis (who owns the LP tokens?)
// //! 2. Owner/admin detection and classification
// //! 3. Proxy detection (EIP-1967)
// //! 4. Router/pair sanity checks
// //!
// //! These checks provide bonus/penalty points and additional context but
// //! won't reject a token on their own (unless combined with Tier 1/2 issues).
// 
// use anyhow::{Context, Result};
// use ethers::prelude::*;
// use std::sync::Arc;
// use tracing::{debug, info, warn};
// 
// use sniper_config::AppCfg;
// use storage_hot::ValidationJob;
// 
// use super::types::*;
// use super::helpers::*;
// 
// // ============================================================================
// // ABIGEN FOR CONTRACTS
// // ============================================================================
// abigen!(
//     U2Router,
//     r#"[
//         function getAmountsOut(uint amountIn, address[] calldata path) external view returns (uint[] memory amounts)
//     ]"#
// );
// 
// abigen!(
//     Ownable,
//     r#"[
//         function owner() external view returns (address)
//     ]"#
// );
// 
// abigen!(
//     GetOwner,
//     r#"[
//         function getOwner() external view returns (address)
//     ]"#
// );
// 
// abigen!(
//     Admin,
//     r#"[
//         function admin() external view returns (address)
//     ]"#
// );
// 
// abigen!(
//     IUniswapV2Pair,
//     r#"[
//         function getReserves() external view returns (uint112 reserve0, uint112 reserve1, uint32)
//         function token0() external view returns (address)
//         function token1() external view returns (address)
//         function totalSupply() external view returns (uint256)
//         function balanceOf(address) external view returns (uint256)
//     ]"#
// );
// 
// abigen!(
//     IERC20Metadata,
//     r#"[
//         function totalSupply() external view returns (uint256)
//         function decimals() external view returns (uint8)
//         function balanceOf(address account) external view returns (uint256)
//     ]"#
// );
// 
// // abigen!(
// //     Admin,
// //     r#"[
// //         function admin() external view returns (address)
// //     ]"#
// // );
// 
// // ============================================================================
// // TIER 3 EXECUTION
// // ============================================================================
// 
// /// Run all Tier 3 secondary checks
// ///
// /// These checks don't hard-fail but provide additional scoring/context:
// /// - LP holder analysis (critical for rug detection)
// /// - Owner identification and classification
// /// - Proxy detection
// /// - Router allowlist verification
// pub async fn run_tier3_checks(
//     provider: Arc<Provider<Http>>,
//     app: &AppCfg,
//     job: &ValidationJob,
// ) -> Result<Tier3Result> {
//     let token = to_h160(job.token.context("missing token")?);
//     let pair = to_h160(job.pair);
// 
//     info!(token = ?token, "Starting Tier 3 secondary analysis");
// 
//     // Parse deployer if available
//     let deployer_opt = job.token_deployer.map(|addr| to_h160(addr));
// 
//     // Parse WETH address
//     let routers_cfg = sniper_config::load_routers_cfg("configs/eth/routers.mainnet.yaml")
//         .context("failed to load routers config")?;
//     let weth: H160 = routers_cfg.weth.parse().context("parse weth")?;
// 
//     // Run checks in parallel
//     let (lp_holders, owner_info, proxy_info, router_check) = tokio::try_join!(
//         analyze_lp_holders(provider.clone(), pair, deployer_opt, app),
//         analyze_owner(provider.clone(), token),
//         detect_proxy(provider.clone(), token),
//         check_router_allowlist(app, &routers_cfg),
//     )?;
// 
//     // Calculate bonus/penalty score
//     let (bonus_score, flags) = calculate_tier3_score(
//         &lp_holders,
//         &owner_info,
//         &proxy_info,
//         &router_check,
//         app,
//     );
// 
//     info!(
//         token = ?token,
//         bonus_score,
//         "Tier 3 analysis complete"
//     );
// 
//     Ok(Tier3Result {
//         lp_holders,
//         owner_info,
//         proxy_info,
//         router_check,
//         bonus_score,
//         flags,
//     })
// }
// 
// // ============================================================================
// // CHECK 1: LP HOLDER ANALYSIS (who owns the LP tokens?)
// // ============================================================================
// 
// /// Analyze LP token holder distribution
// ///
// /// Checks:
// /// - Who are the top LP holders?
// /// - Does deployer/owner hold significant LP?
// /// - Is LP locked in known lockers?
// /// - What's the concentration level?
// ///
// /// Risk Indicators:
// /// - Deployer holds >50% of LP → high rug risk
// /// - Owner holds >50% of LP → high rug risk
// /// - LP not locked and concentrated → medium/high risk
// /// - LP locked or burned → low risk (bonus points)
// async fn analyze_lp_holders(
//     provider: Arc<Provider<Http>>,
//     pair: H160,
//     deployer_opt: Option<H160>,
//     app: &AppCfg,
// ) -> Result<LpHolderReport> {
//     debug!(pair = ?pair, "Tier3: analyzing LP holders");
// 
//     let pair_contract = IUniswapV2Pair::new(pair, provider.clone());
// 
//     // Get total LP supply
//     let total_lp_supply = pair_contract
//         .total_supply()
//         .call()
//         .await
//         .context("get LP total supply")?;
// 
//     // Known locker addresses (extend this list)
//     let known_lockers = get_known_locker_addresses();
// 
//     // Known burn addresses
//     let burn_addresses = vec![
//         H160::zero(),
//         "0x000000000000000000000000000000000000dEaD".parse().unwrap(),
//     ];
// 
//     // Addresses to check for LP holdings
//     let mut check_addresses = Vec::new();
// 
//     // Add deployer if available
//     if let Some(deployer) = deployer_opt {
//         check_addresses.push(("deployer", deployer));
//     }
// 
//     // Add known lockers
//     for (name, addr) in &known_lockers {
//         check_addresses.push((name.as_str(), *addr));
//     }
// 
//     // Add burn addresses
//     for addr in &burn_addresses {
//         check_addresses.push(("burn", *addr));
//     }
// 
//     // Query balances
//     let mut holders = Vec::new();
//     let mut deployer_lp_balance = U256::zero();
//     let mut locked_lp_balance = U256::zero();
//     let mut burned_lp_balance = U256::zero();
// 
//     for (name, addr) in check_addresses {
//         let balance = pair_contract
//             .balance_of(*addr)
//             .call()
//             .await
//             .unwrap_or(U256::zero());
// 
//         if !balance.is_zero() {
//             let pct = if !total_lp_supply.is_zero() {
//                 (u256_to_f64(balance) / u256_to_f64(total_lp_supply)) * 100.0
//             } else {
//                 0.0
//             };
// 
//             holders.push(LpHolder {
//                 address: *addr,
//                 name: name.to_string(),
//                 balance,
//                 percentage: pct,
//                 is_locker: known_lockers.iter().any(|(_, a)| a == addr),
//                 is_burn: burn_addresses.contains(addr),
//             });
// 
//             // Accumulate categories
//             if name == "deployer" {
//                 deployer_lp_balance = balance;
//             }
// 
//             if known_lockers.iter().any(|(_, a)| a == addr) {
//                 locked_lp_balance += balance;
//             }
// 
//             if burn_addresses.contains(addr) {
//                 burned_lp_balance += balance;
//             }
//         }
//     }
// 
//     // Sort by balance descending
//     holders.sort_by(|a, b| b.balance.cmp(&a.balance));
// 
//     // Calculate percentages
//     let deployer_lp_pct = if !total_lp_supply.is_zero() {
//         (u256_to_f64(deployer_lp_balance) / u256_to_f64(total_lp_supply)) * 100.0
//     } else {
//         0.0
//     };
// 
//     let locked_lp_pct = if !total_lp_supply.is_zero() {
//         (u256_to_f64(locked_lp_balance) / u256_to_f64(total_lp_supply)) * 100.0
//     } else {
//         0.0
//     };
// 
//     let burned_lp_pct = if !total_lp_supply.is_zero() {
//         (u256_to_f64(burned_lp_balance) / u256_to_f64(total_lp_supply)) * 100.0
//     } else {
//         0.0
//     };
// 
//     // Determine risk level
//     let is_lp_locked = locked_lp_pct > 50.0;
//     let is_lp_burned = burned_lp_pct > 50.0;
//     let deployer_owns_lp = deployer_lp_pct > 10.0;
// 
//     let risk_level = if is_lp_burned {
//         LpHolderRiskLevel::VeryLow  // Best case
//     } else if is_lp_locked {
//         LpHolderRiskLevel::Low  // Good
//     } else if deployer_lp_pct > 80.0 {
//         LpHolderRiskLevel::Critical  // Deployer can rug
//     } else if deployer_lp_pct > 50.0 {
//         LpHolderRiskLevel::High  // Significant rug risk
//     } else if deployer_lp_pct > 20.0 {
//         LpHolderRiskLevel::Medium  // Some risk
//     } else {
//         LpHolderRiskLevel::Low  // Acceptable
//     };
// 
//     let mut notes = Vec::new();
//     if is_lp_burned {
//         notes.push(format!("LP burned: {:.1}% (excellent)", burned_lp_pct));
//     }
//     if is_lp_locked {
//         notes.push(format!("LP locked: {:.1}%", locked_lp_pct));
//     }
//     if deployer_owns_lp {
//         notes.push(format!("Deployer holds {:.1}% of LP (rug risk)", deployer_lp_pct));
//     }
// 
//     if risk_level == LpHolderRiskLevel::Critical || risk_level == LpHolderRiskLevel::High {
//         warn!(
//             pair = ?pair,
//             deployer_lp_pct,
//             risk_level = ?risk_level,
//             "Tier3: HIGH RISK LP holder concentration"
//         );
//     } else {
//         info!(
//             pair = ?pair,
//             deployer_lp_pct,
//             locked_lp_pct,
//             burned_lp_pct,
//             risk_level = ?risk_level,
//             "Tier3: LP holder analysis complete"
//         );
//     }
// 
//     Ok(LpHolderReport {
//         total_lp_supply,
//         deployer_lp_balance,
//         deployer_lp_pct,
//         locked_lp_balance,
//         locked_lp_pct,
//         burned_lp_balance,
//         burned_lp_pct,
//         is_lp_locked,
//         is_lp_burned,
//         deployer_owns_lp,
//         top_holders: holders,
//         risk_level,
//         notes,
//     })
// }
// 
// /// Get list of known LP locker contract addresses
// fn get_known_locker_addresses() -> Vec<(String, H160)> {
//     vec![
//         // Unicrypt (most common)
//         ("Unicrypt".to_string(), "0x663A5C229c09b049E36dCc11a9B0d4a8Eb9db214".parse().unwrap()),
//         // Team Finance
//         ("Team.Finance".to_string(), "0xE2fE530C047f2d85298b07D9333C05737f1435fB".parse().unwrap()),
//         // Pinksale
//         ("Pinksale".to_string(), "0x71B5759d73262FBb223956913ecF4ecC51057641".parse().unwrap()),
//         // Add more as needed
//     ]
// }
// 
// // ============================================================================
// // CHECK 2: OWNER IDENTIFICATION & CLASSIFICATION
// // ============================================================================
// 
// /// Analyze token owner/admin
// ///
// /// Tries multiple methods to identify the owner:
// /// - owner() (standard Ownable)
// /// - getOwner() (some tokens use this)
// /// - admin() (proxy pattern)
// ///
// /// Then classifies the owner:
// /// - Zero address → renounced (good!)
// /// - EOA → single point of failure
// /// - Contract → could be multisig (good) or malicious
// async fn analyze_owner(
//     provider: Arc<Provider<Http>>,
//     token: H160,
// ) -> Result<OwnerReport> {
//     debug!(token = ?token, "Tier3: identifying owner");
// 
//     // Try owner()
//     let owner_opt = {
//         let contract = Ownable::new(token, provider.clone());
//         match contract.owner().call().await {
//             Ok(addr) if !addr.is_zero() => Some(addr),
//             _ => None,
//         }
//     };
// 
//     // Try getOwner()
//     let owner_opt = if owner_opt.is_none() {
//         let contract = GetOwner::new(token, provider.clone());
//         match contract.get_owner().call().await {
//             Ok(addr) if !addr.is_zero() => Some(addr),
//             _ => None,
//         }
//     } else {
//         owner_opt
//     };
// 
//     // Try admin() (for proxy contracts)
//     let admin_opt = {
//         let contract = Admin::new(token, provider.clone());
//         match contract.admin().call().await {
//             Ok(addr) if !addr.is_zero() => Some(addr),
//             _ => None,
//         }
//     };
// 
//     // Classify owner kind
//     let owner_kind = if let Some(owner) = owner_opt {
//         classify_owner_kind(provider.clone(), owner).await?
//     } else {
//         OwnerKind::Unknown
//     };
// 
//     let is_renounced = owner_opt.map(|o| o.is_zero()).unwrap_or(false);
//     let is_contract = matches!(owner_kind, OwnerKind::Contract);
//     let is_eoa = matches!(owner_kind, OwnerKind::Eoa);
// 
//     let mut notes = Vec::new();
//     if is_renounced {
//         notes.push("Owner renounced (ownership transferred to zero address)".to_string());
//     } else if is_contract {
//         notes.push("Owner is a contract (could be multisig or malicious)".to_string());
//     } else if is_eoa {
//         notes.push("Owner is an EOA (single point of failure)".to_string());
//     }
// 
//     info!(
//         token = ?token,
//         owner = ?owner_opt,
//         admin = ?admin_opt,
//         kind = ?owner_kind,
//         "Tier3: owner analysis complete"
//     );
// 
//     Ok(OwnerReport {
//         owner: owner_opt,
//         admin: admin_opt,
//         owner_kind,
//         is_renounced,
//         is_contract,
//         is_eoa,
//         notes,
//     })
// }
// 
// /// Classify address as EOA, Contract, or Zero
// async fn classify_owner_kind(
//     provider: Arc<Provider<Http>>,
//     addr: H160,
// ) -> Result<OwnerKind> {
//     if addr.is_zero() {
//         return Ok(OwnerKind::Zero);
//     }
// 
//     // Check if address has code (is contract)
//     let code = provider.get_code(addr, None).await?;
// 
//     if code.0.is_empty() {
//         Ok(OwnerKind::Eoa)
//     } else {
//         Ok(OwnerKind::Contract)
//     }
// }
// 
// // ============================================================================
// // CHECK 3: PROXY DETECTION (EIP-1967)
// // ============================================================================
// 
// /// Detect if token is a proxy contract
// ///
// /// Checks EIP-1967 storage slots:
// /// - Implementation slot: 0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc
// /// - Admin slot: 0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103
// ///
// /// Proxies are potentially dangerous because:
// /// - Admin can upgrade implementation at any time
// /// - Could change logic to honeypot after you buy
// async fn detect_proxy(
//     provider: Arc<Provider<Http>>,
//     token: H160,
// ) -> Result<ProxyReport> {
//     debug!(token = ?token, "Tier3: detecting proxy");
// 
//     // EIP-1967 storage slots
//     let impl_slot = "0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc";
//     let admin_slot = "0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103";
// 
//     // Read implementation slot
//     let impl_word = provider
//         .get_storage_at(token, impl_slot.parse().unwrap(), None)
//         .await
//         .unwrap_or(H256::zero());
// 
//     let implementation = if !impl_word.is_zero() {
//         Some(storage_word_to_h160(impl_word))
//     } else {
//         None
//     };
// 
//     // Read admin slot
//     let admin_word = provider
//         .get_storage_at(token, admin_slot.parse().unwrap(), None)
//         .await
//         .unwrap_or(H256::zero());
// 
//     let admin = if !admin_word.is_zero() {
//         Some(storage_word_to_h160(admin_word))
//     } else {
//         None
//     };
// 
//     let is_proxy = implementation.is_some();
// 
//     let mut notes = Vec::new();
//     if is_proxy {
//         notes.push("Token is a proxy (admin can upgrade logic)".to_string());
//         if let Some(impl_addr) = implementation {
//             notes.push(format!("Implementation: {:?}", impl_addr));
//         }
//         if let Some(admin_addr) = admin {
//             notes.push(format!("Proxy admin: {:?}", admin_addr));
//         }
//     }
// 
//     if is_proxy {
//         warn!(
//             token = ?token,
//             implementation = ?implementation,
//             admin = ?admin,
//             "Tier3: proxy detected (upgradeable risk)"
//         );
//     } else {
//         info!(token = ?token, "Tier3: not a proxy");
//     }
// 
//     Ok(ProxyReport {
//         is_proxy,
//         implementation,
//         admin,
//         notes,
//     })
// }
// 
// /// Convert H256 storage word to H160 address (last 20 bytes)
// fn storage_word_to_h160(word: H256) -> H160 {
//     let bytes = word.as_bytes();
//     H160::from_slice(&bytes[12..])
// }
// 
// // ============================================================================
// // CHECK 4: ROUTER ALLOWLIST
// // ============================================================================
// 
// /// Check if router is on the allowlist
// ///
// /// This ensures we're trading on known, trusted routers
// /// (Uniswap V2/V3, Sushiswap, etc.)
// async fn check_router_allowlist(
//     app: &AppCfg,
//     routers_cfg: &sniper_config::RoutersCfg,
// ) -> Result<RouterCheckReport> {
//     debug!("Tier3: checking router allowlist");
// 
//     // Get configured allowlist
//     let allowlist: Vec<H160> = app
//         .validator
//         .hot
//         .as_ref()
//         .and_then(|h| h.allowlist_routers.as_ref())
//         .map(|list| {
//             list.iter()
//                 .filter_map(|s| s.parse().ok())
//                 .collect()
//         })
//         .unwrap_or_default();
// 
//     // Current router from config
//     let current_router: H160 = routers_cfg.routers.uniswap_v2_router02
//         .parse()
//         .context("parse router address")?;
// 
//     let is_allowed = allowlist.contains(&current_router);
// 
//     let mut notes = Vec::new();
//     if is_allowed {
//         notes.push("Router is on allowlist".to_string());
//     } else {
//         notes.push(format!("Router {:?} not on allowlist (risky)", current_router));
//     }
// 
//     info!(
//         router = ?current_router,
//         is_allowed,
//         "Tier3: router check complete"
//     );
// 
//     Ok(RouterCheckReport {
//         router: current_router,
//         is_allowed,
//         notes,
//     })
// }
// 
// // ============================================================================
// // TIER 3 SCORING
// // ============================================================================
// 
// /// Calculate bonus/penalty score from Tier 3 results
// ///
// /// Bonuses (negative scores = good):
// /// - LP burned: -60
// /// - LP locked: -30
// /// - Owner renounced: -30
// /// - Owner is multisig/contract: -15
// ///
// /// Penalties (positive scores = bad):
// /// - Deployer owns >50% LP: +70
// /// - Deployer owns >20% LP: +40
// /// - Owner is EOA: +25
// /// - Proxy detected: +20
// /// - Router not allowed: +30
// fn calculate_tier3_score(
//     lp: &LpHolderReport,
//     owner: &OwnerReport,
//     proxy: &ProxyReport,
//     router: &RouterCheckReport,
//     app: &AppCfg,
// ) -> (i32, Vec<String>) {
//     let mut score = 0i32;
//     let mut flags = Vec::new();
// 
//     // LP holder bonuses/penalties
//     match lp.risk_level {
//         LpHolderRiskLevel::VeryLow => {
//             score -= app.validator.hot.as_ref()
//                 .and_then(|h| h.bonuses.as_ref())
//                 .and_then(|b| b.lp_burned_dead)
//                 .unwrap_or(-60);
//             flags.push("lp_burned".to_string());
//         }
//         LpHolderRiskLevel::Low if lp.is_lp_locked => {
//             score -= 30;
//             flags.push("lp_locked".to_string());
//         }
//         LpHolderRiskLevel::Critical => {
//             score += 70;
//             flags.push("deployer_owns_most_lp".to_string());
//         }
//         LpHolderRiskLevel::High => {
//             score += 40;
//             flags.push("deployer_owns_significant_lp".to_string());
//         }
//         LpHolderRiskLevel::Medium => {
//             score += 20;
//             flags.push("deployer_owns_some_lp".to_string());
//         }
//         _ => {}
//     }
// 
//     // Owner bonuses/penalties
//     if owner.is_renounced {
//         score -= app.validator.hot.as_ref()
//             .and_then(|h| h.bonuses.as_ref())
//             .and_then(|b| b.owner_renounced)
//             .unwrap_or(-30);
//         flags.push("owner_renounced".to_string());
//     } else if owner.is_contract {
//         score -= app.validator.hot.as_ref()
//             .and_then(|h| h.bonuses.as_ref())
//             .and_then(|b| b.multisig_owner)
//             .unwrap_or(-15);
//         flags.push("owner_is_contract".to_string());
//     } else if owner.is_eoa {
//         score += app.validator.hot.as_ref()
//             .and_then(|h| h.weights.as_ref())
//             .and_then(|w| w.owner_present_eoa)
//             .unwrap_or(25);
//         flags.push("owner_is_eoa".to_string());
//     }
// 
//     // Proxy penalty
//     if proxy.is_proxy {
//         score += 20;
//         flags.push("is_proxy".to_string());
//     }
// 
//     // Router check
//     if !router.is_allowed {
//         score += app.validator.hot.as_ref()
//             .and_then(|h| h.weights.as_ref())
//             .and_then(|w| w.router_not_allowlisted)
//             .unwrap_or(30);
//         flags.push("router_not_allowed".to_string());
//     }
// 
//     (score, flags)
// }