//! Multi-tier validation system (independent of checks.rs)
//!
//! - Tier 1: Critical pre-flight checks (< 2s, fail-fast)
//! - Tier 2: High-risk analysis (2-3s, informs scoring)
//! - Tier 3: Secondary analysis (optional, can run post-decision)

pub mod types;
pub mod helpers;
pub mod tier1_critical;
pub mod tier2_risk;
pub mod tier3_secondary;

pub use types::*;



pub use tier1_critical::{run_tier1_checks, Tier1Result};
pub use tier2_risk::run_tier2_checks;
// pub use tier3_secondary::run_tier3_checks;

// pub use types::{Decision, EngineResult, OverallRiskLevel, DeployerHoldingsReport, CriticalBytecodeReport};
// pub use tier2_risk::run_tier2_checks; // TODO: implement next
// pub use tier3_secondary::run_tier3_checks; // TODO: implement later