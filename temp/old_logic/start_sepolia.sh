./scripts/migrate.sh sepolia up

export DATABASE_URL="postgres://postgres:postgres@localhost:5433/sniper_sepolia"
cargo run --bin pair-daemon-eth
