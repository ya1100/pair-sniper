//! Simulator manager - pool of Anvil instances with lazy refresh
use crate::anvil::{spawn_anvil};
use crate::rpc::AnvilRpcClient;
use crate::simulation::execute_simulation;
use crate::types::{AnvilInstance, SimulationResult, SimulatorConfig, SimulatorError};
use alloy_primitives::{Address, U256};
use anyhow::{Context, Result};
// FIXED: Use tokio Mutex instead of parking_lot
use tokio::sync::Mutex;  // Changed from parking_lot::Mutex
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tracing::{debug, info, warn};


/// Manages a pool of Anvil instances for concurrent simulations
pub struct SimulatorManager {
    config: SimulatorConfig,
    instances: Arc<Mutex<Vec<AnvilInstance>>>,
    fork_url: String,
    router_address: Address,
    weth_address: Address,

    /// Current block number all instances are forked at
    current_block: Arc<AtomicU64>,

    /// Latest network block (updated by external monitoring)
    latest_network_block: Arc<AtomicU64>,
}

impl SimulatorManager {
    /// Create a new simulator manager
    ///
    /// # Arguments
    /// * `config` - Simulator configuration
    /// * `router` - Uniswap V2 router address
    /// * `weth` - WETH token address
    pub async fn new(
        config: SimulatorConfig,
        router_address: Address,
        weth_address: Address,
    ) -> Result<Self> {
        info!(
            pool_size = config.pool_size,
            base_port = config.base_port,
            fork_url = %config.fork_url,
            "initializing simulator manager"
        );

        // Validate config
        if config.pool_size == 0 {
            return Err(SimulatorError::ConfigError("pool_size must be > 0".to_string()).into());
        }
        if config.pool_size > 10 {
            warn!(pool_size = config.pool_size, "large pool size may consume significant resources");
        }

        // Create instances (not started yet)
        let mut instances = Vec::with_capacity(config.pool_size);
        for i in 0..config.pool_size {
            let port = config.base_port + i as u16;
            instances.push(AnvilInstance::new(port));
        }

        let manager = Self {
            config: config.clone(),
            instances: Arc::new(Mutex::new(instances)),
            fork_url: config.fork_url.clone(),
            router_address,
            weth_address,
            current_block: Arc::new(AtomicU64::new(0)),
            latest_network_block: Arc::new(AtomicU64::new(0)),
        };

        // Start all instances at latest block
        manager.refresh_all_instances().await?;

        Ok(manager)
    }

    /// Update the latest network block (called by external block monitor)
    pub fn update_network_block(&self, block: u64) {
        let old = self.latest_network_block.swap(block, Ordering::Relaxed);
        if block > old {
            debug!(old_block = old, new_block = block, "network block updated");
        }
    }

    /// Get current simulator block
    pub fn current_block(&self) -> u64 {
        self.current_block.load(Ordering::Relaxed)
    }

    /// Get latest network block
    pub fn latest_network_block(&self) -> u64 {
        self.latest_network_block.load(Ordering::Relaxed)
    }

    /// Simulate a buy/sell round-trip for a token
    ///
    /// This is the main entry point for validations.
    /// It automatically handles lazy refresh if needed.
    pub async fn simulate_buy_sell(
        &self,
        token: Address,
        _pair: Address,
    ) -> Result<SimulationResult> {
        // Lazy refresh: check if we need to update to latest block
        let network_block = self.latest_network_block.load(Ordering::Relaxed);
        let current_block = self.current_block.load(Ordering::Relaxed);

        if network_block > current_block {
            info!(
                current = current_block,
                latest = network_block,
                "lazy refresh triggered"
            );
            self.refresh_all_instances().await?;
        }

        // Acquire an available instance
        let (instance_idx, rpc_url, current_block) = self.acquire_instance().await?;

        info!(
            token = ?token,
            instance_port = instance_idx + self.config.base_port as usize,
            block = current_block,
            "starting simulation"
        );

        // Perform simulation
        let result = self
            .do_simulation(&rpc_url, token, current_block)
            .await
            .unwrap_or_else(|e| {
                warn!(error = %e, "simulation error");
                SimulationResult::buy_failed(format!("Simulation error: {}", e))
            });

        // Release instance
        self.release_instance(instance_idx).await;  // Added .await

        Ok(result)
    }


    /// Acquire an available Anvil instance from the pool
    /// Returns (index, rpc_url, current_block)
    async fn acquire_instance(&self) -> Result<(usize, String, u64), SimulatorError> {
        use tokio::time::{sleep, Duration};

        // Try for up to 5 seconds to get an instance
        for _ in 0..50 {
            // FIXED: Scope the lock properly with tokio Mutex
            {
                let mut instances = self.instances.lock().await;  // Added .await

                // Find first available instance
                for (idx, instance) in instances.iter_mut().enumerate() {
                    if !instance.in_use {
                        instance.in_use = true;
                        let rpc_url = instance.rpc_url.clone();
                        let block = instance.current_block;

                        debug!(idx, port = instance.port, "instance acquired");

                        // Return data BEFORE dropping lock
                        return Ok((idx, rpc_url, block));
                    }
                }
            } // Lock dropped here automatically

            // All busy, wait and retry
            sleep(Duration::from_millis(100)).await;
        }

        Err(SimulatorError::NoAvailableInstance)
    }

    /// Release an instance back to the pool
    async fn release_instance(&self, idx: usize) {  // FIXED: Made async
        let mut instances = self.instances.lock().await;  // Added .await
        if let Some(instance) = instances.get_mut(idx) {
            instance.in_use = false;
            debug!(idx, "instance released");
        }
    }


    /// Refresh all Anvil instances to the latest network block
    async fn refresh_all_instances(&self) -> Result<()> {
        let network_block = self.latest_network_block.load(Ordering::Relaxed);

        // If network block is not set yet, fetch it from the fork source
        let target_block = if network_block == 0 {
            // FIXED: Add missing import
            use ethers::providers::Middleware;

            // Connect to fork source and get latest block
            let provider = ethers::providers::Provider::<ethers::providers::Http>::try_from(
                self.fork_url.as_str(),
            )
                .context("failed to create provider for fork source")?;

            let latest = provider
                .get_block_number()
                .await
                .context("failed to get latest block from fork source")?;

            let block = latest.as_u64();
            self.latest_network_block.store(block, Ordering::Relaxed);
            info!(block, "fetched latest block from fork source");
            block
        } else {
            network_block
        };

        info!(target_block, "refreshing all Anvil instances");

        // Wait for all instances to be free
        self.wait_for_all_idle().await;

        // Restart each instance
        let mut instances = self.instances.lock().await;  // Added .await
        for instance in instances.iter_mut() {
            spawn_anvil(instance, &self.fork_url, target_block)
                .await
                .context("failed to spawn Anvil during refresh")?;
        }
        drop(instances);

        // Update current block
        self.current_block.store(target_block, Ordering::Relaxed);

        info!(block = target_block, "all instances refreshed");
        Ok(())
    }

    /// Wait for all instances to become idle
    async fn wait_for_all_idle(&self) {
        use tokio::time::{sleep, Duration};

        loop {
            let instances = self.instances.lock().await;  // Added .await
            let all_idle = instances.iter().all(|inst| !inst.in_use);
            drop(instances);

            if all_idle {
                break;
            }

            debug!("waiting for instances to become idle");
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// Perform the actual simulation on a specific Anvil instance
    async fn do_simulation(
        &self,
        rpc_url: &str,
        token: Address,
        simulated_at_block: u64,
    ) -> Result<SimulationResult> {
        let rpc = AnvilRpcClient::new(rpc_url.to_string());

        // Take snapshot for isolation
        let snapshot_id = rpc
            .take_snapshot()
            .await
            .context("failed to take snapshot")?;

        // Run simulation
        let min_threshold = U256::from_str_radix(&self.config.min_tokens_threshold, 10)
            .unwrap_or(U256::from(1000u64));

        let result = execute_simulation(
            rpc_url,
            token,
            self.router_address,
            self.weth_address,
            self.config.test_buy_eth,
            self.config.simulate_sell,
            min_threshold,
            simulated_at_block,
        )
            .await;

        // Always revert, even on error
        if let Err(e) = rpc.revert_snapshot(&snapshot_id).await {
            warn!(error = %e, "failed to revert snapshot");
        }

        result
    }
}

impl Drop for SimulatorManager {
    fn drop(&mut self) {
        info!("shutting down simulator manager");

        // Drop can't be async, so we must NOT `.await` here.
        // Use a non-blocking try_lock on the tokio Mutex.
        match self.instances.try_lock() {
            Ok(instances) => {
                for instance in instances.iter() {
                    if let Some(handle) = &instance.process_handle {
                        info!(port = instance.port, "killing Anvil process (best effort)");
                        if let Some(pid) = handle.id() {
                            #[cfg(unix)]
                            {
                                use std::process::Command;
                                let _ = Command::new("kill")
                                    .arg("-9")
                                    .arg(pid.to_string())
                                    .output();
                            }
                        }
                    }
                }
            }
            Err(_) => {
                // Lock is held by another task; we can't safely wait here
                warn!("SimulatorManager dropped while instances lock is held; skipping kill");
            }
        }
    }

    // fn drop(&mut self) {
    //     info!("shutting down simulator manager");
    //
    //     // FIXED: Drop can't be async, so we use blocking lock
    //     // We'll use a runtime handle to block on the async lock
    //
    //     // let instances = futures_util::executor::block_on(self.instances.lock());
    //     // let instances = futures::executor::block_on(self.instances.lock());
    //     let instances = self.instances.lock().await;
    //
    //
    //
    //     for instance in instances.iter() {
    //         if let Some(handle) = &instance.process_handle {
    //             info!(port = instance.port, "killing Anvil process");
    //             // Best effort kill (can't await in Drop)
    //             let pid = handle.id();
    //             if let Some(pid) = pid {
    //                 #[cfg(unix)]
    //                 {
    //                     use std::process::Command;
    //                     let _ = Command::new("kill")
    //                         .arg("-9")
    //                         .arg(pid.to_string())
    //                         .output();
    //                 }
    //             }
    //         }
    //     }
    // }
}
