use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::fs;
use tracing::{warn};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::portals;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PriceRecord {
    ts_unix: i64,
    price_usd: f64,
}

#[derive(Debug)]
struct Inner {
    last_price: Option<f64>,
    last_updated: Option<SystemTime>,
}

#[derive(Clone)]
pub struct EthPriceCache {
    inner: std::sync::Arc<Mutex<Inner>>,
    persistence_path: Option<PathBuf>,
    max_age: Duration,
    portals_api_key: String,
}

impl EthPriceCache {
    pub async fn new_with_portals(
        portals_api_key: String,
        persistence_path: Option<PathBuf>,
        max_age: Duration,
    ) -> Result<Self> {
        let mut inner = Inner {
            last_price: None,
            last_updated: None,
        };

        if let Some(path) = &persistence_path {
            if let Ok(record) = Self::read_from_disk(path) {
                let ts = UNIX_EPOCH + Duration::from_secs(record.ts_unix as u64);
                inner.last_price = Some(record.price_usd);
                inner.last_updated = Some(ts);
            }
        }

        Ok(Self {
            inner: std::sync::Arc::new(Mutex::new(inner)),
            persistence_path,
            max_age,
            portals_api_key,
        })
    }

    pub async fn get_or_refresh(&self) -> Result<f64> {
        {
            let inner = self.inner.lock().await;
            if let (Some(price), Some(last_updated)) =
                (inner.last_price, inner.last_updated)
            {
                if let Ok(age) = last_updated.elapsed() {
                    if age <= self.max_age {
                        return Ok(price);
                    }
                } else {
                    return Ok(price);
                }
            }
        }

        let fresh_price = match portals::fetch_eth_price(&self.portals_api_key).await {
            Ok(p) => p,
            Err(e) => {
                warn!(error = %e, "EthPriceCache: failed to refresh ETH price from Portals");
                let inner = self.inner.lock().await;
                return inner.last_price
                    .ok_or_else(|| anyhow::anyhow!("No cached price available and refresh failed: {}", e));
            }
        };

        {
            let mut inner = self.inner.lock().await;
            inner.last_price = Some(fresh_price);
            inner.last_updated = Some(SystemTime::now());
        }

        if let Some(path) = &self.persistence_path {
            if let Err(e) = Self::write_to_disk(path, fresh_price) {
                warn!(error = %e, "EthPriceCache: failed to persist price to disk");
            }
        }

        Ok(fresh_price)
    }

    fn read_from_disk(path: &PathBuf) -> Result<PriceRecord> {
        let data = fs::read_to_string(path)
            .with_context(|| format!("reading price cache file: {}", path.display()))?;
        let record: PriceRecord =
            serde_json::from_str(&data).context("parsing price cache JSON")?;
        Ok(record)
    }


    fn write_to_disk(path: &PathBuf, price: f64) -> Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        let record = PriceRecord {
            ts_unix: now,
            price_usd: price,
        };

        let json = serde_json::to_string(&record).context("serializing price record")?;

        // Create parent directory if it doesn't exist
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating directory: {}", parent.display()))?;
        }

        fs::write(path, json)
            .with_context(|| format!("writing price cache file: {}", path.display()))?;

        Ok(())
    }
}
