# pair-sniper

Snipes new pairs on EVM chains right after liquidity is added.
This workspace contains:
- ETH app (`apps/pair-sniper-eth`)
- BASE app (`apps/pair-sniper-base`)
- Shared crates for watcher → validator → sim → trader → positions
- Hot persistence + analytics storage

## Quick start
```bash
cargo build
RUST_LOG=info cargo run -p pair-sniper-eth

