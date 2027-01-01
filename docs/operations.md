# Operations

## Configuration and startup

Copy `.env.example` to `.env` for local development and set a real PostgreSQL URL. The checked-in `config/default.toml` intentionally contains no database credentials. Environment variables use the `COOZY__SECTION__KEY` form.

On startup (`serve`), when `database.auto_migrate = true` (default), the service connects to PostgreSQL, acquires a PostgreSQL advisory lock, validates and applies embedded Rust migrations, seeds roles and permissions idempotently, then starts the HTTP listener. For multi-replica production deployments, set `COOZY__DATABASE__AUTO_MIGRATE=false` on API replicas and run `./coozy_backend migrate` once beforehand (plus `./coozy_backend worker` if running dedicated background workers with `COOZY__SERVER__ENABLE_BACKGROUND_WORKERS=false` on web instances).

### Expand-and-Contract Migration Discipline

Every schema migration records `min_compatible_version` in `schema_migrations`:

1. **Expand phase (`min_compatible_version < version`):** Only additive, backward-compatible DDL is allowed (nullable columns, new tables, `IF NOT EXISTS` indexes). Existing `v(N-1)` instances continue running alongside `v(N)` canary traffic and can be rolled back to without triggering `SchemaTooNew`. `cargo test` enforces this via `audit_expand_migration_sql`.
2. **Contract phase (`min_compatible_version == version`):** Drop deprecated columns, tables, or old constraints only in a subsequent release after `v(N-1)` is completely retired and past its rollback window.

`config/default.toml` contains operator defaults for pool sizing, statement/idle-transaction timeouts, UTC database sessions, shutdown drain/grace windows, proxy CIDRs, and rate limits. Override them with `COOZY__SECTION__KEY` environment variables. These are server-side settings, not an admin API; database credentials and PostgreSQL superuser access must never be exposed to the Flutter client. The Compose credentials are for local development only.

## Rate limiting and authorization

Redis-backed atomic token buckets are shared by all API instances. Defaults are 600 requests/minute per source IP, 10 login attempts/minute per source IP, 300 requests/minute per authenticated user, and the per-key limit configured when an API key is created. Health/readiness probes (`/healthz`, `/readyz`) and CORS preflights are exempt. Responses include `RateLimit-*` headers and a `Retry-After` header when throttled. Redis limiter failures fail closed with `503`; readiness also reports Redis as required.

The server uses the TCP peer address by default and ignores forwarding headers from untrusted peers. If deployed behind a load balancer or reverse proxy, set `server.trusted_proxy_ips` or `server.trusted_proxy_cidrs` (e.g., `COOZY__SERVER__TRUSTED_PROXY_CIDRS=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16`); only then will the middleware resolve `X-Forwarded-For` from the trusted chain. Keep this list restricted to proxies you operate.

Read-through Redis cache keys (`coozy:read:{contract}:...`) include an application/schema contract prefix (`server.cache_contract_version`, defaulting to `<app_version>-s<schema_version>`) so concurrent `v1` and `v2` instances never clash on cached JSON shapes.

Every protected operation must check a named permission, and the tenant ID comes from the authenticated identity rather than client input. The generic `staff` role has no `staff:manage` permission. Assign the minimum needed role and permission set.

Notifications are persisted for active staff with `orders:read` or `kitchen:read`, in the same transaction as order creation, and transactionally enqueued in `outbox_events`. Background workers relay events to Redis Pub/Sub (`events:cafe:{cafe_hash_id}` and `kds:cafe:{cafe_hash_id}`) for KDS WebSocket subscribers and `GET /api/v1/notifications/stream` SSE clients, as well as delivering HMAC-SHA256 signed HTTPS webhooks (`webhooks` / `webhook_deliveries`) with exponential backoff and SSRF IP filtering.

## PostgreSQL backup and recovery

The repository includes `scripts/backup-postgres.sh`. It creates a custom-format `pg_dump`, validates its archive listing with `pg_restore`, encrypts it to an `age` recipient, writes a SHA-256 checksum, and retains 35 days by default. It requires `pg_dump`, `pg_restore`, `age`, `flock`, and `sha256sum`. Configure libpq variables (`PGHOST`, `PGDATABASE`, `PGUSER`, `PGPASSWORD`), `BACKUP_DIR` on a dedicated encrypted/off-site mount, and `BACKUP_AGE_RECIPIENT` (the recovery private key must be stored separately). Run it from a scheduler once per day, for example at 02:00 UTC:

```cron
0 2 * * * /absolute/path/to/coozy_backend/scripts/backup-postgres.sh
```

The script backs up one database, not PostgreSQL global roles or cluster configuration. Recreate those from separately controlled infrastructure configuration. For production recovery objectives shorter than one day, enable managed PostgreSQL point-in-time recovery/WAL archiving as well; daily dumps alone cannot recover transactions since the last dump. Perform a restore drill into an isolated PostgreSQL instance at least monthly, verify application migrations and critical data, and retain an off-site copy protected from the production account.

For a restore drill, first verify the checksum in the selected backup directory, decrypt with the separately stored recovery identity, inspect the archive, and restore into a newly created empty database:

```bash
set -euo pipefail
umask 077
cd /mounted/backup/20261221T020000Z
sha256sum --check coozy_20261221T020000Z.dump.age.sha256
restore_dump="$(mktemp)"
trap 'rm -f -- "$restore_dump"' EXIT
age --decrypt --identity /secure/offline/coozy-backup-identity.txt \
  --output "$restore_dump" coozy_20261221T020000Z.dump.age
pg_restore --list "$restore_dump"
pg_restore --single-transaction --exit-on-error --no-owner --no-acl \
  --dbname="$PGDATABASE" "$restore_dump"
```

Set `PGDATABASE` and the libpq connection variables to the isolated restore instance, never production, for the drill. The decrypted temporary dump is removed on exit.

## Sharding decision

The service currently uses one PostgreSQL database; it does not claim to implement database sharding. Cafe IDs are the tenant boundary and are included in business records and tenant-leading indexes. Start with a well-sized primary, connection pooling, query plans, and read replicas where appropriate. Shard only after measured capacity requires it. A safe future design needs a control-plane tenant directory mapping each cafe to a shard, tenant-aware connection routing before business queries, a rehearsed tenant migration process, and explicit cross-shard reporting/backup procedures. Splitting rows now without those components would weaken consistency and complicate recovery.

## Health probes and zero-downtime draining

API endpoints require a UUIDv4 `X-Transaction-ID`, which the server echoes in the response header and JSON envelope (invalid IDs are rejected with `422 VALIDATION_FAILED`). Standard load balancer probes to `/healthz` and `/readyz` may omit `X-Transaction-ID` (the server generates one automatically), while malformed IDs are still rejected.

- `GET /healthz` reports process liveness only (`version`, `schema_version`). It remains `200 OK` during draining and when downstream dependencies blip.
- `GET /readyz` checks draining status, PostgreSQL connectivity, schema compatibility (`check_schema_readiness`), and Redis availability. It returns `503 SERVICE_UNAVAILABLE` (`Cache-Control: no-store`) immediately on `SIGTERM` or when any required dependency is unhealthy.

On `SIGTERM` / `Ctrl-C`, the server performs a two-phase graceful shutdown:
1. Marks readiness as draining (`/readyz` -> `503`) while keeping the HTTP listener active for `server.shutdown_drain_delay_seconds` (default `5s`) so the load balancer deregisters the instance without dropping requests.
2. Broadcasts stream shutdown so KDS WebSockets close cleanly with RFC 6455 `1012 Service Restart`, notification SSE streams emit `event: server_shutdown` (`retry: 1000`) and close, in-flight HTTP requests and background workers finish within `server.shutdown_grace_seconds`, and the PostgreSQL pool closes cleanly.

## Error contract

Errors use the standard JSON envelope with `success: false`, `transaction_id`, a UTC timestamp, stable error `code`, safe `message`, and optional `field_errors`. Internal causes are logged with the transaction ID; database/cache error text and credentials are not returned to clients. Health/readiness responses carry no configuration, secret, or connection details.

Every HTTP 4xx/5xx response is also written to `api_failure_logs`, including transaction ID, authenticated cafe/user IDs when available, method, path without query parameters, status, error code, and occurrence time (readable via `GET /api/v1/admin/failure-logs`). Bodies, authorization data, and query strings are never stored. If no database connection is immediately available or the log write exceeds 250 ms, the request response is preserved and the logging failure is emitted through tracing.

## Background workers and retention policy

`spawn_background_workers` runs three background tasks alongside the HTTP server with coordinated graceful shutdown:

1. **Outbox relay & webhook dispatcher**: Polls unpublished `outbox_events` (`next_attempt_at <= NOW()`), publishes real-time payloads to Redis (`events:cafe:{cafe_hash_id}` and `kds:cafe:{cafe_hash_id}`), and dispatches HTTPS `POST` payloads signed with `X-Coozy-Signature-256` (`HMAC-SHA256`) to matching active `webhooks` (blocking private/loopback/link-local/CGNAT IPs).
2. **Sync queue drainer**: Claims `PENDING` (and retry-eligible `FAILED`) rows in `sync_queue` using `FOR UPDATE SKIP LOCKED`, loads the creator's RBAC context from PostgreSQL, and applies queued offline mutations.
3. **Retention worker**: Runs hourly to prune `api_failure_logs` older than `server.failure_log_retention_days` (default `30` days), published `outbox_events` older than `14` days, `webhook_deliveries` older than `30` days, and expired/consumed `password_reset_tokens` older than `7` days.

## Local checks

```bash
cargo fmt --all -- --check
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

The clean PostgreSQL migration test is opt-in and must use a dedicated test database URL. It creates and drops a uniquely named schema:

```bash
TEST_DATABASE_URL='postgres://.../coozy_test' cargo test --test migrations -- --ignored
```

## API documentation and metrics

- Interactive Swagger UI: `GET /swagger-ui` (with local assets and `/swagger-ui/openapi.json` when `server.enable_docs = true`)
- Versioned OpenAPI document (authenticated): `GET /api/v1/openapi.json`
- Prometheus-compatible process, HTTP, DB pool, WebSocket, outbox, and retention metrics: `GET /metrics` (`coozy_http_requests_total`, `coozy_db_pool_connections`, `coozy_ws_active_connections`, `coozy_outbox_events_published_total`, `coozy_retention_deleted_rows_total`, etc.)

## Docker

Start the Compose stack with a single command (persistent random credentials are automatically initialized inside the `coozy_secrets` volume when `.env` is absent, or loaded from `.env` / environment when present):

```bash
docker compose up -d --build
```

PostgreSQL and Redis data are persisted by Compose volumes. The application runs as an unprivileged container user.

Podman uses the same Compose file and Dockerfile. Install Podman plus a Compose provider (`podman-compose` or `docker-compose`), then run the equivalent `podman compose up --build -d` commands from the README. Keep the PostgreSQL volume for persistence; remove it only when intentionally resetting the local database. Rootless Podman is supported, and the PostgreSQL/Redis ports should remain private outside local development.

The app image uses a BuildKit-cached Rust build stage on Alpine, a minimal Alpine runtime, a fixed non-root UID, and a read-only root filesystem with only `/tmp` writable. Compose places **HAProxy** (`lb`, `haproxy:3.0-alpine`) on `127.0.0.1:8081` routing between `api-blue` and `api-green` slots (`COOZY_PROFILE=low-resource`), along with loopback-only PostgreSQL and Redis. To test Flutter from another device, set `COOZY_API_BIND_ADDRESS` to the host/LAN address or `0.0.0.0`, then apply a host firewall rule so only trusted devices can reach the published API port.

### Zero-downtime Blue/Green, Canary, and Instant Rollback

Use `./scripts/deploy-zero-downtime.sh` for zero-downtime updates behind HAProxy:

```bash
# Blue/Green (recommended default): build/migrate standby slot, wait for /readyz, switch 100%, keep standby warm
./scripts/deploy-zero-downtime.sh deploy --mode bluegreen --version v2

# Progressive Canary: shift 1% -> 20% -> 25% -> 50% -> 100% with automatic 5xx/readiness rollback
./scripts/deploy-zero-downtime.sh deploy --mode canary --steps 1,20,25,50,100 --step-seconds 10 --version v2

# Instant <1s rollback to the warm standby slot
./scripts/deploy-zero-downtime.sh rollback

# Inspect HAProxy slot weights, status, and request/5xx counts
./scripts/deploy-zero-downtime.sh status
```

For multi-node Kubernetes production clusters, see [`deploy/k8s/README.md`](../deploy/k8s/README.md) (Argo Rollouts `1% -> 20% -> 25% -> 50% -> 100%` canary, Prometheus `AnalysisTemplate` auto-rollback, `PreSync` migration `Job`, dedicated worker `Deployment`, and `PodDisruptionBudget`).

## One-time administrator bootstrap

Provision the first cafe administrator only after the database and migrations are available:

```bash
./coozy_backend bootstrap-admin \
  --cafe-name "Coozy Cafe" \
  --first-name "Cafe" \
  --last-name "Owner" \
  --username "owner" \
  --email "owner@example.com"
```

The command prompts for a password and refuses to run when any owner, superuser, or admin account already exists. It does not print or persist the password.
