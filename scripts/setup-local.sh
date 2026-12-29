#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

if [[ ! -f .env ]]; then
  PG_PASS="$(openssl rand -hex 24)"
  REDIS_PASS="$(openssl rand -hex 24)"
  JWT_SECRET="$(openssl rand -hex 32)"
  cat > .env <<EOF
COOZY_PROFILE=low-resource
COOZY__SERVER__HOST=127.0.0.1
COOZY__SERVER__PORT=8081
COOZY__SERVER__ENABLE_DOCS=true
COOZY_API_BIND_ADDRESS=127.0.0.1
COOZY_API_PORT=8081
COOZY_POSTGRES_PORT=5433
COOZY_REDIS_PORT=6380
COOZY__DATABASE__URL=postgres://coozy:${PG_PASS}@127.0.0.1:5432/coozy
COOZY_POSTGRES_PASSWORD=${PG_PASS}
COOZY__REDIS__URL=redis://127.0.0.1:6379
COOZY_REDIS_PASSWORD=${REDIS_PASS}
COOZY__AUTH__JWT_SECRET=${JWT_SECRET}
COOZY__AUTH__JWT_ISSUER=coozy-backend
COOZY__AUTH__JWT_AUDIENCE=coozy-flutter
EOF
  chmod 600 .env
  echo "Generated .env with random local secrets (chmod 600)."
else
  ensure_key() {
    local key="$1"
    local value="$2"
    if ! grep -q "^${key}=" .env; then
      printf '\n%s=%s\n' "$key" "$value" >> .env
      echo "Added missing ${key} to .env."
    fi
  }
  ensure_key "COOZY_POSTGRES_PASSWORD" "$(openssl rand -hex 24)"
  ensure_key "COOZY_REDIS_PASSWORD" "$(openssl rand -hex 24)"
  ensure_key "COOZY__AUTH__JWT_SECRET" "$(openssl rand -hex 32)"
  chmod 600 .env
  echo ".env verified; keeping existing values."
fi

if ! command -v psql >/dev/null 2>&1 || ! command -v redis-server >/dev/null 2>&1; then
  echo "Note: local postgresql/redis-server binaries are not installed."
  echo "For Docker Compose, run: docker compose up -d --build"
  echo "For bare-metal runs, install them with: sudo apt update && sudo apt install -y postgresql redis-server"
else
  echo "Setup complete. Start with Docker (docker compose up -d --build) or locally (./scripts/run-local.sh)."
fi
