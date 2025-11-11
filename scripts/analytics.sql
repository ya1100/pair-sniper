-- Daily P&L summary
SELECT
    DATE(to_timestamp(buy_ts_ms / 1000)) as trade_date,
    COUNT(*) as total_trades,
    SUM(CASE WHEN net_pnl_eth > 0 THEN 1 ELSE 0 END) as wins,
    SUM(CASE WHEN net_pnl_eth < 0 THEN 1 ELSE 0 END) as losses,
    ROUND(SUM(net_pnl_eth)::numeric, 6) as total_pnl_eth,
    ROUND(AVG(net_pnl_pct)::numeric, 2) as avg_pnl_pct,
    ROUND(SUM(total_gas_eth)::numeric, 6) as total_gas_eth
FROM completed_trades
WHERE created_at > NOW() - INTERVAL '7 days'
GROUP BY trade_date
ORDER BY trade_date DESC;

-- Best trades
SELECT
    token,
    ROUND(net_pnl_eth::numeric, 6) as profit_eth,
    ROUND(net_pnl_pct::numeric, 2) as profit_pct,
    hold_duration_seconds,
    exit_reason,
    risk_score
FROM completed_trades
WHERE net_pnl_eth > 0
ORDER BY net_pnl_eth DESC
    LIMIT 10;

-- Performance by exit reason
SELECT
    exit_reason,
    COUNT(*) as count,
    AVG(net_pnl_pct) as avg_pnl_pct,
    AVG(hold_duration_seconds) as avg_hold_sec
FROM completed_trades
GROUP BY exit_reason
ORDER BY count DESC;

-- Risk vs Reward analysis
SELECT
    CASE
        WHEN risk_score < 30 THEN 'Low Risk'
        WHEN risk_score < 60 THEN 'Medium Risk'
        ELSE 'High Risk'
        END as risk_category,
    COUNT(*) as trades,
    AVG(net_pnl_pct) as avg_return_pct,
    SUM(CASE WHEN net_pnl_eth > 0 THEN 1 ELSE 0 END)::FLOAT / COUNT(*) * 100 as win_rate_pct
FROM completed_trades
WHERE risk_score IS NOT NULL
GROUP BY risk_category
ORDER BY risk_category;