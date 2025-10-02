# 1. Run migrations first
./scripts/migrate.sh

# 2. Run your app
export DATABASE_URL=postgres://postgres:postgres@localhost:5432/sniper
cargo run --bin pair-daemon-eth