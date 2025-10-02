use alloy_primitives::{Address};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};
use std::collections::VecDeque;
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

#[derive(Default)]
pub struct SharedStateInner {
    candidates: HashMap<Address, Candidate>, // key by pair address
    armed: HashMap<Address, Armed>,  // key by token address
    imminent: VecDeque<Imminent>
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
}

pub fn now_ms() -> i128 {
    OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000
}