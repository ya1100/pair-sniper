use alloy_primitives::{Address, B256, U256};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};
use std::collections::{VecDeque};
use time::OffsetDateTime;


#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Candidate {
    pub pair: Address,
    pub token0: Address,
    pub token1: Address,
    pub first_seen: i128,   // epoch millis
    pub expires_at: i128,   // epoch millis (TTL)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Armed {
    pub token: Address,    // non-WETH token we intend to snipe
    pub pair: Address,     // pair/pool address
    pub armed_at: i128,    // ms
    pub expires_at: i128,  // ms
}

/// In-memory position tracking (hot path)
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HotPosition {
    pub token: Address,
    pub pair: Address,
    pub chain_id: u64,

    // Buy data
    pub buy_tx: B256,
    pub buy_ts_ms: i128,
    pub buy_block: Option<u64>,
    pub buy_eth_in: U256,
    pub buy_tokens_out: Option<U256>,  // actual received (from receipt logs if needed)
    pub buy_gas_used: Option<u64>,

    // Sell data (filled when sell completes)
    pub sell_tx: Option<B256>,
    pub sell_ts_ms: Option<i128>,
    pub sell_block: Option<u64>,
    pub sell_tokens_in: Option<U256>,
    pub sell_eth_out: Option<U256>,
    pub sell_gas_used: Option<u64>,

    // Status
    pub open: bool,
}

#[derive(Default)]
pub struct SharedStateInner {
    candidates: HashMap<Address, Candidate>, // key by pair address
    armed: HashMap<Address, Armed>,  // key by token address
    imminent: VecDeque<Imminent>,
    hot_positions: HashMap<Address, HotPosition>, // Active positions in memory (keyed by token address)

}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Imminent {
    pub ts_ms: i128,
    pub token: alloy_primitives::Address,
    pub pair_or_pool: alloy_primitives::Address,
    pub router: RouterKind,
    pub tx_hash: alloy_primitives::B256,     // or Option<B256>
    pub liquidity_eth: Option<f64>,          // NEW (optional)
    pub liquidity_usd: Option<f64>,          // NEW (optional)
}

#[derive(Clone, Default)]
pub struct SharedState(pub Arc<RwLock<SharedStateInner>>);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum RouterKind { V2, V3 }

const IMMINENT_CAP: usize = 256;

impl SharedState {
    pub fn new() -> Self { Self::default() }

    pub fn upsert_candidate(&self, c: Candidate) {
        let mut g = self.0.write();
        g.candidates.insert(c.pair, c);
    }

    pub fn list_candidates(&self) -> Vec<Candidate> {
        let g = self.0.read();
        g.candidates.values().cloned().collect()
    }

    pub fn gc_candidates(&self, now_ms: i128) -> usize {
        let mut g = self.0.write();
        let before = g.candidates.len();
        g.candidates.retain(|_, v| v.expires_at > now_ms);
        before - g.candidates.len()
    }

    pub fn upsert_armed(&self, a: Armed) {
        let mut g = self.0.write();
        g.armed.insert(a.token, a);
    }

    pub fn list_armed(&self) -> Vec<Armed> {
        let g = self.0.read();
        g.armed.values().cloned().collect()
    }

    pub fn gc_armed(&self, now_ms: i128) -> usize {
        let mut g = self.0.write();
        let before = g.armed.len();
        g.armed.retain(|_, v| v.expires_at > now_ms);
        before - g.armed.len()
    }

    pub fn push_imminent(&self, e: Imminent) {
        let mut g = self.0.write();
        if g.imminent.len() >= IMMINENT_CAP { g.imminent.pop_front(); }
        g.imminent.push_back(e);
    }
    pub fn list_imminent(&self) -> Vec<Imminent> {
        let g = self.0.read();
        g.imminent.iter().cloned().collect()
    }
    pub fn is_armed_token(&self, token: Address) -> bool {
        let g = self.0.read();
        g.armed.contains_key(&token)
    }
    pub fn open_position(&self, pos: HotPosition) {
        let mut g = self.0.write();
        g.hot_positions.insert(pos.token, pos);
    }

    pub fn close_position(
        &self,
        token: Address,
        sell_tx: B256,
        sell_ts_ms: i128,
        sell_block: Option<u64>,
        sell_tokens_in: U256,
        sell_eth_out: U256,
        sell_gas_used: Option<u64>,
    ) -> Option<HotPosition> {
        let mut g = self.0.write();
        if let Some(pos) = g.hot_positions.get_mut(&token) {
            pos.sell_tx = Some(sell_tx);
            pos.sell_ts_ms = Some(sell_ts_ms);
            pos.sell_block = sell_block;
            pos.sell_tokens_in = Some(sell_tokens_in);
            pos.sell_eth_out = Some(sell_eth_out);
            pos.sell_gas_used = sell_gas_used;
            pos.open = false;

            // Return a clone for persistence
            Some(pos.clone())
        } else {
            None
        }
    }

    pub fn remove_position(&self, token: Address) -> Option<HotPosition> {
        let mut g = self.0.write();
        g.hot_positions.remove(&token)
    }

    pub fn get_position(&self, token: Address) -> Option<HotPosition> {
        let g = self.0.read();
        g.hot_positions.get(&token).cloned()
    }
    
    pub fn list_open_positions(&self) -> Vec<HotPosition> {
        let g = self.0.read();
        g.hot_positions.values().filter(|p| p.open).cloned().collect()
    }

    pub fn list_closed_positions(&self) -> Vec<HotPosition> {
        let g = self.0.read();
        g.hot_positions.values().filter(|p| !p.open).cloned().collect()
    }

    pub fn open_position_count(&self) -> usize {
        let g = self.0.read();
        g.hot_positions.values().filter(|p| p.open).count()
    }

}

pub fn now_ms() -> i128 {
    OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000
}