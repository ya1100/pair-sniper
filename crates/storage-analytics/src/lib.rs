use anyhow::{Context, Result};
use alloy_primitives::{Address, B256, U256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use sqlx::types::BigDecimal;
use std::str::FromStr;


#[derive(Clone)]
pub struct Analytics {
    pool: PgPool,
}

impl Analytics {
    pub async fn connect_from_env() -> Result<Self> {
        let url = std::env::var("DATABASE_URL")
            .context("DATABASE_URL environment variable is required")?;
        Self::connect(&url).await
    }

    /// Connect to Postgres with the given URL
    pub async fn connect(url: &str) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .min_connections(2)
            .connect(url)
            .await
            .context("failed to connect to postgres")?;

        Ok(Self { pool })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    // Helper functions for formatting
    #[inline]
    fn addr_hex(a: Address) -> String {
        format!("{a:x}")
    }

    #[inline]
    fn b256_hex(h: B256) -> String {
        format!("{h:x}")
    }

    #[inline]
    fn bd9(v: f64) -> BigDecimal {
        // 9 decimal places (e.g., ETH amounts)
        BigDecimal::from_str(&format!("{:.9}", v)).unwrap_or_else(|_| BigDecimal::from(0))
    }

    #[inline]
    fn bd4(v: f64) -> BigDecimal {
        // 4 decimal places (e.g., percentages)
        BigDecimal::from_str(&format!("{:.4}", v)).unwrap_or_else(|_| BigDecimal::from(0))
    }

    pub async fn insert_complete_trade(
        &self,
        chain_id: u64,
        token: Address,
        pair: Address,
        buy_tx: B256,
        buy_ts_ms: i128,
        buy_block: Option<u64>,
        buy_eth_in: U256,
        buy_tokens_out: Option<U256>,
        buy_gas_used: Option<u64>,
        sell_tx: B256,
        sell_ts_ms: i128,
        sell_block: Option<u64>,
        sell_tokens_in: U256,
        sell_eth_out: U256,
        sell_gas_used: Option<u64>,
    ) -> Result<()> {
        let buy_eth_amount_f = u256_to_f64(&buy_eth_in);
        let sell_eth_amount_f = u256_to_f64(&sell_eth_out);
        let token_amount_f = buy_tokens_out.map(|t| u256_to_f64(&t));

        // Calculate hold duration
        let hold_duration_ms = sell_ts_ms - buy_ts_ms;
        let hold_duration_seconds = (hold_duration_ms / 1000) as i32;

        // Calculate P&L
        let gross_pnl_eth_f = sell_eth_amount_f - buy_eth_amount_f;
        let gross_pnl_pct_f = if buy_eth_amount_f > 0.0 {
            (gross_pnl_eth_f / buy_eth_amount_f) * 100.0
        } else { 0.0 };

        // Gas estimate (improve later with real gas price if available)
        // Will enhance later with real gas price if available
        let avg_gas_price_wei = 20_000_000_000u128; // 20 gwei
        let buy_gas_cost_eth_f = buy_gas_used.unwrap_or(0) as f64 * avg_gas_price_wei as f64 / 1e18;
        let sell_gas_cost_eth_f = sell_gas_used.unwrap_or(0) as f64 * avg_gas_price_wei as f64 / 1e18;
        let total_gas_eth_f = buy_gas_cost_eth_f + sell_gas_cost_eth_f;

        let net_pnl_eth_f = gross_pnl_eth_f - total_gas_eth_f;
        let net_pnl_pct_f = if buy_eth_amount_f > 0.0 {
            (net_pnl_eth_f / buy_eth_amount_f) * 100.0
        } else { 0.0 };

        // Convert to BigDecimal for DECIMAL/NUMERIC columns
        let buy_eth_amount = Self::bd9(buy_eth_amount_f);
        let sell_eth_amount = Self::bd9(sell_eth_amount_f);
        let token_amount = token_amount_f.map(Self::bd9);

        let gross_pnl_eth = Self::bd9(gross_pnl_eth_f);
        let gross_pnl_pct = Self::bd4(gross_pnl_pct_f);
        let total_gas_eth = Self::bd9(total_gas_eth_f);
        let net_pnl_eth = Self::bd9(net_pnl_eth_f);
        let net_pnl_pct = Self::bd4(net_pnl_pct_f);

        sqlx::query!(
        r#"
        INSERT INTO completed_trades (
            chain_id, token, pair,

            buy_tx, buy_ts_ms, buy_block, buy_eth_in, buy_tokens_out, buy_gas_used,
            sell_tx, sell_ts_ms, sell_block, sell_tokens_in, sell_eth_out, sell_gas_used,

            buy_eth_amount, sell_eth_amount, token_amount,

            gross_pnl_eth, gross_pnl_pct,
            total_gas_eth, net_pnl_eth, net_pnl_pct,

            hold_duration_ms, hold_duration_seconds,

            trade_status
        ) VALUES (
            $1, $2, $3,
            $4, $5, $6, $7, $8, $9,
            $10, $11, $12, $13, $14, $15,
            $16, $17, $18,
            $19, $20,
            $21, $22, $23,
            $24, $25,
            'completed'
        )
        "#,
        chain_id as i64,
        Self::addr_hex(token),
        Self::addr_hex(pair),

        Self::b256_hex(buy_tx),
        buy_ts_ms as i64,
        buy_block.map(|v| v as i64),
        buy_eth_in.to_string(),
        buy_tokens_out.map(|v| v.to_string()),
        buy_gas_used.map(|v| v as i64),

        Self::b256_hex(sell_tx),
        sell_ts_ms as i64,
        sell_block.map(|v| v as i64),
        sell_tokens_in.to_string(),
        sell_eth_out.to_string(),
        sell_gas_used.map(|v| v as i64),

        buy_eth_amount,
        sell_eth_amount,
        token_amount,

        gross_pnl_eth,
        gross_pnl_pct,
        total_gas_eth,
        net_pnl_eth,
        net_pnl_pct,

        hold_duration_ms as i64,
        hold_duration_seconds,
    )
            .execute(&self.pool)
            .await
            .context("insert_complete_trade failed")?;

        Ok(())
    }
}

fn u256_to_f64(v: &U256) -> f64 {
    let s = v.to_string();
    let val: f64 = s.parse().unwrap_or(0.0);
    val / 1e18
}