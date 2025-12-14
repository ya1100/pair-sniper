
//! Core simulation logic - buy/sell swap execution

use crate::types::{SimulationResult};
use alloy_primitives::{Address, U256};
use anyhow::{Context, Result};
use ethers::{
    prelude::*,
    types::{Address as EthersAddress, U256 as EthersU256},
};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use tracing::{debug, info, warn};

// Uniswap V2 Router ABI (minimal, for swaps) - FIXED: Removed line breaks in function signatures
abigen!(
    IUniswapV2Router02,
    r#"[
        function swapExactETHForTokensSupportingFeeOnTransferTokens(uint256 amountOutMin, address[] calldata path, address to, uint256 deadline) external payable
        function swapExactTokensForETHSupportingFeeOnTransferTokens(uint256 amountIn, uint256 amountOutMin, address[] calldata path, address to, uint256 deadline) external
        function getAmountsOut(uint256 amountIn, address[] memory path) external view returns (uint256[] memory amounts)
    ]"#
);

// Minimal ERC20 ABI - FIXED: Removed commas at end and line breaks
abigen!(
    IERC20,
    r#"[
        function balanceOf(address account) external view returns (uint256)
        function approve(address spender, uint256 amount) external returns (bool)
        function decimals() external view returns (uint8)
        function transfer(address to, uint256 amount) external returns (bool)
    ]"#
);

/// Execute a buy/sell simulation
pub async fn execute_simulation(
    rpc_url: &str,
    token: Address,
    router: Address,
    weth: Address,
    test_eth_amount: f64,
    simulate_sell_flag: bool,  // FIXED: Renamed parameter to avoid shadowing
    min_tokens_threshold: U256,
    simulated_at_block: u64,
) -> Result<SimulationResult> {
    let total_start = Instant::now();

    // Create provider - FIXED: Don't wrap in Arc here
    let setup_start = Instant::now();
    let provider = Provider::<Http>::try_from(rpc_url)
        .context("failed to create provider")?;
    let setup_duration = setup_start.elapsed();


    // Create a test wallet (random, will be funded via Anvil RPC)
    let fund_start = Instant::now();
    let wallet = LocalWallet::new(&mut rand::thread_rng());
    let wallet_address = wallet.address();
    debug!(
        wallet = ?wallet_address,
        token = ?token,
        test_eth = test_eth_amount,
        "created test wallet for simulation"
    );
    // Fund the wallet with ETH using Anvil's setBalance
    fund_wallet(rpc_url, wallet_address, test_eth_amount * 2.0).await?;
    let fund_duration = fund_start.elapsed();

    // Create client - FIXED: SignerMiddleware takes Provider directly, not Arc
    let client = SignerMiddleware::new(provider, wallet);
    let client = Arc::new(client);

    // Convert addresses
    let token_addr = alloy_to_ethers(token);
    let router_addr = alloy_to_ethers(router);
    let weth_addr = alloy_to_ethers(weth);

    // Step 1: Simulate BUY
    let buy_start = Instant::now();
    let (buy_success, tokens_received, eth_spent) = simulate_buy_internal(  // FIXED: Renamed function
                                                                            &client,
                                                                            token_addr,
                                                                            router_addr,
                                                                            weth_addr,
                                                                            test_eth_amount,
    ).await?;
    // if !buy_success {
    //     return Ok(SimulationResult {
    //         buy_success: false,
    //         sell_success: false,
    //         transfer_success: false,  // NEW
    //         tokens_received: ethers_to_alloy_u256(tokens_received),
    //         eth_spent: ethers_to_alloy_u256(eth_spent),
    //         eth_recovered: U256::ZERO,
    //         round_trip_loss_pct: 100.0,
    //         failure_reason: Some("Buy simulation failed".to_string()),
    //         simulated_at_block,
    //     });
    // }

    if !buy_success {
        return Ok(SimulationResult::buy_failed("Buy transaction reverted"));
    }

    // Check if we received tokens (catches malicious transfer-to-attacker contracts)
    if tokens_received.is_zero() {
        warn!(token = ?token, "buy succeeded but received ZERO tokens");
        return Ok(SimulationResult::buy_failed(
            "Received zero tokens after buy (malicious contract detected)",
        ));
    }

    // Check minimum threshold
    let tokens_received_alloy = ethers_to_alloy_u256(tokens_received);
    if tokens_received_alloy < min_tokens_threshold {
        warn!(
            token = ?token,
            received = ?tokens_received_alloy,
            threshold = ?min_tokens_threshold,
            "received tokens below threshold"
        );
        return Ok(SimulationResult::buy_failed(
            "Received tokens below minimum threshold",
        ));
    }

    info!(
        token = ?token,
        tokens_received = ?tokens_received,
        "buy simulation successful"
    );

    // If sell simulation is disabled, return early
    if !simulate_sell_flag {  // FIXED: Use renamed variable
        return Ok(SimulationResult::success(
            tokens_received_alloy,
            U256::ZERO,
            0.0,
            Some(simulated_at_block),
        ));
    }

    let buy_duration = buy_start.elapsed();

    // Step 2: Simulate Transfer
    let transfer_start = Instant::now();
    let transfer_success = simulate_transfer_internal(
        &client,
        token_addr,
        tokens_received,
    ).await?;

    if !transfer_success {
        return Ok(SimulationResult::transfer_failed("Cannot transfer tokens to random address (honeypot)"));
    }

    let token_contract = IERC20::new(token_addr, client.clone());
    let balance_after_transfer = token_contract
        .balance_of(wallet_address)
        .call()
        .await
        .unwrap_or(EthersU256::zero());

    info!(
        token = ?token,
        balance_after_transfer = ?balance_after_transfer,
        "balance after transfer transaction"
    );

    if balance_after_transfer.is_zero() {
        warn!(token = ?token, "no tokens left after transfer transaction");
        return Ok(SimulationResult::sell_failed(
            tokens_received_alloy,
            "No tokens remaining after transfer transaction",
        ));
    }
    let transfer_duration = transfer_start.elapsed();


    // Step 3: Simulate SELL
    let sell_start = Instant::now();
    let (sell_success, eth_recovered) = simulate_sell_internal(  // FIXED: Renamed function
         &client,
         token_addr,
         router_addr,
         weth_addr,
         balance_after_transfer,
    ).await?;

    if !sell_success {
        return Ok(SimulationResult::sell_failed(
            tokens_received_alloy,
            "Sell transaction reverted (likely honeypot)",
        ));
    }

    // Calculate round-trip loss
    let loss_pct = calculate_loss_percentage(eth_spent, eth_recovered);
    let sell_duration = sell_start.elapsed();

    // info!(
    //     token = ?token,
    //     eth_spent = ?eth_spent,
    //     eth_recovered = ?eth_recovered,
    //     loss_pct = loss_pct,
    //     "sell simulation successful"
    // );

    let total_duration = total_start.elapsed();

    info!(
        token = ?token,
        total_duration_secs = total_duration.as_secs_f64(),
        setup_secs = setup_duration.as_secs_f64(),
        fund_secs = fund_duration.as_secs_f64(),
        buy_secs = buy_duration.as_secs_f64(),
        transfer_secs = transfer_duration.as_secs_f64(),
        sell_secs = sell_duration.as_secs_f64(),
        "simulation complete with detailed timing"
    );

    Ok(SimulationResult::success(
        tokens_received_alloy,
        ethers_to_alloy_u256(eth_recovered),
        loss_pct,
        Some(simulated_at_block),
    ))
}

/// Simulate buying tokens with ETH - FIXED: Renamed to avoid shadowing
async fn simulate_buy_internal(
    client: &Arc<SignerMiddleware<Provider<Http>, LocalWallet>>,
    token: EthersAddress,
    router: EthersAddress,
    weth: EthersAddress,
    eth_amount: f64,
) -> Result<(bool, EthersU256, EthersU256)> {
    let wallet_address = client.address();

    // Convert ETH to wei
    let eth_wei = parse_ether(eth_amount)?;

    // Get token balance BEFORE
    let token_contract = IERC20::new(token, client.clone());
    let balance_before = token_contract
        .balance_of(wallet_address)
        .call()
        .await
        .unwrap_or(EthersU256::zero());

    debug!(
        token = ?token,
        balance_before = ?balance_before,
        "token balance before buy"
    );

    // Build swap path: WETH -> Token
    let path = vec![weth, token];

    // Get router contract
    let router_contract = IUniswapV2Router02::new(router, client.clone());

    // Build transaction
    let deadline = current_timestamp() + 300; // 5 min

    let tx = router_contract
        .swap_exact_eth_for_tokens_supporting_fee_on_transfer_tokens(
            EthersU256::zero(), // amountOutMin = 0 for simulation
            path,
            wallet_address,
            deadline.into(),
        )
        .value(eth_wei);

    // Send transaction (not call, we want to actually execute it on Anvil)
    let pending = match tx.send().await {
        Ok(p) => p,
        Err(e) => {
            warn!(
            error = %e,
            debug = ?e,
                "buy transaction failed to send (likely revert/gas/estimation issue)");
            return Ok((false, EthersU256::zero(), eth_wei));
        }
    };

    let receipt = match pending.interval(Duration::from_millis(10)).await {  // ← CHANGE THIS LINE
        Ok(Some(r)) => r,
        Ok(None) => {
            warn!("buy transaction dropped");
            return Ok((false, EthersU256::zero(), eth_wei));
        }
        Err(e) => {
            warn!(error = %e, "buy transaction receipt error");
            return Ok((false, EthersU256::zero(), eth_wei));
        }
    };


    // Wait for receipt
    // let receipt = match pending.await {
    //     Ok(Some(r)) => r,
    //     Ok(None) => {
    //         warn!("buy transaction dropped");
    //         return Ok((false, EthersU256::zero(), eth_wei));
    //     }
    //     Err(e) => {
    //         warn!(error = %e, "buy transaction receipt error");
    //         return Ok((false, EthersU256::zero(), eth_wei));
    //     }
    // };

    // Check if transaction succeeded
    let success = receipt.status.map(|s| s.as_u64() == 1).unwrap_or(false);
    if !success {
        debug!("buy transaction reverted");
        return Ok((false, EthersU256::zero(), eth_wei));
    }

    // Get token balance AFTER
    let balance_after = token_contract
        .balance_of(wallet_address)
        .call()
        .await
        .unwrap_or(balance_before);

    debug!(
        token = ?token,
        balance_after = ?balance_after,
        "token balance after buy"
    );

    let tokens_received = balance_after.saturating_sub(balance_before);

    Ok((true, tokens_received, eth_wei))
}

/// Simulate selling tokens for ETH - FIXED: Renamed to avoid shadowing
async fn simulate_sell_internal(
    client: &Arc<SignerMiddleware<Provider<Http>, LocalWallet>>,
    token: EthersAddress,
    router: EthersAddress,
    weth: EthersAddress,
    amount_tokens: EthersU256,
) -> Result<(bool, EthersU256)> {
    let wallet_address = client.address();

    // Approve router to spend tokens
    let token_contract = IERC20::new(token, client.clone());

    debug!(token = ?token, amount = ?amount_tokens, "approving router");

    let approve_tx = token_contract.approve(router, amount_tokens);

    // Send approval
    let approve_pending = match approve_tx.send().await {
        Ok(p) => p,
        Err(e) => {
            warn!(error = %e, "approve transaction failed");
            return Ok((false, EthersU256::zero()));
        }
    };

    // Wait for approval
    // match approve_pending.await {
    //     Ok(Some(receipt)) if receipt.status.map(|s| s.as_u64()) == Some(1) => {
    //         debug!("approval successful");
    //     }
    //     _ => {
    //         warn!("approve transaction failed or reverted");
    //         return Ok((false, EthersU256::zero()));
    //     }
    // }

    // Wait for approval with faster polling
    match approve_pending.interval(Duration::from_millis(10)).await {  // ← ADD THIS
        Ok(Some(receipt)) if receipt.status.map(|s| s.as_u64()) == Some(1) => {
            debug!("approval successful");
        }
        _ => {
            warn!("approve transaction failed or reverted");
            return Ok((false, EthersU256::zero()));
        }
    }


    // Get ETH balance BEFORE sell
    let eth_before = client
        .get_balance(wallet_address, None)
        .await
        .unwrap_or(EthersU256::zero());

    // Build swap path: Token -> WETH
    let path = vec![token, weth];

    // Get router contract
    let router_contract = IUniswapV2Router02::new(router, client.clone());

    // Build transaction
    let deadline = current_timestamp() + 300;

    let tx = router_contract.swap_exact_tokens_for_eth_supporting_fee_on_transfer_tokens(
        amount_tokens,
        EthersU256::zero(), // amountOutMin = 0
        path,
        wallet_address,
        deadline.into(),
    );

    // Send transaction
    let pending = match tx.send().await {
        Ok(p) => p,
        Err(e) => {
            warn!(error = %e, "sell transaction failed to send");
            return Ok((false, EthersU256::zero()));
        }
    };

    // Wait for receipt
    // let receipt = match pending.await {
    //     Ok(Some(r)) => r,
    //     Ok(None) => {
    //         warn!("sell transaction dropped");
    //         return Ok((false, EthersU256::zero()));
    //     }
    //     Err(e) => {
    //         warn!(error = %e, "sell transaction receipt error");
    //         return Ok((false, EthersU256::zero()));
    //     }
    // };
    // Gte receipt immediately
    let receipt = match pending.interval(Duration::from_millis(10)).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            warn!("sell transaction dropped");
            return Ok((false, EthersU256::zero()));
        }
        Err(e) => {
            warn!(error = %e, "sell transaction receipt error");
            return Ok((false, EthersU256::zero()));
        }
    };


    // Check if transaction succeeded
    let success = receipt.status.map(|s| s.as_u64() == 1).unwrap_or(false);
    if !success {
        debug!("sell transaction reverted");
        return Ok((false, EthersU256::zero()));
    }

    // Get ETH balance AFTER sell
    let eth_after = client
        .get_balance(wallet_address, None)
        .await
        .unwrap_or(eth_before);

    let eth_recovered = eth_after.saturating_sub(eth_before);

    Ok((true, eth_recovered))
}

/// Fund a wallet with ETH using Anvil's setBalance RPC
async fn fund_wallet(rpc_url: &str, address: EthersAddress, eth_amount: f64) -> Result<()> {
    let client = reqwest::Client::new();

    // Convert ETH to wei hex
    let wei = (eth_amount * 1e18) as u128;
    let wei_hex = format!("0x{:x}", wei);

    let address_hex = format!("{:?}", address);

    debug!(address = address_hex, amount = wei_hex, "funding wallet");

    let response = client
        .post(rpc_url)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "method": "anvil_setBalance",
            "params": [address_hex, wei_hex],
            "id": 1
        }))
        .send()
        .await?;

    if !response.status().is_success() {
        anyhow::bail!("setBalance failed: {}", response.status());
    }

    debug!("wallet funded successfully");
    Ok(())
}

/// Test if tokens can be transferred to a random address
/// This catches honeypots that block transfer() but allow swaps
async fn simulate_transfer_internal(
    client: &Arc<SignerMiddleware<Provider<Http>, LocalWallet>>,
    token: EthersAddress,
    amount_tokens: EthersU256,
) -> Result<bool> {
    use rand::{Rng, SeedableRng};
    use rand::rngs::StdRng;

    // Use StdRng which is Send-safe (instead of thread_rng which uses Rc)
    let mut rng = StdRng::from_entropy();
    let random_bytes: [u8; 20] = rng.gen();
    let random_recipient = EthersAddress::from_slice(&random_bytes);

    // This is a known dead address that can't block transfers
    let test_recipient = EthersAddress::from_slice(&[
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0xde, 0xad,
    ]);

    // Test with 10% of tokens received (or minimum 1 token)
    // let transfer_amount = if amount_tokens > EthersU256::from(10u64) {
    //     amount_tokens / EthersU256::from(10u64)
    // } else {
    //     EthersU256::from(1u64)
    // };

    // Test with 1% of tokens received (or minimum 1 token)
    let transfer_amount = if amount_tokens > EthersU256::from(100u64) {
        amount_tokens / EthersU256::from(100u64)  // 1% instead of 10%
    } else {
        EthersU256::from(1u64)
    };

    info!(
        total_amount = ?amount_tokens,
        transfer_amount = ?transfer_amount,
        "Transfer transaction details"
    );

    let token_contract = IERC20::new(token, client.clone());

    // Attempt transfer
    match token_contract
        .transfer(random_recipient, transfer_amount)
        .send()
        .await
    {
        Ok(pending_tx) => {
            // Wait for transaction to be mined
            // match pending_tx.await {
            match pending_tx.interval(Duration::from_millis(10)).await {  // ← ADD THIS
                Ok(receipt) => {
                    if let Some(r) = receipt {
                        // Check if transaction succeeded (status == 1)
                        let success = r.status == Some(1.into());

                        if success {
                            info!(
                                to = ?random_recipient,
                                amount = ?transfer_amount,
                                "Transfer transaction successful"
                            );
                        } else {
                            warn!(
                                to = ?random_recipient,
                                amount = ?transfer_amount,
                                "Transfer transaction failed (reverted)"
                            );
                        }

                        Ok(success)
                    } else {
                        warn!("Transfer transaction: no receipt");
                        Ok(false)
                    }
                }
                Err(e) => {
                    warn!(error = %e, "Transfer transaction failed (tx await error)");
                    Ok(false)
                }
            }
        }
        Err(e) => {
            warn!(error = %e, "Transfer transaction failed (send error)");
            Ok(false)
        }
    }
}

// Helper functions
fn alloy_to_ethers(addr: Address) -> EthersAddress {
    EthersAddress::from_slice(addr.as_slice())
}

fn ethers_to_alloy_u256(val: EthersU256) -> U256 {
    let mut bytes = [0u8; 32];
    val.to_big_endian(&mut bytes);
    U256::from_be_bytes(bytes)
}

fn parse_ether(eth: f64) -> Result<EthersU256> {
    let wei = (eth * 1e18) as u128;
    Ok(EthersU256::from(wei))
}

fn current_timestamp() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn calculate_loss_percentage(spent: EthersU256, recovered: EthersU256) -> f64 {
    if spent.is_zero() {
        return 0.0;
    }

    let spent_f = u256_to_f64(spent);
    let recovered_f = u256_to_f64(recovered);

    ((spent_f - recovered_f) / spent_f) * 100.0
}

fn u256_to_f64(val: EthersU256) -> f64 {
    let mut bytes = [0u8; 32];
    val.to_big_endian(&mut bytes);

    // Simple conversion (good enough for loss calculation)
    let high = u128::from_be_bytes(bytes[0..16].try_into().unwrap());
    let low = u128::from_be_bytes(bytes[16..32].try_into().unwrap());

    (high as f64 * (1u128 << 64) as f64 + low as f64) / 1e18
}