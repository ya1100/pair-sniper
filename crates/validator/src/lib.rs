// Hot-only validator (validate_job + types)
pub mod checks;

// Worker loop that drains jobs and calls hot::validate_job
mod worker;

// Public entrypoints used by your daemon
pub use worker::start_worker as start_validator_worker;

// (Optional) re-export if other crates want to inspect decisions/results
pub use checks::{Decision, EngineResult, validate_job};
