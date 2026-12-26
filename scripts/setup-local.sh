#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

if ! command -v psql >/dev/null 2>&1 || ! command -v redis-server >/dev/null 2>&1; then
  echo "PostgreSQL and/or Redis are not installed."
  echo "Please install them once with:"
  echo "  sudo apt update && sudo apt install -y postgresql redis-server"
  exit 1
fi

if [[ ! -f .env ]]; then
  PG_PASS="$(openssl rand -hex 24)"
  JWT_SECRET="$(openssl rand -hex 32)"
  cat > .env <<EOF
COOZY_PROFILE=low-resource
COOZY__SERVER__HOST=127.0.0.1
COOZY__SERVER__PORT=8081
COOZY__SERVER__ENABLE_DOCS=false
COOZY__DATABASE__URL=postgres://coozy:${PG_PASS}@127.0.0.1:5432/coozy
COOZY_POSTGRES_PASSWORD=${PG_PASS}
COOZY__REDIS__URL=redis://127.0.0.1:6379
COOZY__AUTH__JWT_SECRET=${JWT_SECRET}
COOZY__AUTH__JWT_ISSUER=coozy-backend
COOZY__AUTH__JWT_AUDIENCE=coozy-flutter
EOF
  chmod 600 .env
  echo "Generated .env with random local secrets (chmod 600)."
else
  echo ".env already exists; keeping existing values."
fi

echo "Setup complete. Start the backend with: ./scripts/run-local.sh"
