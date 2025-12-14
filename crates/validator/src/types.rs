// // crates/validator/policy.rs
// use anyhow::Result;
// use serde::Deserialize;
//
// #[derive(Debug, Clone, Deserialize)]
// pub struct Disqualifiers {
//     pub proxy_detected: bool,
//     pub lp_owned_by_deployer: bool,
//     pub sell_simulation_fail: bool,
//     pub liquidity_too_low: bool,
//     pub price_impact_too_high: bool,
// }
// #[derive(Debug, Clone, Deserialize)]
// pub struct Thresholds {
//     pub min_liquidity_eth: f64,
//     pub max_price_impact_pct: f32,
//     pub max_tax_pct: f32,
//     pub warn_tax_pct: f32,
// }
// #[derive(Debug, Clone, Deserialize)]
// pub struct Weights {
//     pub owner_present_eoa: i32,
//     pub owner_present_contract: i32,
//     pub bytecode_tax_fee_pause: i32,
//     pub router_not_allowlisted: i32,
//     pub high_sell_tax: i32,
//     pub medium_sell_tax: i32,
//     pub max_tx_or_wallet: i32,
//     pub deployer_high_supply: i32,
// }
// #[derive(Debug, Clone, Deserialize)]
// pub struct Bonuses {
//     pub owner_renounced: i32,
//     pub lp_burned_dead: i32,
//     pub multisig_owner: i32,
//     pub healthy_liquidity: i32,
// }
// #[derive(Debug, Clone, Deserialize)]
// pub struct Decisions {
//     pub max_score_for_full_buy: i32,
//     pub max_score_for_probe_buy: i32,
//     pub reject_score: i32,
// }
// #[derive(Debug, Clone, Deserialize)]
// pub struct ProbeBuy {
//     pub enabled: bool,
//     pub size_eth: f64,
//     pub auto_sell_check: bool,
// }
// #[derive(Debug, Clone)]
// pub struct Policy {
//     pub disqualifiers: Disqualifiers,
//     pub thresholds: Thresholds,
//     pub weights: Weights,
//     pub bonuses: Bonuses,
//     pub decisions: Decisions,
//     pub probe_buy: ProbeBuy,
//     pub allowlist_routers: Vec<String>,
//     // derived knobs from app cfg for convenience:
//     pub intended_buy_eth: f64,   // from trader.buy_amount_eth
//     pub timeout_ms: u64,         // from validator.timeout_ms
// }
//
// impl Default for Policy {
//     fn default() -> Self {
//         Self {
//             disqualifiers: Disqualifiers {
//                 proxy_detected: true,
//                 lp_owned_by_deployer: true,
//                 sell_simulation_fail: true,
//                 liquidity_too_low: true,
//                 price_impact_too_high: true,
//             },
//             thresholds: Thresholds {
//                 min_liquidity_eth: 1.0,
//                 max_price_impact_pct: 15.0,
//                 max_tax_pct: 30.0,
//                 warn_tax_pct: 20.0,
//             },
//             weights: Weights {
//                 owner_present_eoa: 25,
//                 owner_present_contract: 10,
//                 bytecode_tax_fee_pause: 15,
//                 router_not_allowlisted: 30,
//                 high_sell_tax: 30,
//                 medium_sell_tax: 15,
//                 max_tx_or_wallet: 20,
//                 deployer_high_supply: 20,
//             },
//             bonuses: Bonuses {
//                 owner_renounced: -30,
//                 lp_burned_dead: -60,
//                 multisig_owner: -15,
//                 healthy_liquidity: -10,
//             },
//             decisions: Decisions {
//                 max_score_for_full_buy: 39,
//                 max_score_for_probe_buy: 59,
//                 reject_score: 60,
//             },
//             probe_buy: ProbeBuy {
//                 enabled: true,
//                 size_eth: 0.01,
//                 auto_sell_check: true,
//             },
//             allowlist_routers: vec![
//                 "0xE592427A0AEce92De3Edee1F18E0157C05861564".into(),
//                 "0x7a250d5630B4cF539739dF2C5dAcb4c659F2488D".into(),
//                 "0x68b3465833fb72A70ecDF485E0e4C7bD8665Fc45".into(),
//             ],
//             intended_buy_eth: 0.02,
//             timeout_ms: 1500,
//         }
//     }
// }
//
// // ---- Build Policy from your single AppCfg ----
// pub fn policy_from_app_cfg(app: &sniper_config::AppCfg) -> Result<Policy> {
//     let mut pol = Policy::default();
//
//     // thresholds
//     if app.scanner.min_liquidity_eth > 0.0 {
//         pol.thresholds.min_liquidity_eth = app.scanner.min_liquidity_eth as f64;
//     }
//     // allow hot overrides if present
//     if let Some(h) = app.validator.hot.as_ref() {
//         if let Some(v) = h.max_price_impact_pct { pol.thresholds.max_price_impact_pct = v as f32; }
//         if let Some(v) = h.max_tax_pct           { pol.thresholds.max_tax_pct = v as f32; }
//         if let Some(v) = h.warn_tax_pct          { pol.thresholds.warn_tax_pct = v as f32; }
//         if let Some(d) = h.decisions.as_ref() {
//             if let Some(v) = d.max_score_for_full_buy  { pol.decisions.max_score_for_full_buy = v as i32; }
//             if let Some(v) = d.max_score_for_probe_buy { pol.decisions.max_score_for_probe_buy = v as i32; }
//             if let Some(v) = d.reject_score            { pol.decisions.reject_score = v as i32; }
//         }
//     }
//
//     // intended buy from trader
//     if app.trader.buy_amount_eth > 0.0 {
//         pol.intended_buy_eth = app.trader.buy_amount_eth;
//     }
//
//     // router allowlist if provided
//     if !app.validator.allowlist_routers.is_empty() {
//         pol.allowlist_routers = app.validator.allowlist_routers.clone();
//     }
//
//     // timeout
//     pol.timeout_ms = app.validator.timeout_ms.max(100);
//
//     Ok(pol)
// }
