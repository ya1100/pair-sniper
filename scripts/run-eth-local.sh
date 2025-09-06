#!/usr/bin/env bash
set -euo pipefail
#RUST_LOG=${RUST_LOG:-run} cargo run -p pair-sniper-eth
#RUST_LOG=debug cargo run -p pair-sniper-eth
RUST_LOG=info cargo run -p pair-sniper-eth
EOF
chmod +x "$ROOT/scripts/run-eth-local.sh"

echo "[✓] Scaffold complete at $ROOT/"