use alloy_primitives::Address;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};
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
}

#[derive(Clone, Default)]
pub struct SharedState(pub Arc<RwLock<SharedStateInner>>);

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
}

pub fn now_ms() -> i128 {
    OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000
}