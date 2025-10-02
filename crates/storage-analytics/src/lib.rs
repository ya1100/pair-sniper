
use anyhow::{Context, Result};
use alloy_primitives::{Address, B256, U256};
use sqlx::{PgPool, postgres::PgPoolOptions};

#[derive(Clone)]
pub struct Analytics {
    pool: PgPool,
}

impl Analytics {
    /// Connect using DATABASE_URL from environment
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

    /// Get the underlying pool for advanced queries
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

    /// Insert a new trade transaction
    pub async fn insert_trade_tx(
        &self,
        ts_ms: i128,
        chain_id: u64,
        tx_hash: B256,
        pair: Address,
        token: Address,
        side: &str,
        amount_in_wei: U256,
        min_out_wei: U256,
    ) -> Result<()> {
        sqlx::query!(
            r#"
            INSERT INTO trade_tx
              (tx_hash, ts_ms, chain_id, pair, token, side, amount_in_wei, min_out_wei)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ON CONFLICT (tx_hash) DO UPDATE SET
              ts_ms = EXCLUDED.ts_ms
            "#,
            Self::b256_hex(tx_hash),
            ts_ms as i64,
            chain_id as i64,
            Self::addr_hex(pair),
            Self::addr_hex(token),
            side,
            amount_in_wei.to_string(),
            min_out_wei.to_string(),
        )
            .execute(&self.pool)
            .await
            .context("insert_trade_tx failed")?;
        Ok(())
    }

    /// Insert trade fill/receipt data
    pub async fn insert_trade_fill(
        &self,
        ts_ms: i128,
        tx_hash: B256,
        block_number: Option<u64>,
        success: bool,
        gas_used: Option<u64>,
        amount_out_wei: Option<U256>,
    ) -> Result<()> {
        sqlx::query!(
            r#"
            INSERT INTO trade_fill
              (tx_hash, ts_ms, block_number, success, gas_used, amount_out_wei)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (tx_hash) DO UPDATE SET
              ts_ms = EXCLUDED.ts_ms,
              block_number = EXCLUDED.block_number,
              success = EXCLUDED.success,
              gas_used = EXCLUDED.gas_used,
              amount_out_wei = EXCLUDED.amount_out_wei
            "#,
            Self::b256_hex(tx_hash),
            ts_ms as i64,
            block_number.map(|v| v as i64),
            success,
            gas_used.map(|v| v as i64),
            amount_out_wei.map(|v| v.to_string()),
        )
            .execute(&self.pool)
            .await
            .context("insert_trade_fill failed")?;
        Ok(())
    }

    /// Open a new position or update existing
    pub async fn upsert_position_open(
        &self,
        chain_id: u64,
        token: Address,
        pair: Address,
        entry_ts_ms: i128,
        entry_tx: B256,
        size_in_wei: U256,
    ) -> Result<()> {
        sqlx::query!(
            r#"
            INSERT INTO positions 
              (token, pair, chain_id, entry_ts_ms, entry_tx, size_in_wei, open, entry_price_wei)
            VALUES ($1, $2, $3, $4, $5, $6, TRUE, NULL)
            ON CONFLICT (token) DO UPDATE SET
              pair = EXCLUDED.pair,
              chain_id = EXCLUDED.chain_id,
              entry_ts_ms = EXCLUDED.entry_ts_ms,
              entry_tx = EXCLUDED.entry_tx,
              size_in_wei = EXCLUDED.size_in_wei,
              open = TRUE
            "#,
            Self::addr_hex(token),
            Self::addr_hex(pair),
            chain_id as i64,
            entry_ts_ms as i64,
            Self::b256_hex(entry_tx),
            size_in_wei.to_string(),
        )
            .execute(&self.pool)
            .await
            .context("upsert_position_open failed")?;
        Ok(())
    }

    /// Close a position
    pub async fn close_position(&self, token: Address) -> Result<()> {
        sqlx::query!(
            r#"UPDATE positions SET open = FALSE WHERE token = $1"#,
            Self::addr_hex(token)
        )
            .execute(&self.pool)
            .await
            .context("close_position failed")?;
        Ok(())
    }

    /// Get all open positions
    pub async fn get_open_positions(&self) -> Result<Vec<OpenPosition>> {
        let rows = sqlx::query!(
            r#"
            SELECT token, pair, chain_id, entry_ts_ms, size_in_wei, entry_price_wei
            FROM positions
            WHERE open = TRUE
            ORDER BY entry_ts_ms DESC
            "#
        )
            .fetch_all(&self.pool)
            .await?;

        Ok(rows.into_iter().map(|r| OpenPosition {
            token: r.token,
            pair: r.pair,
            chain_id: r.chain_id as u64,
            entry_ts_ms: r.entry_ts_ms as i128,
            size_in_wei: r.size_in_wei,
            entry_price_wei: r.entry_price_wei,
        }).collect())
    }
}

/// Open position record
#[derive(Debug, Clone)]
pub struct OpenPosition {
    pub token: String,
    pub pair: String,
    pub chain_id: u64,
    pub entry_ts_ms: i128,
    pub size_in_wei: String,
    pub entry_price_wei: Option<String>,
}