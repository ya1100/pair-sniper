-- Trade submissions (tx we attempted to send)
create table if not exists trade_tx (
                                        tx_hash        text primary key,
                                        ts_ms          bigint not null,
                                        chain_id       bigint not null,
                                        pair           text   not null,
                                        token          text   not null,
                                        side           text   not null check (side in ('buy','sell')),
    amount_in_wei  text   not null,           -- store as text to avoid precision loss
    min_out_wei    text   not null            -- store as text to avoid precision loss
    );

-- Fills/receipts for submitted txs (one row per observed inclusion)
create table if not exists trade_fill (
                                          tx_hash         text    not null references trade_tx(tx_hash) on delete cascade,
    ts_ms           bigint  not null,      -- time we recorded the receipt
    block_number    bigint  not null,
    success         boolean not null,
    gas_used        bigint,
    amount_out_wei  text,                  -- present if success=true
    error_text      text,                  -- present if success=false
    primary key (tx_hash, block_number)
    );

-- Open positions (simple, one row per token/pair/chain; expand later)
create table if not exists positions (
                                         id              bigserial primary key,
                                         token           text   not null,
                                         pair            text   not null,
                                         chain_id        bigint not null,
                                         entry_ts_ms     bigint not null,
                                         entry_tx        text   not null references trade_tx(tx_hash) on delete restrict,
    size_in_wei     text   not null,     -- position size in wei (text for precision)
    open            boolean not null default true,
    exit_ts_ms      bigint,
    exit_tx         text,
    pnl_eth         double precision,    -- optional realized PnL in ETH
    entry_price_wei text,                -- optional (if you compute quotes)
    exit_price_wei  text                 -- optional
    );

-- Helpful indexes
create index if not exists idx_trade_tx_token      on trade_tx(token);
create index if not exists idx_trade_tx_pair       on trade_tx(pair);
create index if not exists idx_trade_fill_tx       on trade_fill(tx_hash);
create index if not exists idx_positions_open      on positions(open);
create index if not exists idx_positions_token     on positions(token);
create index if not exists idx_positions_pair      on positions(pair);
