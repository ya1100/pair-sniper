use anyhow::Result;

pub struct HotStore;

impl HotStore {
    pub fn new_default() -> Result<Self> {
        // TODO: open RocksDB / SQLite WAL
        Ok(HotStore)
    }
}