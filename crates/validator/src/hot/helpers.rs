//! Helper functions shared across all tiers
use ethers::types::{Address as H160, U256, H256};
use tiny_keccak::{Hasher, Keccak};
use alloy_primitives::hex;
use ethers::utils::keccak256;
use ethers::prelude::*;

// ============================================================================
// ADDRESS CONVERSION
// ============================================================================

pub fn to_h160(addr: alloy_primitives::Address) -> H160 {
    H160::from_slice(addr.as_slice())
}

pub fn storage_word_to_h160(word: H256) -> H160 {
    let bytes = word.0;
    H160::from_slice(&bytes[12..32])
}

// ============================================================================
// NUMERIC CONVERSION
// ============================================================================

pub fn u256_to_f64(val: U256) -> f64 {
    val.to_string().parse::<f64>().unwrap_or(0.0)
}

// ============================================================================
// BYTECODE ANALYSIS
// ============================================================================

pub fn selector_from_sig(sig: &str) -> [u8; 4] {
    let mut keccak = Keccak::v256();
    let mut hash = [0u8; 32];
    keccak.update(sig.as_bytes());
    keccak.finalize(&mut hash);
    [hash[0], hash[1], hash[2], hash[3]]
}

pub fn h256_from_hex(s: &str) -> H256 {
    let bytes = hex::decode(s.trim_start_matches("0x"))
        .expect("invalid hex");
    H256::from_slice((&bytes).as_ref())
}

/// Check if bytecode contains a function selector
pub fn bytecode_contains_selector(bytecode: &ethers::types::Bytes, sig: &str) -> bool {
    let selector = function_selector(sig);
    bytecode.windows(4).any(|window| window == selector)
}

/// Compute function selector from signature
pub fn function_selector(sig: &str) -> [u8; 4] {
    let hash = keccak256(sig.as_bytes());
    [hash[0], hash[1], hash[2], hash[3]]
}
