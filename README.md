# Coozy The Cafe Backend

Production-oriented Rust backend for Coozy The Cafe. It uses Axum, Tokio, PostgreSQL, SQLx, Redis, Argon2id, JWT, and structured tracing.

## Features

- Rust-managed PostgreSQL migrations and idempotent role/permission seeders
- Tenant-scoped authentication, sessions, refresh-token rotation, and RBAC
- Hashed API keys with scopes, expiry, rotation, revocation, and per-key rate limits
- Tables, menu, customers, reservations, waitlist, orders, and KDS
- Decimal checkout calculation, split-bill preview, invoices, tenders, and duplicate-settlement protection
- Inventory, adjustments, waste, shelf counts, purchases, and reorder suggestions
- Attendance, leave requests, expenditures, recipes, combos, synchronization, 21 BI reports + AI demand insights, and 9 bounded ledger drill-downs
- KDS WebSocket distribution through Redis with single-use tickets (`POST /api/v1/ws/kitchen/ticket`)
- Liveness/readiness probes, transaction IDs, typed errors, Swagger UI, OpenAPI 3.1.0 spec, Postman collection, and metrics
- Redis-backed per-IP, auth-route, authenticated-user, heavy-route, and API-key rate limits plus HTTP concurrency/timeout guards
- Deduplicated `SECURITY_RED_ALERT` logging, `audit_events`, and owner/admin `security_red_alert` notifications on token reuse or flood spikes
- Cafe-scoped, durable in-app notifications with role-based inbox access
- Docker and Docker Compose deployment

## Requirements

- Rust stable
- PostgreSQL 17 or compatible
- Redis 7 or compatible
- Docker Engine with Docker Compose, or Podman with a Compose provider, for containerized setup

## Quick start with Docker

Generate the JWT and local PostgreSQL secrets, then start PostgreSQL, Redis, and the API:

```bash
export COOZY__AUTH__JWT_SECRET="$(openssl rand -hex 32)"
export COOZY_POSTGRES_PASSWORD="$(openssl rand -hex 32)"
docker compose up --build
```

The API listens on `http://localhost:8080`.

The Compose API port binds to `127.0.0.1` by default; PostgreSQL and Redis are also loopback-only. For a Flutter emulator or trusted LAN device, set `COOZY_API_BIND_ADDRESS=0.0.0.0` in `.env` and restrict access with the host firewall.

Default database pool/timeouts and rate limits are in [`config/default.toml`](./config/default.toml) and can be overridden with `COOZY__SECTION__KEY` environment variables. For database backup requirements, the encrypted daily backup script, and the reason sharding is not enabled before capacity justifies it, see [operations](./docs/operations.md).

Stop the services:

```bash
docker compose down
```

Stop services and delete the PostgreSQL volume:

```bash
docker compose down -v
```

## Quick start with Podman

The same `docker-compose.yml` and Dockerfile work with Podman. `podman compose` delegates to an installed Compose provider (`podman-compose` or `docker-compose`), so use a provider that supports `depends_on.condition: service_healthy`; check the selected provider before starting:

```bash
podman compose version
export COOZY__AUTH__JWT_SECRET="$(openssl rand -hex 32)"
export COOZY_POSTGRES_PASSWORD="$(openssl rand -hex 32)"
podman compose up --build -d
podman compose ps
podman compose logs -f api
```

The API is available at `http://localhost:8080`. Stop containers with `podman compose down`; `podman compose down -v` also removes the PostgreSQL data volume. Keep the volume if you need the database data. The build uses `.containerignore` so local secrets, Git data, and database backups are not sent to the image builder.

On Linux, rootless Podman is supported for these unprivileged ports. The API resolves PostgreSQL and Redis by their Compose service names on the private Compose network. Do not expose the database or Redis ports publicly in production.

## Local development

Install Rust and start PostgreSQL and Redis. Copy the example environment file:

```bash
cp .env.example .env
```

Update at least these values in `.env`:

```dotenv
COOZY__DATABASE__URL=postgres://coozy:change-me@localhost:5432/coozy
COOZY__REDIS__URL=redis://127.0.0.1:6379
COOZY__AUTH__JWT_SECRET=replace-with-at-least-32-random-bytes
```

Generate a secure JWT secret:

```bash
openssl rand -hex 32
```

Run formatting, compilation, tests, and strict linting:

```bash
cargo fmt --all -- --check
cargo check
cargo test
cargo clippy --all-targets -- -D warnings
```

Start the server:

```bash
cargo run
```

## One-time administrator bootstrap

No default administrator password is created. After PostgreSQL is available and before normal startup, create the first cafe owner account interactively:

```bash
cargo run -- bootstrap-admin \
  --cafe-name "Coozy Cafe" \
  --first-name "Cafe" \
  --last-name "Owner" \
  --username "owner" \
  --email "owner@example.com"
```

The command prompts for and confirms the password. It refuses to run when an owner, superuser, or admin account already exists.

## Required request headers

Every HTTP request must include a UUIDv4 transaction ID:

```http
X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174000
```

Protected endpoints require a bearer access token:

```http
Authorization: Bearer <access-token>
X-Transaction-ID: <uuidv4>
```

Mutation endpoints that support retry-safe processing accept:

```http
X-Idempotency-Key: <uuidv4>
```

API timestamps use RFC 3339/ISO 8601 with an explicit UTC offset (for example, `2026-12-21T15:45:00Z`). The backend stores timestamp instants in PostgreSQL `TIMESTAMPTZ` and returns them in UTC. Calendar-only values use `YYYY-MM-DD`; send no localized display formats or timezone-less datetimes. This matches Flutter's `DateUtil.currentTimestamp`, which calls `toUtc().toIso8601String()`.

All HTTP 4xx/5xx responses are recorded in `api_failure_logs` with transaction ID, cafe/user IDs when authenticated, method, path (without query string), status, stable error code, and timestamp. Request/response bodies, credentials, tokens, and query parameters are deliberately excluded. If no database connection is immediately available or the log write exceeds 250 ms, the failure is still returned and the logging failure is emitted to tracing. Logs currently have no automatic retention; set and document a retention policy before production.

## Search, caching, and list ordering

Menu categories, menu items, and customers accept a case-insensitive **prefix** `search` query, such as `/api/v1/menu/items?search=lat`. Prefix search is deliberate: it is backed by PostgreSQL B-tree expression indexes without requiring `pg_trgm` or unbounded substring scans.

These read responses use a 45-second Redis cache scoped by cafe, resource, and normalized search. Writes advance a cafe-specific cache generation; menu writes and order stock deductions invalidate menu reads, and customer creation invalidates customer reads. If Redis cache access fails, the request logs the cache error and reads from PostgreSQL.

Schema migration 2 adds indexes for these search/list queries and common order/inventory scans. Reorder endpoints update the submitted ordered IDs with one PostgreSQL set-based statement inside a transaction, instead of issuing one update per list item. `PUT /api/v1/menu/items/reorder` accepts `item_ids` in display order; optionally provide `category_hash_id` to reorder that category's complete item list. Without it, `item_ids` must cover the cafe's complete menu item list.

## User and RBAC management

The Flutter database DAO supports searchable/paginated login-user management and role/permission operations. The backend exposes those operations over authenticated APIs; these are login accounts, distinct from employee records used for attendance.

- `POST /api/v1/admin/users` creates an account using the same body as `POST /api/v1/auth/register`.
- `GET /api/v1/admin/users?search=...&limit=50&cursor=...&include_inactive=true` lists cafe users. Search is case-insensitive prefix search across names, username, email, phone, and country code. Pagination uses the returned `next_cursor`.
- `PATCH /api/v1/admin/users/{user_hash_id}` updates profile fields.
- `PATCH /api/v1/admin/users/{user_hash_id}/status` accepts `{"is_active": true|false}`.
- `DELETE /api/v1/admin/users/{user_hash_id}` is a soft deactivation; it revokes refresh sessions and preserves historical records. The last active user with `users:manage` cannot be deactivated or demoted.
- `PUT /api/v1/admin/users/{user_hash_id}/roles` replaces role assignments with `{"role_ids": [1, 2]}`.
- `GET /api/v1/admin/users/{user_hash_id}/permissions` returns effective `permissions` and the user's `direct_permissions`.
- `PUT /api/v1/admin/users/{user_hash_id}/permissions` replaces only that user's direct grants with `{"permission_ids": [1, 2]}`. Send an empty array to clear all direct grants. Role-derived permissions remain intact.
- `GET /api/v1/admin/roles` and `GET /api/v1/admin/permissions` list role/permission choices. `GET /api/v1/admin/roles/{role_id}/permissions` returns a role's grants.
- `POST /api/v1/admin/roles`, `PATCH|DELETE /api/v1/admin/roles/{role_id}`, `PUT /api/v1/admin/roles/{role_id}/permissions`, and `POST /api/v1/admin/permissions` manage custom RBAC definitions.

User operations require `users:manage` or `system:admin`. Role and direct-permission delegation cannot grant permissions the acting user does not hold, except for the `superuser` role. Direct grants are additive to role grants and stored per user in `user_permissions`; there is no deny override. The effective set is loaded from PostgreSQL on each authenticated request, so changes apply on the next request. Only a `superuser` can change the global role/permission catalog: role definitions are shared across cafes in the current schema. Built-in role names cannot be renamed or deleted, and the `superuser` permission mapping cannot be changed. Mutations are validated, transactional, and audit logged.

Rust migration 6 adds search, user pagination, and recent-session indexes; migration 7 provisions the least-privilege `users:manage` permission; migration 8 creates the per-user permission grant table and lookup index. Default role grants are seeded only when a role has no permission assignments, so subsequent application restarts do not silently restore permissions removed by an administrator.

The Flutter `UserRole` enum currently does not include `chef`, although the backend exposes the Chef role required by the API specification. The Flutter client should add that enum value before assigning Chef accounts through its UI.

## Flutter synchronization contract

The synchronization upload routes accept the Flutter app's camelCase JSON fields. Chunk uploads include a `mutationIds` array aligned by index with the records; the server returns per-mutation acknowledgements and records each result in `sync_queue`.

- `POST /api/v1/sync/batch-mutations`: `cafeId`, `deviceId`, `batchId`, `clientTimestamp`, and `mutations`
- `POST /api/v1/sync/orders/batch` and `/api/v1/sync/invoices/batch`: `cafeId`, `deviceId`, `batchSessionId`, chunk metadata, and the matching `orders` or `invoices` array

The tenant is taken from the authenticated user's token; the client-supplied `cafeId` is not used for authorization. These routes require `sync:write`; snapshot and pull require `sync:read`. The initial seeder grants these permissions to administrators, owners, and managers. The Flutter app persists a per-install device UUID rather than sharing a hardcoded device identity.

Order `CREATE` mutations carry a complete aggregate with stable public UUID references and an idempotency key. The server resolves menu prices and calculates totals from canonical data. Order deletion is soft-deleted on the server and conflicts if an invoice already exists. Order `UPDATE` mutations are returned as conflicts until an explicit safe update workflow is implemented. Invoice `CREATE` mutations carry the stable order/invoice IDs, checkout adjustments, and tenders; totals are recomputed server-side and invoice application is idempotent. Invoice updates/deletes and unsupported generic mutations are reported as item failures rather than acknowledged as successful.

Uploads are stored durably in `sync_queue` with device, batch, chunk, and mutation identity, then applied to canonical order/invoice tables before being acknowledged. Other generic mutation types remain unsupported. Also, `/api/v1/sync/snapshot` currently returns counts rather than the full JSON export consumed by Flutter's snapshot importer, so snapshot synchronization remains incomplete.

## Notifications

The backend persists an in-app notification for each active cafe user with `orders:read` or `kitchen:read` when an order is created. Notifications are committed in the same PostgreSQL transaction as the order, are visible only to their recipient, and include only the order's public UUID in `payload`.

Authenticated users with `notifications:read` can poll `GET /api/v1/notifications?unread_only=true&limit=50`, mark one notification read with `PATCH /api/v1/notifications/{notification_id}/read`, or mark their unread inbox read with `PATCH /api/v1/notifications/read-all`. The page size defaults to 50 and is capped at 100; use the returned `next_cursor` as the `cursor` query parameter to fetch older rows. Push delivery through FCM/APNs, email, or SMS is not configured; no provider credentials or delivery guarantees are assumed.

## Authentication example

Login:

```bash
curl -X POST http://localhost:8080/api/v1/auth/login \
  -H 'Content-Type: application/json' \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174000' \
  -d '{
    "username": "owner",
    "password": "<password>",
    "device_name": "development-cli"
  }'
```

Refresh the access token:

```bash
curl -X POST http://localhost:8080/api/v1/auth/refresh \
  -H 'Content-Type: application/json' \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174001' \
  -d '{"refresh_token":"<refresh-token>"}'
```

Call a protected endpoint:

```bash
curl http://localhost:8080/api/v1/tables \
  -H 'Authorization: Bearer <access-token>' \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174002'
```

## API documentation and health

- Swagger UI: <http://localhost:8080/swagger-ui>
- OpenAPI JSON (live): <http://localhost:8080/api/v1/openapi.json>
- OpenAPI 3.1.0 spec (static): [`docs/openapi.json`](./docs/openapi.json)
- Postman Collection (v2.1): [`docs/coozy_backend.postman_collection.json`](./docs/coozy_backend.postman_collection.json)
- Postman Environment: [`docs/coozy_backend.postman_environment.json`](./docs/coozy_backend.postman_environment.json)
- Liveness: `http://localhost:8080/healthz`
- Readiness: `http://localhost:8080/readyz`
- Metrics: `http://localhost:8080/metrics`

Health and readiness requests still require `X-Transaction-ID`.

```bash
curl -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174003' \
  http://localhost:8080/healthz

curl -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174004' \
  http://localhost:8080/readyz
```

## Database migrations

Migrations are registered and executed from Rust code. The application:

1. Creates the migration-history table
2. Acquires a PostgreSQL advisory lock
3. Checks migration versions and checksums
4. Executes pending migrations transactionally
5. Seeds roles and permissions idempotently

No external `.sql` migration files are required.

Run the opt-in real PostgreSQL migration test against an isolated test database:

```bash
TEST_DATABASE_URL='postgres://coozy:password@localhost:5432/coozy_test' \
  cargo test --test migrations -- --ignored
```

The test uses a uniquely named temporary PostgreSQL schema and drops it during cleanup.

## API overview

Representative route groups:

| Area | Routes |
|---|---|
| Authentication | `/api/v1/auth/*` |
| Users and RBAC | `/api/v1/admin/users/*`, `/api/v1/admin/roles/*`, `/api/v1/admin/permissions` |
| API keys | `/api/v1/admin/api-keys/*`, `/api/v1/integrations/ping` |
| Tables | `/api/v1/tables/*` |
| Menu | `/api/v1/menu/*`, `/api/v1/sold-out-board/*` |
| Customers and reservations | `/api/v1/customers/*`, `/api/v1/reservations/*` |
| Waitlist | `/api/v1/waitlist/*` |
| Orders and KDS | `/api/v1/orders/*`, `/api/v1/kitchen/*`, `/api/v1/ws/kitchen/ticket`, `/api/v1/ws/kitchen` |
| Notifications | `/api/v1/notifications`, `/api/v1/notifications/{id}/read`, `/api/v1/notifications/read-all` |
| Financial | `/api/v1/checkout/*`, `/api/v1/invoices/*`, `/api/v1/void-refund-logs/*` |
| Inventory | `/api/v1/inventory/*`, `/api/v1/purchases/*` |
| Operations | `/api/v1/staff/*`, `/api/v1/attendance/*`, `/api/v1/staff/leaves/*`, `/api/v1/expenditures/*` |
| Recipes and combos | `/api/v1/recipes/*`, `/api/v1/combos/*` |
| Reports and drill-downs | `/api/v1/reports/{report_name}` (21 dimensions + `demand-insights`), `/api/v1/reports/drill-down/{drill_down_name}` (9 bounded ledgers) |
| Synchronization | `/api/v1/sync/*` |
| Settings | `/api/v1/settings/*` |

## Project structure

```text
src/
├── bootstrap.rs
├── config.rs
├── database/
│   ├── migrations/
│   │   └── runner.rs
│   ├── pool.rs
│   └── seeders.rs
├── error.rs
├── http/
│   ├── admin_users.rs
│   ├── api_keys.rs
│   ├── auth.rs
│   ├── cache.rs
│   ├── customers.rs
│   ├── financial.rs
│   ├── inventory.rs
│   ├── menu.rs
│   ├── notifications.rs
│   ├── operations.rs
│   ├── orders.rs
│   ├── rate_limit.rs
│   ├── remaining.rs
│   ├── reports/
│   │   ├── analytics.rs
│   │   ├── drill_down.rs
│   │   └── forecasting.rs
│   ├── reports.rs
│   ├── security_alerts.rs
│   ├── sync.rs
│   ├── tables.rs
│   ├── waitlist.rs
│   └── websocket.rs
├── security/
│   └── credentials.rs
├── http.rs
└── main.rs
```

## Security notes

- Store JWT and database credentials outside Git.
- Never return or log API key secrets or refresh tokens.
- Use HTTPS and a secret manager in deployed environments.
- Restrict CORS origins instead of relying on the local-development origins.
- Prefer `POST /api/v1/ws/kitchen/ticket` + `?ticket=<ticket>` for the KDS WebSocket; `?token=<JWT>` remains only as a deprecated compatibility fallback.
- HTTP requests enforce a `512`-permit concurrency cap and `30s` timeout, plus stricter rate limits on `/api/v1/auth/{login,refresh,register}` and heavy `/api/v1/{reports,sync}/*` endpoints.
- Refresh-token reuse, blacklisted session attempts, and rate-limit spikes trigger Redis-deduplicated `SECURITY_RED_ALERT` logs, `audit_events`, and `security_red_alert` inbox notifications for active `Owner`/`Admin`/`SuperUser` accounts.
- PostgreSQL remains the source of truth for authentication sessions and financial records (schema v11 adds partial and covering indexes for analytics, drill-downs, and sync).

## Testing

The default suite includes unit and HTTP contract tests. Real PostgreSQL migration and concurrent transaction tests use an opt-in database URL so test cleanup and data isolation are explicit.

Before deployment:

```bash
cargo fmt --all -- --check
cargo check
cargo test
cargo clippy --all-targets -- -D warnings
TEST_DATABASE_URL='<isolated-postgresql-url>' \
  cargo test --test migrations -- --ignored
```

## Operations documentation

Additional deployment and operational details are in [docs/operations.md](docs/operations.md).
