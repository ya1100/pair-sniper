// Hot-only validator (validate_job + types)
pub mod hot;

// Worker loop that drains jobs and calls hot::validate_job
mod worker;
mod sim;
mod types;
mod checks;
mod validate;

// Public entrypoints used by your daemon
pub use worker::start_worker as start_validator_worker;

// (Optional) re-export if other crates want to inspect decisions/results
pub use checks::{Decision, EngineResult, validate_job};

// New validation logic - v2
// pub use hot::types::{Decision, EngineResult, OverallRiskLevel};
// pub use validate::validate_job_v2;

