//! Anvil process management - spawning, killing, and health checking

use crate::types::{AnvilInstance, SimulatorError};
use anyhow::{Result};
use tokio::process::Command;
use tokio::time::Instant;
use tracing::{debug, info, warn};

/// Spawn an Anvil process forked at a specific block
pub async fn spawn_anvil(
    instance: &mut AnvilInstance,
    fork_url: &str,
    fork_block: u64,
) -> Result<(), SimulatorError> {
    // Kill existing process if any
    let spawn_start = Instant::now();

    // Kill existing process if any
    let kill_start = Instant::now();
    if let Some(mut child) = instance.process_handle.take() {
        let _ = child.kill().await;
    }
    let kill_duration = kill_start.elapsed();


    info!(
        port = instance.port,
        fork_block,
        "spawning Anvil process"
    );

    // Build Anvil command
    let cmd_start = Instant::now();
    let mut cmd = Command::new("anvil");
    cmd.arg("--fork-url").arg(fork_url)
        .arg("--fork-block-number").arg(fork_block.to_string())
        .arg("--port").arg(instance.port.to_string())
        .arg("--order").arg("fifo")
        .arg("--silent") // Suppress Anvil logs
        .arg("--no-rate-limit") // Allow unlimited RPC calls
        .arg("--steps-tracing") // Better error messages
        .arg("--gas-limit").arg("30000000")  // Increase gas limit for complex contracts
        .arg("--code-size-limit").arg("50000")  // Allow larger contracts
        .stdout(std::process::Stdio::null()) // Discard stdout
        .stderr(std::process::Stdio::null()); // Discard stderr
    let cmd_duration = cmd_start.elapsed();

    // Spawn the process
    let process_start = Instant::now();
    let child = cmd.spawn()
        .map_err(|e| SimulatorError::AnvilStartFailed(format!("Failed to spawn: {}", e)))?;
    instance.process_handle = Some(child);
    instance.current_block = fork_block;
    let process_duration = process_start.elapsed();

    // Wait for Anvil to be ready
    let first_wait_start = Instant::now();
    wait_for_anvil_ready(&instance.rpc_url).await?;
    let first_wait_duration = first_wait_start.elapsed();
    let total_duration = spawn_start.elapsed();

    // info!(
    //     port = instance.port,
    //     fork_block,
    //     "Anvil ready"
    // );

    info!(
        port = instance.port,
        kill_secs = kill_duration.as_secs_f64(),
        cmd_secs = cmd_duration.as_secs_f64(),
        process_secs = process_duration.as_secs_f64(),
        first_wait_secs = first_wait_duration.as_secs_f64(),
        "anvil instance spawned and ready"
    );

    Ok(())
}

/// Kill an Anvil process
// pub async fn kill_anvil(instance: &mut AnvilInstance) -> Result<()> {
//     if let Some(mut child) = instance.process_handle.take() {
//         debug!(port = instance.port, "killing Anvil process");
//
//         match child.kill().await {
//             Ok(_) => {
//                 info!(port = instance.port, "Anvil process killed");
//             }
//             Err(e) => {
//                 warn!(port = instance.port, error = %e, "failed to kill Anvil");
//             }
//         }
//     }
//
//     Ok(())
// }

/// Wait for Anvil to be ready by polling its RPC endpoint
async fn wait_for_anvil_ready(rpc_url: &str) -> Result<(), SimulatorError> {
    use tokio::time::{sleep, Duration};

    let max_attempts = 50; // 5 seconds max (50 * 100ms)

    let wait_start = Instant::now();

    for attempt in 1..=max_attempts {
        // Try to connect
        let wait_duration = wait_start.elapsed();

        match check_anvil_health(rpc_url).await {
            Ok(true) => {
                debug!(rpc_url, attempt, "Anvil health check passed");
                return Ok(());
            }
            Ok(false) => {
                debug!(rpc_url, attempt, "Anvil not ready yet");
            }
            Err(e) => {
                debug!(rpc_url, attempt, error = %e, "Anvil connection failed");
            }
        }

        info!(
            attempts = attempt,
            wait_secs = wait_duration.as_secs_f64(),
            "anvil instance spawned and ready and duration"
        );

        sleep(Duration::from_millis(50)).await;
    }

    Err(SimulatorError::AnvilStartFailed(
        format!("Anvil at {} did not become ready within 5 seconds", rpc_url)
    ))
}

/// Check if Anvil is healthy by calling eth_blockNumber
async fn check_anvil_health(rpc_url: &str) -> Result<bool> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(500))
        .build()?;

    let response = client
        .post(rpc_url)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "method": "eth_blockNumber",
            "params": [],
            "id": 1
        }))
        .send()
        .await?;

    if !response.status().is_success() {
        return Ok(false);
    }

    let body: serde_json::Value = response.json().await?;

    // Check if we got a valid response
    Ok(body.get("result").is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore] // Only run when Anvil is available
    async fn test_spawn_and_kill_anvil() {
        let mut instance = AnvilInstance::new(9999);

        // Spawn
        let result = spawn_anvil(
            &mut instance,
            "http://localhost:8545",
            19000000,
        ).await;

        assert!(result.is_ok(), "Failed to spawn Anvil: {:?}", result);
        assert!(instance.process_handle.is_some());

        // Health check
        let health = check_anvil_health(&instance.rpc_url).await;
        assert!(health.is_ok());
        assert!(health.unwrap());

        // Kill
        // let kill_result = kill_anvil(&mut instance).await;
        // assert!(kill_result.is_ok());
        // assert!(instance.process_handle.is_none());
    }
}