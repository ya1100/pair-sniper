#!/usr/bin/env bash
set -euo pipefail

# ===== Usage =====
# ./compose+postgres.sh mainnet [up|down|migrate|reset|status]
# ./compose+postgres.sh sepolia [up|down|migrate|reset|status]

# Prod (bind mount to ~/.local/share/sniper/pgdata-mainnet)
#./scripts/compose+postgres.sh mainnet up
#./scripts/compose+postgres.sh mainnet status
#./scripts/compose+postgres.sh mainnet down   # keeps data

# Dev (named volume pgdata-sepolia)
#./scripts/compose+postgres.sh sepolia up
#./scripts/compose+postgres.sh sepolia reset  # drops & recreates DB (data loss)


CHAIN="${1:-}"
CMD="${2:-up}"

if [[ -z "${CHAIN}" || ! "${CHAIN}" =~ ^(mainnet|sepolia)$ ]]; then
  echo "Usage: $0 {mainnet|sepolia} [up|down|migrate|reset|status]"
  exit 1
fi

# --- Paths (adjust if needed) ---
PROJECT_ROOT="/Users/yanniquendingwan/blockchain/pair-sniper"
COMPOSE_FILE="${PROJECT_ROOT}/deploy/docker/docker-compose.yml"
MIGRATIONS_DIR="${PROJECT_ROOT}/migrations"

# --- Tool checks ---
command -v docker >/dev/null || { echo "docker not found"; exit 1; }
command -v sqlx   >/dev/null || { echo "sqlx not found"; exit 1; }

# --- Per-env settings ---
if [[ "${CHAIN}" == "mainnet" ]]; then
  ENV_NAME="prod"
  PG_PORT="${PG_PORT:-5432}"
  PG_DB="${PG_DB:-sniper_mainnet}"
  VOLUME_SUFFIX="${VOLUME_SUFFIX:-mainnet}"

  # Use a bind mount in prod so data is visible & easy to back up
  export PG_DATA_DIR="${PG_DATA_DIR:-/Users/yanniquendingwan/.local/share/sniper/pgdata}"

  # Ensure the per-env directory exists (Compose will use "<PG_DATA_DIR>-<suffix>")
  mkdir -p "${PG_DATA_DIR}-${VOLUME_SUFFIX}"
else
  ENV_NAME="dev"
  PG_PORT="${PG_PORT:-5433}"            # avoid clash locally
  PG_DB="${PG_DB:-sniper_sepolia}"
  VOLUME_SUFFIX="${VOLUME_SUFFIX:-sepolia}"

  # Dev uses a named volume by leaving PG_DATA_DIR unset
  unset PG_DATA_DIR || true
fi

# Optional per-env overrides file
ENV_FILE="${PROJECT_ROOT}/.env.${CHAIN}"
if [[ -f "${ENV_FILE}" ]]; then
  set -a
  # shellcheck disable=SC1090
  . "${ENV_FILE}"
  set +a
fi

# Default DB creds (override in env files if you want)
PG_USER="${PG_USER:-postgres}"
PG_PASSWORD="${PG_PASSWORD:-postgres}"
PG_HOST="${PG_HOST:-localhost}"

export POSTGRES_USER="${PG_USER}"
export POSTGRES_PASSWORD="${PG_PASSWORD}"
export POSTGRES_DB="${PG_DB}"
export POSTGRES_PORT="${PG_PORT}"
export POSTGRES_HOST="${PG_HOST}"
export COMPOSE_VOLUME_SUFFIX="${VOLUME_SUFFIX}"
export APP_ENV="${ENV_NAME}"
export CHAIN_NAME="${CHAIN}"
# Export PG_DATA_DIR as-is if set (Compose uses it). If unset, Compose uses named volume.
if [[ -n "${PG_DATA_DIR:-}" ]]; then export PG_DATA_DIR; fi

# URLs:
# - Host-side for migrations / CLI usage
export DATABASE_URL="${DATABASE_URL:-postgres://${PG_USER}:${PG_PASSWORD}@${PG_HOST}:${PG_PORT}/${PG_DB}}"
# - In-container URL (if you add an app service that connects to 'postgres' by service name)
export DOCKER_DATABASE_URL="postgres://${PG_USER}:${PG_PASSWORD}@postgres:5432/${PG_DB}"

log() { printf '[%s|%s] %s\n' "${CHAIN}" "${CMD}" "$*"; }

# --- helpers ---
compose() {
  ( cd "$(dirname "${COMPOSE_FILE}")" && docker compose -f "$(basename "${COMPOSE_FILE}")" "$@" )
}

wait_for_db() {
  local retries=60 delay=1
  log "Waiting for DB to be ready at ${PG_HOST}:${PG_PORT}/${PG_DB} ..."
  for i in $(seq 1 "${retries}"); do
    if sqlx migrate info --database-url "${DATABASE_URL}" >/dev/null 2>&1; then
      return 0
    fi
    sleep "${delay}"
  done
  log "ERROR: DB not ready after $((retries*delay))s"
  return 1
}

# --- commands ---
case "${CMD}" in
  up)
    log "Starting Docker Compose services..."
    compose up -d
    log "Ensuring database exists..."
    sqlx database create --database-url "${DATABASE_URL}" >/dev/null 2>&1 || true
    wait_for_db
    log "Running migrations from ${MIGRATIONS_DIR} ..."
    sqlx migrate run --source "${MIGRATIONS_DIR}" --database-url "${DATABASE_URL}"
    log "✓ Services up and migrations applied."
    ;;

  migrate)
    log "Running migrations only..."
    wait_for_db
    sqlx migrate run --source "${MIGRATIONS_DIR}" --database-url "${DATABASE_URL}"
    log "✓ Migrations completed."
    ;;

  reset)
    log "Resetting database ${PG_DB} ..."
    sqlx database drop   --database-url "${DATABASE_URL}" -y
    sqlx database create --database-url "${DATABASE_URL}"
    wait_for_db
    sqlx migrate run --source "${MIGRATIONS_DIR}" --database-url "${DATABASE_URL}"
    log "✓ Reset done."
    ;;

  down)
    log "Stopping services..."
    # NOTE: no "-v" to avoid deleting your data
    compose down
    log "✓ Services stopped."
    ;;

  status)
    log "DATABASE_URL=${DATABASE_URL}"
    if [[ -n "${PG_DATA_DIR:-}" ]]; then
      log "PG_DATA_DIR=${PG_DATA_DIR}-${VOLUME_SUFFIX} (bind mount)"
    else
      log "Volume=pgdata-${VOLUME_SUFFIX} (named volume)"
    fi
    compose ps
    ;;

  *)
    echo "Unknown command: ${CMD}"
    echo "Usage: $0 {mainnet|sepolia} [up|down|migrate|reset|status]"
    exit 1
    ;;
esac
