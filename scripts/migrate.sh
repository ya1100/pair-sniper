#!/usr/bin/env bash
set -euo pipefail

# Load DATABASE_URL from .env if it exists
if [ -f .env ]; then
    export $(cat .env | grep -v '^#' | xargs)
fi

# Default if not set
export DATABASE_URL=${DATABASE_URL:-postgres://postgres:postgres@localhost:5432/sniper}

echo "Running migrations..."
sqlx migrate run --source /Users/yanniquendingwan/blockchain/pair-sniper/migrations

echo "✓ Migrations completed"
