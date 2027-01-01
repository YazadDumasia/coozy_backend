#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

usage() {
  cat <<'EOF'
Usage:
  ./scripts/deploy-zero-downtime.sh status
  ./scripts/deploy-zero-downtime.sh rollback
  ./scripts/deploy-zero-downtime.sh deploy [options]

Deploy options:
  --mode <bluegreen|canary>   Rollout strategy (default: bluegreen)
  --version <label>           Version label exposed by /healthz, /readyz, /metrics
  --tag <image-tag>           Docker image tag to build/run for the target slot
  --steps <csv>               Canary weights (default: 1,20,25,50,100)
  --step-seconds <n>          Wait duration per canary step in seconds (default: 10)
  --bake-seconds <n>          Post-100% bake observation window in seconds (default: 10)
  --max-5xx-delta <n>         Max tolerated 5xx responses on target before auto-rollback (default: 0)
  --no-build                  Reuse existing image without running docker compose build
  --retire-old                Stop the previous standby slot after bake passes
EOF
}

haproxy_cmd() {
  local payload="$1"
  printf '%s\n' "$payload" | docker compose exec -T lb socat stdio tcp4-connect:127.0.0.1:9999
}

haproxy_stat_field() {
  local slot="$1"
  local field="$2"
  haproxy_cmd "show stat" | awk -F',' -v slot="$slot" -v field="$field" '
    NR == 1 {
      for (i = 1; i <= NF; i++) {
        gsub(/^# */, "", $i)
        col[$i] = i
      }
      next
    }
    $1 == "coozy_api" && $2 == slot && (field in col) {
      print $(col[field])
      exit
    }
  '
}

set_slot_weights() {
  local target_slot="$1"
  local target_weight="$2"
  local old_slot="$3"
  local old_weight="$4"
  local reply
  reply="$(haproxy_cmd "set server coozy_api/${target_slot} weight ${target_weight}; set server coozy_api/${old_slot} weight ${old_weight}")"
  if printf '%s' "$reply" | grep -qiE 'error|unknown|invalid|must be|unable|failed'; then
    echo "ERROR: HAProxy rejected weight update (${target_slot}=${target_weight}, ${old_slot}=${old_weight}): $reply" >&2
    return 1
  fi
}

active_slot() {
  local blue_w green_w
  blue_w="$(haproxy_stat_field blue weight || echo 0)"
  green_w="$(haproxy_stat_field green weight || echo 0)"
  blue_w="${blue_w:-0}"
  green_w="${green_w:-0}"
  if [[ "$green_w" -gt "$blue_w" ]]; then
    echo "green"
  else
    echo "blue"
  fi
}

standby_slot_of() {
  if [[ "$1" == "blue" ]]; then
    echo "green"
  else
    echo "blue"
  fi
}

wait_for_slot_healthy() {
  local slot="$1"
  local timeout_secs="${2:-90}"
  local deadline=$((SECONDS + timeout_secs))
  while (( SECONDS < deadline )); do
    local status
    status="$(haproxy_stat_field "$slot" status || true)"
    if [[ "$status" == "UP" ]] && docker compose exec -T "api-${slot}" wget -q -O- http://127.0.0.1:8080/readyz >/dev/null 2>&1; then
      return 0
    fi
    sleep 2
  done
  echo "ERROR: slot api-${slot} did not become UP/ready within ${timeout_secs}s" >&2
  return 1
}

monitor_slot_window() {
  local target_slot="$1"
  local old_slot="$2"
  local duration_secs="$3"
  local max_5xx_delta="$4"
  local start_5xx
  start_5xx="$(haproxy_stat_field "$target_slot" hrsp_5xx || echo 0)"
  start_5xx="${start_5xx:-0}"

  local deadline=$((SECONDS + duration_secs))
  while (( SECONDS < deadline )); do
    local status current_5xx delta
    status="$(haproxy_stat_field "$target_slot" status || true)"
    current_5xx="$(haproxy_stat_field "$target_slot" hrsp_5xx || echo 0)"
    current_5xx="${current_5xx:-0}"
    delta=$((current_5xx - start_5xx))
    if [[ "$status" != "UP" ]] || (( delta > max_5xx_delta )); then
      echo "ALERT: slot=${target_slot} status=${status:-unknown} 5xx_delta=${delta} (max=${max_5xx_delta}); auto-rolling back to ${old_slot}" >&2
      set_slot_weights "$old_slot" 100 "$target_slot" 0
      return 1
    fi
    sleep 2
  done
}

cmd_status() {
  echo "Active slot: $(active_slot)"
  for slot in blue green; do
    local status weight reqs err5xx
    status="$(haproxy_stat_field "$slot" status || echo UNKNOWN)"
    weight="$(haproxy_stat_field "$slot" weight || echo 0)"
    reqs="$(haproxy_stat_field "$slot" req_tot || echo 0)"
    err5xx="$(haproxy_stat_field "$slot" hrsp_5xx || echo 0)"
    printf '  %-5s  status=%-6s  weight=%-3s  requests=%-6s  5xx=%s\n' "$slot" "$status" "$weight" "$reqs" "$err5xx"
  done
}

cmd_rollback() {
  local current target
  current="$(active_slot)"
  target="$(standby_slot_of "$current")"
  echo "Rolling back traffic from ${current} -> ${target}..."
  if [[ -z "$(docker compose --profile bluegreen ps --status running -q "api-${target}")" ]]; then
    docker compose --profile bluegreen up -d --no-deps "api-${target}"
  fi
  wait_for_slot_healthy "$target" 60
  set_slot_weights "$target" 100 "$current" 0
  local lb_port="${COOZY_API_PORT:-8081}"
  wget -q -O- "http://127.0.0.1:${lb_port}/readyz" >/dev/null
  echo "Rollback complete. Active slot is now ${target} (100%)."
  cmd_status
}

cmd_deploy() {
  local mode="bluegreen"
  local app_version=""
  local image_tag=""
  local steps_csv="1,20,25,50,100"
  local step_seconds=10
  local bake_seconds=10
  local max_5xx_delta=0
  local build_flag=1
  local retire_old=0

  while [[ $# -gt 0 ]]; do
    case "$1" in
      --mode) mode="$2"; shift 2 ;;
      --version) app_version="$2"; shift 2 ;;
      --tag) image_tag="$2"; shift 2 ;;
      --steps) steps_csv="$2"; shift 2 ;;
      --step-seconds) step_seconds="$2"; shift 2 ;;
      --bake-seconds) bake_seconds="$2"; shift 2 ;;
      --max-5xx-delta) max_5xx_delta="$2"; shift 2 ;;
      --no-build) build_flag=0; shift ;;
      --retire-old) retire_old=1; shift ;;
      -h|--help) usage; exit 0 ;;
      *) echo "Unknown flag: $1" >&2; usage; exit 2 ;;
    esac
  done

  if [[ "$mode" != "bluegreen" && "$mode" != "canary" ]]; then
    echo "ERROR: --mode must be 'bluegreen' or 'canary'" >&2
    exit 2
  fi

  # Ensure infrastructure and load balancer are running
  docker compose up -d secrets postgres redis
  if [[ -z "$(docker compose ps --status running -q lb)" ]]; then
    docker compose up -d --build api-blue lb
  fi

  local status_code
  status_code="$(haproxy_cmd "show stat" >/dev/null && echo ok || true)"
  if [[ "$status_code" != "ok" ]]; then
    echo "ERROR: HAProxy stats socket unreachable" >&2
    return 1
  fi

  local old_slot target_slot
  old_slot="$(active_slot)"
  target_slot="$(standby_slot_of "$old_slot")"
  local service="api-${target_slot}"

  if [[ -n "$app_version" ]]; then
    if [[ "$target_slot" == "blue" ]]; then
      export COOZY_BLUE_APP_VERSION="$app_version"
      export COOZY_BLUE_CACHE_CONTRACT="$app_version"
    else
      export COOZY_GREEN_APP_VERSION="$app_version"
      export COOZY_GREEN_CACHE_CONTRACT="$app_version"
    fi
  fi
  if [[ -n "$image_tag" ]]; then
    if [[ "$target_slot" == "blue" ]]; then
      export COOZY_BLUE_TAG="$image_tag"
    else
      export COOZY_GREEN_TAG="$image_tag"
    fi
  fi

  echo "Deploying to standby slot '${target_slot}' (mode=${mode}, active='${old_slot}')..."
  if (( build_flag == 1 )); then
    docker compose --profile bluegreen build "$service"
  fi

  echo "Applying expand-compatible database migrations before shifting traffic..."
  docker compose --profile bluegreen run --rm --no-deps "$service" /app/coozy_backend migrate

  # Ensure target starts at weight 0 in HAProxy before booting
  set_slot_weights "$old_slot" 100 "$target_slot" 0

  docker compose --profile bluegreen up -d --no-deps "$service"
  wait_for_slot_healthy "$target_slot" 90

  if [[ "$mode" == "bluegreen" ]]; then
    echo "Target '${target_slot}' is healthy; switching 100% traffic (${old_slot}=0 -> ${target_slot}=100)..."
    set_slot_weights "$target_slot" 100 "$old_slot" 0
    monitor_slot_window "$target_slot" "$old_slot" "$bake_seconds" "$max_5xx_delta"
  else
    IFS=',' read -r -a steps <<< "$steps_csv"
    for weight in "${steps[@]}"; do
      if [[ ! "$weight" =~ ^[0-9]+$ ]] || (( weight < 0 || weight > 100 )); then
        echo "ERROR: invalid canary weight '$weight' (must be 0..100)" >&2
        exit 2
      fi
      local old_weight=$((100 - weight))
      echo "Canary shift: ${target_slot}=${weight}% ${old_slot}=${old_weight}%"
      set_slot_weights "$target_slot" "$weight" "$old_slot" "$old_weight"
      monitor_slot_window "$target_slot" "$old_slot" "$step_seconds" "$max_5xx_delta"
    done
    if (( bake_seconds > 0 )); then
      echo "Canary reached 100%; observing bake window (${bake_seconds}s)..."
      monitor_slot_window "$target_slot" "$old_slot" "$bake_seconds" "$max_5xx_delta"
    fi
  fi

  if (( retire_old == 1 )); then
    echo "Retiring previous slot 'api-${old_slot}' with graceful drain..."
    docker compose --profile bluegreen stop "api-${old_slot}"
  else
    echo "Keeping 'api-${old_slot}' warm at weight 0 for instant rollback."
  fi

  echo "Zero-downtime rollout succeeded."
  cmd_status
}

command="${1:-}"
if [[ -z "$command" ]]; then
  usage
  exit 2
fi
shift

case "$command" in
  status) cmd_status "$@" ;;
  rollback) cmd_rollback "$@" ;;
  deploy) cmd_deploy "$@" ;;
  -h|--help) usage ;;
  *) echo "Unknown command: $command" >&2; usage; exit 2 ;;
esac
