#!/bin/sh
set -eu

secret_or_env() {
  var_val="$1"
  file_path="$2"
  if [ -n "$var_val" ]; then
    printf '%s' "$var_val"
  elif [ -r "$file_path" ]; then
    cat "$file_path"
  fi
}

SECRETS_DIR="${COOZY_SECRETS_DIR:-/run/coozy-secrets}"
PG_PASS="$(secret_or_env "${COOZY_POSTGRES_PASSWORD:-}" "$SECRETS_DIR/postgres_password")"
REDIS_PASS="$(secret_or_env "${COOZY_REDIS_PASSWORD:-}" "$SECRETS_DIR/redis_password")"
JWT_SECRET="$(secret_or_env "${COOZY__AUTH__JWT_SECRET:-}" "$SECRETS_DIR/jwt_secret")"

PG_DB="${COOZY_POSTGRES_DB:-coozythecafe}"
[ -z "$JWT_SECRET" ] || export COOZY__AUTH__JWT_SECRET="$JWT_SECRET"
[ -n "${COOZY__DATABASE__URL:-}" ] || [ -z "$PG_PASS" ] || \
  export COOZY__DATABASE__URL="postgres://coozy:${PG_PASS}@postgres:5432/${PG_DB}"
[ -n "${COOZY__REDIS__URL:-}" ] || [ -z "$REDIS_PASS" ] || \
  export COOZY__REDIS__URL="redis://:${REDIS_PASS}@redis:6379"

if [ -n "${PORT:-}" ] && [ -z "${COOZY__SERVER__PORT:-}" ]; then
  export COOZY__SERVER__PORT="$PORT"
fi

if [ "${1:-}" = "/app/coozy_backend" ]; then
  shift
fi

exec /app/coozy_backend "$@"
