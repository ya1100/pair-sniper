-- WARNING: this will recreate the table to match current code expectations.
-- Uncomment the next line if you want to drop an existing table first.
-- DROP TABLE IF EXISTS completed_trades;

-- Create completed_trades table aligned with current code:
-- - crates/storage-analytics/src/lib.rs (insert_complete_trade)
-- - crates/trader/src/sell.rs (persist_complete_trade -> insert_complete_trade)
--
-- Notes:
-- - Amounts in raw wei are stored as TEXT (hex-decimal strings from U256.to_string()).
-- - Human-readable amounts and P&L are stored as DECIMAL with fixed precision.
-- - We do not include optional analytics fields (exit_reason, target_tp_pct, risk_score, etc.)
--   because current code does not supply or insert them.

CREATE TABLE IF NOT EXISTS completed_trades (
    -- Primary Key
    id BIGSERIAL PRIMARY KEY,

    -- Trade Identification
    chain_id BIGINT NOT NULL,
    token TEXT NOT NULL,                         -- 0x… hex (checksummed not enforced)
    pair  TEXT NOT NULL,                         -- 0x… hex

    -- BUY side (raw on-chain)
    buy_tx TEXT NOT NULL,                        -- 0x… tx hash
    buy_ts_ms BIGINT NOT NULL,                   -- milliseconds
    buy_block BIGINT,                            -- block number
    buy_eth_in TEXT NOT NULL,                    -- raw wei as string
    buy_tokens_out TEXT,                         -- raw token amount wei as string (nullable)
    buy_gas_used BIGINT,                         -- gas units (nullable)

    -- SELL side (raw on-chain)
    sell_tx TEXT NOT NULL,                       -- 0x… tx hash
    sell_ts_ms BIGINT NOT NULL,                  -- milliseconds
    sell_block BIGINT,                           -- block number
    sell_tokens_in TEXT NOT NULL,                -- raw token amount wei as string
    sell_eth_out TEXT NOT NULL,                  -- raw wei as string
    sell_gas_used BIGINT,                        -- gas units (nullable)

    -- Human-readable computed metrics (from code)
    buy_eth_amount  DECIMAL(20, 9),              -- ETH (human readable)
    sell_eth_amount DECIMAL(20, 9),              -- ETH (human readable)
    token_amount    DECIMAL(30, 9),              -- tokens (human readable, nullable)

    gross_pnl_eth DECIMAL(20, 9),                -- ETH before gas
    gross_pnl_pct DECIMAL(10, 4),                -- %
    total_gas_eth DECIMAL(20, 9),                -- ETH (estimated)
    net_pnl_eth   DECIMAL(20, 9),                -- ETH after gas
    net_pnl_pct   DECIMAL(10, 4),                -- %

    -- Holding time
    hold_duration_ms BIGINT,
    hold_duration_seconds INT,

    -- Status/metadata
    trade_status TEXT DEFAULT 'completed',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    -- Uniqueness
    CONSTRAINT unique_trade UNIQUE (chain_id, token, buy_tx)
);

-- Indexes for common analytics queries

-- Performance queries
CREATE INDEX IF NOT EXISTS idx_trades_pnl_eth ON completed_trades (net_pnl_eth DESC);
CREATE INDEX IF NOT EXISTS idx_trades_pnl_pct ON completed_trades (net_pnl_pct DESC);

-- Time-based queries
CREATE INDEX IF NOT EXISTS idx_trades_buy_ts ON completed_trades (buy_ts_ms DESC);
CREATE INDEX IF NOT EXISTS idx_trades_created_at ON completed_trades (created_at DESC);
CREATE INDEX IF NOT EXISTS idx_trades_hold_seconds ON completed_trades (hold_duration_seconds);

-- Token/pair lookups
CREATE INDEX IF NOT EXISTS idx_trades_token ON completed_trades (token);
CREATE INDEX IF NOT EXISTS idx_trades_pair ON completed_trades (pair);
CREATE INDEX IF NOT EXISTS idx_trades_chain ON completed_trades (chain_id);

-- Transaction lookups
CREATE INDEX IF NOT EXISTS idx_trades_buy_tx ON completed_trades (buy_tx);
CREATE INDEX IF NOT EXISTS idx_trades_sell_tx ON completed_trades (sell_tx);

-- Composite status/time query
CREATE INDEX IF NOT EXISTS idx_trades_chain_status_ts
ON completed_trades (chain_id, trade_status, buy_ts_ms DESC);