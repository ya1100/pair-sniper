#!/usr/bin/env bash
set -euo pipefail

# ===== Usage =====
# ./start_app.sh {mainnet|sepolia} [up|down|migrate|reset|status|run|stop-app|logs] [prod|test]
#
# - For sepolia, the 3rd arg (prod|test) is ignored.
# - For mainnet:
#     run prod  -> release, daemonized, bind mount, DB: sniper_mainnet (5432)
#     run test  -> cargo foreground, isolated DB: sniper_mainnet_test (5434), volume suffix mainnet-test
#
# Guardrails:
# - 'reset' is BLOCKED on mainnet (both modes). Do destructive ops manually.
# - 'down' NEVER uses '-v' and WILL NOT delete data.

# Dev (Sepolia): foreground
#./scripts/start_app.sh sepolia run

# Mainnet TEST: foreground cargo, isolated DB+volume
#./scripts/start_app.sh mainnet run test

# Mainnet PROD: daemonized release, bind-mounted data
#./scripts/start_app.sh mainnet run prod
#./scripts/start_app.sh mainnet run test
#./scripts/start_app.sh mainnet logs
#./scripts/start_app.sh mainnet stop-app

# Safe stop (data preserved)
#./scripts/start_app.sh mainnet down


CHAIN="${1:-}"
CMD="${2:-up}"
MODE="${3:-prod}"  # only used for mainnet run

if [[ -z "${CHAIN}" || ! "${CHAIN}" =~ ^(mainnet|sepolia)$ ]]; then
  echo "Usage: $0 {mainnet|sepolia} [up|down|migrate|reset|status|run|stop-app|logs] [prod|test]"
  exit 1
fi

# --- Paths ---
PROJECT_ROOT="/Users/yanniquendingwan/blockchain/pair-sniper"
COMPOSE_FILE="${PROJECT_ROOT}/deploy/docker/docker-compose.yml"
MIGRATIONS_DIR="${PROJECT_ROOT}/migrations"
BIN_NAME="pair-daemon-eth"
LOG_DIR="${PROJECT_ROOT}/logs"
PID_DIR="${PROJECT_ROOT}/run"
mkdir -p "${LOG_DIR}" "${PID_DIR}"

# --- Tool checks ---
command -v docker >/dev/null || { echo "docker not found"; exit 1; }
command -v sqlx   >/dev/null || { echo "sqlx not found"; exit 1; }

# --- Per-env settings ---
RUN_RELEASE=0
APP_STDOUT=""
APP_PIDFILE="${PID_DIR}/${BIN_NAME}_${CHAIN}.pid"

if [[ "${CHAIN}" == "mainnet" ]]; then
  # Bind mount for prod mainnet data
  export PG_DATA_DIR="${PG_DATA_DIR:-/Users/yanniquendingwan/.local/share/sniper/pgdata}"

  if [[ "${MODE}" == "test" ]]; then
    # Mainnet TEST: foreground cargo, isolated DB/port/volume to avoid touching prod DB
    ENV_NAME="prod-test"
    PG_PORT="${PG_PORT:-5434}"
    PG_DB="${PG_DB:-sniper_mainnet_test}"
    VOLUME_SUFFIX="${VOLUME_SUFFIX:-mainnet-test}"
    RUN_RELEASE=0
    APP_PIDFILE="${PID_DIR}/${BIN_NAME}_mainnet-test.pid"
  else
    # Mainnet PROD: daemonized release binary
    ENV_NAME="prod"
    PG_PORT="${PG_PORT:-5432}"
    PG_DB="${PG_DB:-sniper_mainnet}"
    VOLUME_SUFFIX="${VOLUME_SUFFIX:-mainnet}"
    RUN_RELEASE=1
    APP_STDOUT="${LOG_DIR}/${BIN_NAME}_mainnet_$(date +%Y%m%d).log"
    APP_PIDFILE="${PID_DIR}/${BIN_NAME}_mainnet.pid"
  fi

  # Ensure bind-mount target exists (Compose uses "<PG_DATA_DIR>-<suffix>")
  mkdir -p "${PG_DATA_DIR}-${VOLUME_SUFFIX}"
else
  # Dev: sepolia (named volume, foreground cargo)
  ENV_NAME="dev"
  PG_PORT="${PG_PORT:-5433}"
  PG_DB="${PG_DB:-sniper_sepolia}"
  VOLUME_SUFFIX="${VOLUME_SUFFIX:-sepolia}"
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

# Default DB creds (override in env files if desired)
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
if [[ -n "${PG_DATA_DIR:-}" ]]; then export PG_DATA_DIR; fi

# URLs
export DATABASE_URL="${DATABASE_URL:-postgres://${PG_USER}:${PG_PASSWORD}@${PG_HOST}:${PG_PORT}/${PG_DB}}"
export DOCKER_DATABASE_URL="postgres://${PG_USER}:${PG_PASSWORD}@postgres:5432/${PG_DB}"

# Logging defaults
export RUST_LOG="${RUST_LOG:-info}"
export RUST_BACKTRACE="${RUST_BACKTRACE:-1}"

log() { printf '[%s|%s|%s] %s\n' "${CHAIN}" "${CMD}" "${MODE}" "$*"; }

# --- Docker daemon check (start Docker Desktop on macOS if needed) ---
ensure_docker_running() {
  if docker info >/dev/null 2>&1; then
    # Daemon is already up
    return 0
  fi

  # Only try to auto-start on macOS
  if [[ "$(uname -s)" == "Darwin" ]]; then
    log "Docker daemon not running; attempting to start Docker Desktop..."
    # Try common app names
    if ! open -a "Docker" 2>/dev/null && ! open -a "Docker Desktop" 2>/dev/null; then
      log "ERROR: Could not launch Docker Desktop. Please start it manually."
      exit 1
    fi

    # Wait until Docker is ready
    while ! docker info >/dev/null 2>&1; do
      log "Waiting for Docker to start..."
      sleep 3
    done
    log "Docker is now running."
  else
    log "ERROR: Docker daemon is not running. Please start Docker."
    exit 1
  fi
}

# --- helpers ---
compose() {
  ensure_docker_running
  ( cd "$(dirname "${COMPOSE_FILE}")" && docker compose -f "$(basename "${COMPOSE_FILE}")" "$@" )
}

wait_for_db() {
  local retries=60 delay=1
  log "Waiting for DB at ${PG_HOST}:${PG_PORT}/${PG_DB} ..."
  for i in $(seq 1 "${retries}"); do
    if sqlx migrate info --database-url "${DATABASE_URL}" >/dev/null 2>&1; then
      return 0
    fi
    sleep "${delay}"
  done
  log "ERROR: DB not ready after $((retries*delay))s"
  return 1
}

ensure_up_and_migrated() {
  log "Starting Docker Compose services..."
  compose up -d
  log "Ensuring database exists..."
  sqlx database create --database-url "${DATABASE_URL}" >/dev/null 2>&1 || true
  wait_for_db
  log "Running migrations from ${MIGRATIONS_DIR} ..."
  sqlx migrate run --source "${MIGRATIONS_DIR}" --database-url "${DATABASE_URL}"
  log "✓ Services up and migrations applied."
}

run_app_dev_like() {
  # Foreground cargo (used for sepolia and mainnet test)
  log "Launching app (foreground): cargo run --bin ${BIN_NAME}"
  cd "${PROJECT_ROOT}"
  cargo run --bin "${BIN_NAME}"
}

run_app_prod_daemon() {
  cd "${PROJECT_ROOT}"
  log "Building release binary..."
  cargo build --release --bin "${BIN_NAME}"

  if [[ -f "${APP_PIDFILE}" ]] && kill -0 "$(cat "${APP_PIDFILE}")" 2>/dev/null; then
    log "App already running with PID $(cat "${APP_PIDFILE}"). Use: $0 ${CHAIN} stop-app"
    exit 1
  fi

  log "Starting ${BIN_NAME} in background. Logs: ${APP_STDOUT}"
  nohup "${PROJECT_ROOT}/target/release/${BIN_NAME}" >> "${APP_STDOUT}" 2>&1 &
  echo $! > "${APP_PIDFILE}"
  log "Started PID $(cat "${APP_PIDFILE}")"
  log "Tail logs: $0 ${CHAIN} logs"
}

stop_app() {
  if [[ -f "${APP_PIDFILE}" ]]; then
    local pid
    pid="$(cat "${APP_PIDFILE}")"
    if kill -0 "${pid}" 2>/dev/null; then
      log "Stopping app PID ${pid} ..."
      kill "${pid}" || true
      sleep 2
      kill -0 "${pid}" 2>/dev/null && kill -9 "${pid}" || true
    fi
    rm -f "${APP_PIDFILE}"
    log "✓ App stopped."
  else
    log "No PID file at ${APP_PIDFILE}; app not running?"
  fi
}

tail_logs() {
  if [[ "${RUN_RELEASE}" -eq 0 ]]; then
    log "Foreground mode has no daemon log; use cargo output."
    exit 0
  fi
  if [[ -z "${APP_STDOUT}" || ! -f "${APP_STDOUT}" ]]; then
    log "No log file yet at ${APP_STDOUT}."
    exit 0
  fi
  log "Tailing ${APP_STDOUT} ..."
  tail -f "${APP_STDOUT}"
}

# --- commands ---
case "${CMD}" in
  up)
    ensure_up_and_migrated
    ;;

  run)
    ensure_up_and_migrated
    if [[ "${CHAIN}" == "mainnet" && "${MODE}" == "prod" ]]; then
      run_app_prod_daemon
    else
      run_app_dev_like
    fi
    ;;

  stop-app)
    stop_app
    ;;

  logs)
    tail_logs
    ;;

  migrate)
    log "Running migrations only..."
    wait_for_db
    sqlx migrate run --source "${MIGRATIONS_DIR}" --database-url "${DATABASE_URL}"
    log "✓ Migrations completed."
    ;;

  reset)
    if [[ "${CHAIN}" == "mainnet" ]]; then
      log "BLOCKED: 'reset' is disabled on mainnet to protect data. Do this manually if intended."
      exit 1
    fi
    log "Resetting database ${PG_DB} ..."
    sqlx database drop   --database-url "${DATABASE_URL}" -y
    sqlx database create --database-url "${DATABASE_URL}"
    wait_for_db
    sqlx migrate run --source "${MIGRATIONS_DIR}" --database-url "${DATABASE_URL}"
    log "✓ Reset done."
    ;;

  down)
    # Safe: no '-v' so data persists
    log "Stopping services (data is preserved; no volumes removed)..."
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
    if [[ -f "${APP_PIDFILE}" ]] && kill -0 "$(cat "${APP_PIDFILE}")" 2>/dev/null; then
      log "App running: PID $(cat "${APP_PIDFILE}")"
    else
      log "App not running."
    fi
    ;;

  *)
    echo "Unknown command: ${CMD}"
    echo "Usage: $0 {mainnet|sepolia} [up|down|migrate|reset|status|run|stop-app|logs] [prod|test]"
    exit 1
    ;;
esac
