//! Buy/Sell simulation using Anvil forks
//!
//! This crate provides functionality to simulate token trades on forked Ethereum state
//! to detect malicious contracts, honeypots, and excessive taxes.
//!
//! # Architecture
//!
//! - `SimulatorManager`: Main entry point, manages pool of Anvil instances
//! - `AnvilInstance`: Individual Anvil process management
//! - `SimulationResult`: Result of a buy/sell simulation
//!
//! # Example
//!
//! ```ignore
//! use simulator::{SimulatorManager, SimulatorConfig};
//!
//! let config = SimulatorConfig::default();
//! let manager = SimulatorManager::new(config, router_addr, weth_addr).await?;
//!
//! // Update network block (called by your block monitor)
//! manager.update_network_block(latest_block);
//!
//! // Simulate a token
//! let result = manager.simulate_buy_sell(token_addr, pair_addr).await?;
//!
//! if !result.buy_success {
//!     println!("Buy failed: {:?}", result.failure_reason);
//! }
//!
//! if result.round_trip_loss_pct > 50.0 {
//!     println!("High slippage detected: {}%", result.round_trip_loss_pct);
//! }
//! ```

mod types;
mod anvil;
mod manager;
mod rpc;
mod simulation;

// Public exports
pub use types::{SimulationResult, SimulatorConfig, SimulatorError};
pub use manager::SimulatorManager;

// Re-export commonly used types
pub use alloy_primitives::{Address, U256};