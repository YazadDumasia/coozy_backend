#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

if [[ -f .env ]]; then
  set -a
  # shellcheck disable=SC1091
  source .env
  set +a
fi

if [[ ! -x ./target/release/coozy_backend ]]; then
  echo "Building low-resource release binary..."
  cargo build --release
fi

echo "Starting Coozy Cafe backend (profile=${COOZY_PROFILE:-low-resource}, port=${COOZY__SERVER__PORT:-8081})..."
exec nice -n 10 ./target/release/coozy_backend
