use anyhow::{Context, Result, anyhow};
use alloy_primitives::Address;
use parking_lot::Mutex;
use rocksdb::{ColumnFamilyDescriptor, Options, DB, IteratorMode, Direction};
use serde::{Serialize, de::DeserializeOwned, Deserialize};
use std::{path::PathBuf, sync::Arc};

// Type definitions
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WethSide {
    Token0,
    Token1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PairSource {
    #[default]
    WatcherV2,
    WatcherV3,
    Scanner,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PairStatus {
    #[default]
    New,
    Armed,
    Validated,
    Rejected,
    Traded,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TradeSide {
    #[default]
    Buy,
    Sell,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PairInfo {
    pub token0: Address,
    pub token1: Address,
    pub weth_side: Option<WethSide>,
    pub created_block: u64,
    pub created_ts_ms: i128,
    #[serde(default)]
    pub source: PairSource,
    #[serde(default)]
    pub status: PairStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationJob {
    pub ts_ms: i128,
    pub pair: Address,
    #[serde(default)]
    pub token: Option<Address>,
    #[serde(default)]
    pub source: Option<PairSource>,
    #[serde(default)]
    pub block_number : Option<u64>,
    #[serde(default)]
    pub token_deployer: Option<Address>
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ValidationResult {
    pub ok: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub risk_level: Option<i32>,
    #[serde(default)]
    pub is_honeypot: Option<bool>,
    #[serde(default)]
    pub simulation_success: Option<bool>,
    #[serde(default)]
    pub liquidity_eth: Option<f64>,
    #[serde(default)]
    pub buy_simulation_success: Option<bool>,
    #[serde(default)]
    pub sell_simulation_success: Option<bool>,
    #[serde(default)]
    pub simulated_tokens_received: Option<String>,
    #[serde(default)]
    pub simulated_round_trip_loss_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradeJob {
    pub ts_ms: i128,
    pub pair: Address,
    pub token: Address,
    #[serde(default)]
    pub buy_amount_eth: Option<f64>,
    #[serde(default)]
    pub strategy: Option<String>,
    pub source: PairSource,
    pub side: TradeSide,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SellJob {
    pub ts_ms: i128,
    pub pair: Address,
    pub token: Address,
    /// Hex "0x..." of the entry/buy tx for idempotency & traceability
    pub entry_tx: Option<String>,
    /// Token amount acquired (wei), stored as string
    pub entry_amount_token_wei: Option<String>,
    /// Optional plan metadata (e.g., "tp_only"), thresholds, etc.
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub tp_pct: Option<f64>,
    #[serde(default)]
    pub sl_pct: Option<f64>,
    #[serde(default)]
    pub source: PairSource,
    #[serde(default)]
    pub retry_count: u32,
    #[serde(default)]
    pub last_error: Option<String>,
}


impl PairInfo {
    pub fn new(
        token0: Address,
        token1: Address,
        weth_side: Option<WethSide>,
        created_block: u64,
        created_ts_ms: i128,
        source: PairSource,
        status: PairStatus,
    ) -> Self {
        Self {
            token0,
            token1,
            weth_side,
            created_block,
            created_ts_ms,
            source,
            status,
        }
    }
}

impl ValidationJob {
    pub fn new(ts_ms: i128, pair: Address, token: Option<Address>, source: Option<PairSource>, block_number: Option<u64>, token_deployer: Option<Address>,) -> Self {
        Self {ts_ms, pair, token, source, block_number, token_deployer}
    }
}

impl ValidationResult {
    pub fn accepted() -> Self {
        Self { ok: true, ..Default::default() }
    }
    pub fn rejected(reason: impl Into<String>) -> Self {
        Self { ok: false, reason: Some(reason.into()), ..Default::default() }
    }
}

impl TradeJob {
    pub fn new(ts_ms: i128, pair: Address, token: Address) -> Self {
        Self {
            ts_ms,
            pair,
            token,
            buy_amount_eth: None,
            strategy: None,
            source: Default::default(),
            side: TradeSide::Buy
        }
    }
}

impl SellJob {
    pub fn new(ts_ms: i128, pair: Address, token: Address) -> Self {
        Self {
            ts_ms,
            pair,
            token,
            entry_tx: None,
            entry_amount_token_wei: None,
            plan: None,
            tp_pct: None,
            sl_pct: None,
            source: PairSource::Manual,
            retry_count: 0,
            last_error: None,
        }
    }
}

pub mod keys {
    use alloy_primitives::Address;

    #[inline]
    pub fn k_pair(chain: u64, pair: &Address) -> String {
        format!("pair:{chain}:{pair:x}")
    }
    #[inline]
    pub fn k_val_seen(chain: u64, pair: &Address) -> String {
        format!("valseen:{chain}:{pair:x}")
    }
    #[inline]
    pub fn k_val_job(chain: u64, ts_ms: i128, pair: &Address) -> String {
        // zero-padded for lexicographic sort
        format!("valjob:{chain}:{ts_ms:020}:{pair:x}")
    }
    #[inline]
    pub fn pfx_val_job(chain: u64) -> String {
        format!("valjob:{chain}:")
    }
    #[inline]
    pub fn k_val_res(chain: u64, pair: &Address) -> String {
        format!("valres:{chain}:{pair:x}")
    }
    #[inline]
    pub fn k_trade_job(chain: u64, ts_ms: i128, pair: &Address) -> String {
        format!("tradejob:{chain}:{ts_ms:020}:{pair:x}")
    }
    #[inline]
    pub fn pfx_trade_job(chain: u64) -> String {
        format!("tradejob:{chain}:")
    }

    #[inline]
    pub fn k_trade_sent(chain: u64, pair: &alloy_primitives::Address, side: &str, tag: Option<&str>) -> String {
        match tag {
            Some(t) => format!("tradesent:{chain}:{pair:x}:{side}:{t}"),
            None => format!("tradesent:{chain}:{pair:x}:{side}"),
        }
    }
    #[inline]
    pub fn k_sell_job(chain: u64, ts_ms: i128, pair: &Address) -> String {
        format!("selljob:{chain}:{ts_ms:020}:{pair:x}")
    }
    #[inline]
    pub fn pfx_sell_job(chain: u64) -> String {
        format!("selljob:{chain}:")
    }

}

#[derive(Debug)]
pub struct HotStore {
    db: Arc<DB>,
    // simple mutex to serialize drain operations per-queue (optional but avoids split-brain acks)
    drain_lock_val: Arc<Mutex<()>>,
    drain_lock_trade: Arc<Mutex<()>>,
    drain_lock_sell: Arc<Mutex<()>>,
}

// Manual Clone implementation
impl Clone for HotStore {
    fn clone(&self) -> Self {
        Self {
            db: Arc::clone(&self.db),
            drain_lock_val: Arc::new(Mutex::new(())),
            drain_lock_trade: Arc::new(Mutex::new(())),
            drain_lock_sell: Arc::new(Mutex::new(())),
        }
    }
}

impl HotStore {
    pub fn new_default() -> Result<Self> {
        // default path; feel free to move this to config later
        let mut path = PathBuf::from("data");
        std::fs::create_dir_all(&path).ok();
        path.push("hot.db");
        Self::open(path)
    }


    pub fn open(path: PathBuf) -> Result<Self> {
        let mut opts = Options::default();
        opts.create_if_missing(true);
        opts.create_missing_column_families(true);
        // LRU block cache / compression can be configured later if needed.

        let cfs = vec![
            ColumnFamilyDescriptor::new("default", Options::default()),
            ColumnFamilyDescriptor::new("pairs", Options::default()),
            ColumnFamilyDescriptor::new("val_jobs", Options::default()),
            ColumnFamilyDescriptor::new("val_seen", Options::default()),
            ColumnFamilyDescriptor::new("val_results", Options::default()),
            ColumnFamilyDescriptor::new("trade_jobs", Options::default()),
            ColumnFamilyDescriptor::new("trade_flags", Options::default()),
            ColumnFamilyDescriptor::new("sell_jobs", Options::default()),
            ColumnFamilyDescriptor::new("flags", Options::default()),
        ];

        let db = DB::open_cf_descriptors(&opts, path, cfs)?;

        Ok(Self {
            db: Arc::new(db),
            drain_lock_val: Arc::new(Mutex::new(())),
            drain_lock_trade: Arc::new(Mutex::new(())),
            drain_lock_sell: Arc::new(Mutex::new(())),
        })
    }

    // ---------- generic helpers ----------

    fn put_json<T: Serialize>(&self, cf_name: &str, key: &str, val: &T) -> Result<()> {
        let v = serde_json::to_vec(val)?;
        let cf = self.db.cf_handle(cf_name).context(format!("cf {}", cf_name))?;
        self.db.put_cf(&cf, key.as_bytes(), &v)?;
        Ok(())
    }

    fn get_json<T: DeserializeOwned>(&self, cf_name: &str, key: &str) -> Result<Option<T>> {
        let cf = self.db.cf_handle(cf_name).context(format!("cf {}", cf_name))?;
        match self.db.get_cf(&cf, key.as_bytes())? {
            Some(v) => Ok(Some(serde_json::from_slice(&v)?)),
            None => Ok(None),
        }
    }

    fn put_if_absent(&self, cf_name: &str, key: &str, val: &[u8]) -> Result<bool> {
        use rocksdb::WriteOptions;
        let mut wo = WriteOptions::default();
        wo.set_sync(false);
        let cf = self.db.cf_handle(cf_name).context(format!("cf {}", cf_name))?;
        // emulate put-if-absent: check then put (fine for our single-writer use; can be replaced by merge operator)
        if self.db.get_cf(&cf, key.as_bytes())?.is_some() {
            return Ok(false);
        }
        self.db.put_cf_opt(&cf, key.as_bytes(), val, &wo)?;
        Ok(true)
    }

    // ---------- Pairs ----------

    pub fn put_pair_if_absent(&self, chain: u64, pair: Address, info: &PairInfo) -> Result<bool> {
        let key = keys::k_pair(chain, &pair);
        let v = serde_json::to_vec(info)?;
        self.put_if_absent("pairs", &key, &v)
    }

    pub fn merge_pair_fields(&self, chain: u64, pair: Address, partial: &PairInfo) -> Result<()> {
        let key = keys::k_pair(chain, &pair);
        let mut cur: PairInfo = self.get_json("pairs", &key)?.unwrap_or(PairInfo{
            token0: partial.token0,
            token1: partial.token1,
            weth_side: partial.weth_side,
            created_block: partial.created_block,
            created_ts_ms: partial.created_ts_ms,
            source: partial.source,
            status: partial.status,
        });
        // naive "merge": prefer new non-defaults
        if partial.weth_side.is_some() { cur.weth_side = partial.weth_side; }
        if partial.created_block != 0 { cur.created_block = partial.created_block; }
        if partial.created_ts_ms != 0 { cur.created_ts_ms = partial.created_ts_ms; }
        if partial.source != PairSource::default() { cur.source = partial.source; }
        if partial.status != PairStatus::default() { cur.status = partial.status; }
        self.put_json("pairs", &key, &cur)
    }

    pub fn get_pair(&self, chain: u64, pair: Address) -> Result<Option<PairInfo>> {
        let key = keys::k_pair(chain, &pair);
        self.get_json("pairs", &key)
    }

    // ---------- Validation queue ----------

    pub fn mark_val_seen_if_new(&self, chain: u64, pair: Address) -> Result<bool> {
        let key = keys::k_val_seen(chain, &pair);
        self.put_if_absent("val_seen", &key, b"1")
    }

    pub fn enqueue_val_job(&self, chain: u64, job: &ValidationJob) -> Result<()> {
        let key = keys::k_val_job(chain, job.ts_ms, &job.pair);
        self.put_json("val_jobs", &key, job)
    }

    /// Returns (key, job). Caller must call `ack_val_job(key)`
    pub fn drain_val_jobs(&self, chain: u64, max_n: usize) -> Result<Vec<(String, ValidationJob)>> {
        let _g = self.drain_lock_val.lock(); // serialize drains to keep simple acks
        let prefix = keys::pfx_val_job(chain);
        let mut out = Vec::with_capacity(max_n);
        let mode = IteratorMode::From(prefix.as_bytes(), Direction::Forward);
        let cf = self.db.cf_handle("val_jobs").context("cf val_jobs")?;
        let iter = self.db.iterator_cf(&cf, mode);
        for item in iter {
            let (k, v) = item?;
            let ks = String::from_utf8_lossy(&k).into_owned();
            if !ks.starts_with(&prefix) { break; }
            let job: ValidationJob = serde_json::from_slice(&v)?;
            out.push((ks, job));
            if out.len() >= max_n { break; }
        }
        Ok(out)
    }

    pub fn ack_val_job(&self, key: &str) -> Result<()> {
        let cf = self.db.cf_handle("val_jobs").context("cf val_jobs")?;
        self.db.delete_cf(&cf, key.as_bytes())?;
        Ok(())
    }

    // ---------- Validation results ----------

    pub fn write_val_result(&self, chain: u64, pair: Address, res: &ValidationResult) -> Result<()> {
        let key = keys::k_val_res(chain, &pair);
        self.put_json("val_results", &key, res)
    }

    pub fn get_val_result(&self, chain: u64, pair: Address) -> Result<Option<ValidationResult>> {
        let key = keys::k_val_res(chain, &pair);
        self.get_json("val_results", &key)
    }

    // ---------- Trade queue (BUY) ----------

    pub fn enqueue_trade_job(&self, chain: u64, job: &TradeJob) -> Result<()> {
        let key = keys::k_trade_job(chain, job.ts_ms, &job.pair);
        self.put_json("trade_jobs", &key, job)
    }

    pub fn drain_trade_jobs(&self, chain: u64, max_n: usize) -> Result<Vec<(String, TradeJob)>> {
        let _g = self.drain_lock_trade.lock();
        let prefix = keys::pfx_trade_job(chain);
        let mut out = Vec::with_capacity(max_n);
        let mode = IteratorMode::From(prefix.as_bytes(), Direction::Forward);
        let cf = self.db.cf_handle("trade_jobs").context("cf trade_jobs")?;
        let iter = self.db.iterator_cf(&cf, mode);
        for item in iter {
            let (k, v) = item?;
            let ks = String::from_utf8_lossy(&k).into_owned();
            if !ks.starts_with(&prefix) { break; }
            let job: TradeJob = serde_json::from_slice(&v)?;
            out.push((ks, job));
            if out.len() >= max_n { break; }
        }
        Ok(out)
    }

    pub fn ack_trade_job(&self, key: &str) -> Result<()> {
        let cf = self.db.cf_handle("trade_jobs").context("cf trade_jobs")?;
        self.db.delete_cf(&cf, key.as_bytes())?;
        Ok(())
    }

    // ---------- Sell queue (handoff from BUY) ----------
    pub fn enqueue_sell_job(&self, chain: u64, job: &SellJob) -> Result<()> {
        let key = keys::k_sell_job(chain, job.ts_ms, &job.pair);
        self.put_json("sell_jobs", &key, job)
    }

    pub fn drain_sell_jobs(&self, chain: u64, max_n: usize) -> Result<Vec<(String, SellJob)>> {
        let _g = self.drain_lock_sell.lock();
        let prefix = keys::pfx_sell_job(chain);
        let mut out = Vec::with_capacity(max_n);
        let mode = IteratorMode::From(prefix.as_bytes(), Direction::Forward);
        let cf = self.db.cf_handle("sell_jobs").context("cf sell_jobs")?;
        let iter = self.db.iterator_cf(&cf, mode);
        for item in iter {
            let (k, v) = item?;
            let ks = String::from_utf8_lossy(&k).into_owned();
            if !ks.starts_with(&prefix) { break; }
            let job: SellJob = serde_json::from_slice(&v)?;
            out.push((ks, job));
            if out.len() >= max_n { break; }
        }
        Ok(out)
    }

    pub fn ack_sell_job(&self, key: &str) -> Result<()> {
        let cf = self.db.cf_handle("sell_jobs").context("cf sell_jobs")?;
        self.db.delete_cf(&cf, key.as_bytes())?;
        Ok(())
    }

    // pub fn update_sell_job(&self, key: &str, job: &SellJob) -> Result<()> {
    //     // Re-serialize and update the job in RocksDB
    //     let cf = self.db.cf_handle("sell_jobs")
    //         .ok_or_else(|| anyhow!("sell_jobs CF not found"))?;
    //
    //     let val = serde_json::to_vec(job)?;
    //     self.db.put_cf(cf, key.as_bytes(), &val)?;
    //     Ok(())
    // }

    /// Update an existing sell job (for retry tracking)
    pub fn update_sell_job(&self, key: &str, job: &SellJob) -> Result<()> {
        let cf = self.db.cf_handle("sell_jobs")
            .ok_or_else(|| anyhow!("sell_jobs CF not found"))?;

        let val = serde_json::to_vec(job)?;
        self.db.put_cf(cf, key.as_bytes(), &val)?;
        Ok(())
    }



    // ---------- Trade sent flags (idempotency) ----------

    /// New, extended idempotency marker: includes side and optional tag (e.g. entry tx).
    /// Stored in "flags" CF.
    pub fn mark_trade_sent_if_new_ext(
        &self,
        chain: u64,
        pair: Address,
        side: &str,
        tag_hex: Option<&str>,
    ) -> Result<bool> {
        let k = keys::k_trade_sent(chain, &pair, side, tag_hex);
        self.put_if_absent("flags", &k, b"1")
    }

    /// Backward-compatible helper for older BUY paths (marks BUY without tag).
    pub fn mark_trade_sent_if_new(&self, chain: u64, pair: Address) -> Result<bool> {
        self.mark_trade_sent_if_new_ext(chain, pair, "BUY", None)
    }

}