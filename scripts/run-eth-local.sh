#!/usr/bin/env bash
set -euo pipefail
#RUST_LOG=${RUST_LOG:-run} cargo run -p pair-watcher-eth
#RUST_LOG=debug cargo run -p pair-watcher-eth
RUST_LOG=info cargo run -p pair-sniper-eth
EOF
chmod +x "$ROOT/scripts/run-eth-local.sh"

echo "[✓] Scaffold complete at $ROOT/"

#RUST_LOG=info cargo run -p pair-scanner-eth
#RUST_LOG=info cargo run -p pair-daemon-eth


# Set your database URL
export DATABASE_URL=postgres://postgres:postgres@localhost:5432/sniper

# Run migrations manually (optional - app will run them automatically)
sqlx migrate run --source crates/storage-analytics/migrations

# Or just run your app - it will run migrations on startup
cargo run --bin pair-daemon-eth