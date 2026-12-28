# Coozy The Cafe Backend

Production-oriented Rust backend for Coozy The Cafe. It uses Axum, Tokio, PostgreSQL, SQLx, Redis, Argon2id, JWT, and structured tracing.

## Features

- Rust-managed PostgreSQL migrations and idempotent role/permission seeders
- Tenant-scoped authentication, self-service workspace signup (`/api/v1/auth/signup`), password reset (`/api/v1/auth/forgot-password`, `/reset-password`), TOTP MFA + recovery codes (`/api/v1/auth/mfa/*`), sessions, refresh-token rotation, and RBAC
- Hashed API keys with scopes, expiry, rotation, revocation, per-key rate limits, `/api/v1/integrations/*` endpoints, and HMAC-SHA256 signed HTTPS webhooks (`/api/v1/admin/webhooks/*`) with SSRF protection
- Tables, menu, item variations, reviews, combos, BOM recipes, customers, loyalty points/leaderboard, reservations (with table double-booking guards), and waitlist
- Tiered PostgreSQL smart search (`pg_trgm`, `btree_gin`, `'simple'` `tsvector`) and RBAC-filtered typeahead suggestions (`/api/v1/search/suggestions`)
- Decimal checkout calculation (with default cafe taxes/discounts), split-bill preview, invoices, tenders, cash/change handling, partial refunds, POS cash drawer shifts (`/api/v1/shifts/*`), cursor-paginated invoice feed, trigger-maintained daily invoice summaries, and duplicate-settlement protection
- Inventory, adjustments, waste, shelf counts, stock thresholds/alerts, multi-line purchase bills (`/api/v1/purchases/bills`), weighted-average costing, and reorder suggestions
- Attendance, leave requests, expenditures, recipes, combos, bi-directional incremental synchronization with conflict tracking (`/api/v1/sync/*`), 21 BI reports + AI demand insights, and 9 bounded ledger drill-downs
- Real-time KDS WebSocket + Redis Pub/Sub (`kds:cafe:{cafe_hash_id}`), Server-Sent Events (`/api/v1/notifications/stream`), transactional `outbox_events` relay, background `sync_queue` drainer, and hourly retention cleanup
- Liveness/readiness probes, transaction IDs, typed errors, Swagger UI, OpenAPI 3.1.0 spec, Postman collection, and Prometheus `/metrics`
- Redis-backed per-IP, auth-route, authenticated-user, heavy-route, and API-key rate limits plus HTTP concurrency/timeout guards
- Deduplicated `SECURITY_RED_ALERT` logging, `audit_events`, and owner/admin `security_red_alert` notifications on token reuse or flood spikes
- Cafe-scoped, durable in-app notifications with role-based inbox access
- Docker and Docker Compose deployment

## Requirements

- Rust stable
- PostgreSQL 19 or compatible (18+ uses `/var/lib/postgresql` volume mount)
- Redis 8 or compatible
- Docker Engine with Docker Compose, or Podman with a Compose provider, for containerized setup

## Quick start with Docker

Generate the JWT, PostgreSQL, and Redis secrets, then start PostgreSQL, Redis, and the API:

```bash
export COOZY__AUTH__JWT_SECRET="$(openssl rand -hex 32)"
export COOZY_POSTGRES_PASSWORD="$(openssl rand -hex 32)"
export COOZY_REDIS_PASSWORD="$(openssl rand -hex 32)"
docker compose up --build
```

The API listens on `http://localhost:8081` by default (`COOZY_API_PORT` defaults to `8081` on the host, mapped to container port `8080`, with `COOZY_PROFILE=low-resource` enabled).

Default loopback host ports (overridable in `.env` so they do not conflict with local services):
- **API**: `127.0.0.1:8081` (`COOZY_API_PORT`)
- **PostgreSQL 19**: `127.0.0.1:5433` (`COOZY_POSTGRES_PORT`, mapped to container `5432`)
- **Redis 8**: `127.0.0.1:6380` (`COOZY_REDIS_PORT`, mapped to container `6379`)

To run in the background without attaching logs:

```bash
docker compose up -d
```

If you just added your user to the `docker` group and get a permission error on `/var/run/docker.sock` in the current terminal:

```bash
newgrp docker <<< "docker compose up -d"
```

The Compose API port binds to `127.0.0.1` by default; PostgreSQL and Redis are also loopback-only. For a Flutter emulator or trusted LAN device, set `COOZY_API_BIND_ADDRESS=0.0.0.0` in `.env` and restrict access with the host firewall.

Default database pool/timeouts and rate limits are in [`config/default.toml`](./config/default.toml) (with a constrained-host profile in [`config/low-resource.toml`](./config/low-resource.toml)) and can be overridden with `COOZY__SECTION__KEY` environment variables. For database backup requirements, the encrypted daily backup script, and the reason sharding is not enabled before capacity justifies it, see [operations](./docs/operations.md).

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
export COOZY_REDIS_PASSWORD="$(openssl rand -hex 32)"
podman compose up --build -d
podman compose ps
podman compose logs -f api
```

The API is available at `http://localhost:8081`. Stop containers with `podman compose down`; `podman compose down -v` also removes the PostgreSQL data volume. Keep the volume if you need the database data. The build uses `.containerignore` so local secrets, Git data, and database backups are not sent to the image builder.

On Linux, rootless Podman is supported for these unprivileged ports. The API resolves PostgreSQL and Redis by their Compose service names on the private Compose network. Do not expose the database or Redis ports publicly in production.

## Local development

Install Rust and start PostgreSQL and Redis. Either run `./scripts/setup-local.sh` to generate a local `.env` with random secrets (`COOZY_PROFILE=low-resource`, port `8081`), or copy the example environment file manually:

```bash
cp .env.example .env
```

Update at least these values in `.env`:

```dotenv
COOZY_PROFILE=low-resource
COOZY__SERVER__PORT=8081
COOZY__DATABASE__URL=postgres://coozy:change-me@localhost:5432/coozy
COOZY__REDIS__URL=redis://127.0.0.1:6379
COOZY__AUTH__JWT_SECRET=replace-with-at-least-32-random-bytes
```

(`config/default.toml` uses port `8080` when `COOZY_PROFILE` is unset and `COOZY__SERVER__PORT` is not overridden.)

Generate a secure JWT secret:

```bash
openssl rand -hex 32
```

Run formatting, compilation, tests, strict linting, and release build:

```bash
cargo fmt --all -- --check
cargo check --all-targets
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

Start the server (or use `./scripts/run-local.sh` to build and run the release binary):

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

The command prompts for and confirms the password (minimum 12 characters). It refuses to run when an owner, superuser, or admin account already exists.

## Required request headers

Every HTTP request (except `/swagger-ui` static assets when `enable_docs = true`) must include a UUIDv4 transaction ID:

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

API timestamps use RFC 3339/ISO 8601 with an explicit UTC offset (for example, `2026-12-21T15:45:00Z`). The backend stores timestamp instants in PostgreSQL `TIMESTAMPTZ` and returns them in UTC. General calendar-only values use `YYYY-MM-DD`, while daily invoice feed/summary keys (`max_day_key`, `day_keys`), daily report period keys, and date bounds (`from`, `to` on `/api/v1/reports/*` and `/api/v1/void-refund-logs`, which also accept RFC 3339) use `DD-MM-YYYY` (UTC); send no localized display formats or timezone-less datetimes. This matches Flutter's `DateUtil.currentTimestamp`, which calls `toUtc().toIso8601String()`.

All HTTP 4xx/5xx responses are recorded in `api_failure_logs` with transaction ID, cafe/user IDs when authenticated, method, path (without query string), status, stable error code, and timestamp (viewable via `GET /api/v1/admin/failure-logs`). Request/response bodies, credentials, tokens, and query parameters are deliberately excluded. If no database connection is immediately available or the log write exceeds 250 ms, the failure is still returned and the logging failure is emitted to tracing. The hourly retention background worker automatically prunes expired failure logs according to `server.failure_log_retention_days` (default 30 days).

## Search, caching, and list ordering

Menu categories, menu items, customers, admin users, and void/refund logs accept a `search` query (such as `/api/v1/menu/items?search=latte`) backed by tiered PostgreSQL search (`pg_trgm` trigram + `btree_gin` tenant-scoped indexes + `'simple'` full-text `tsvector` indexes added in schema migration 13):

- **1–2 character queries** use fast B-tree prefix indexes (`lower(...) LIKE '<term>%'`) so short inputs do not trigger noisy fuzzy scans.
- **3+ character queries** match exact, prefix, substring, multi-word `'simple'` full-text tokens, and typo-tolerant trigram similarity (`%` / `<%`), ranked by match relevance and bounded with validated `limit` / `page` / `offset` caps for large datasets (`limit` `1..=500` on menu/customers/void-refund lists, `1..=100` cursor-paginated on `/api/v1/admin/users`, and query strings capped at 100 characters).
- **Typeahead suggestions (`GET /api/v1/search/suggestions?q=...&scope=all&limit=10`)** return RBAC-filtered ranked suggestions (`limit` `1..=25`) with `has_suggestions`, `count`, `label`, `subtitle`, `matched_field`, `match_kind`, and `score` across `menu_categories`, `menu_items`, `customers`, `users`, and `void_refund_logs`.

Menu, customer, user, and void/refund reads/suggestions use a 45-second Redis cache scoped by cafe, resource namespace, and normalized filter. Writes advance the relevant cafe-specific cache generation (`menu`, `customers`, `users`, `void_refund_logs`), including offline sync mutations. If Redis cache access fails, the request logs the cache error and reads from PostgreSQL.

Schema migration 2 adds base search/list indexes, migration 6 adds user-search indexes, and migration 13 enables `pg_trgm` + `btree_gin` with composite `(cafe_id, ...)` GIN indexes. Reorder endpoints update the submitted ordered IDs with one PostgreSQL set-based statement inside a transaction, instead of issuing one update per list item. `PUT /api/v1/menu/items/reorder` accepts `item_ids` in display order; optionally provide `category_hash_id` to reorder that category's complete item list. Without it, `item_ids` must cover the cafe's complete menu item list.

## User and RBAC management

The Flutter database DAO supports searchable/paginated login-user management and role/permission operations. The backend exposes those operations over authenticated APIs; these are login accounts, distinct from employee records used for attendance.

- `POST /api/v1/admin/users` creates an account using the same body as `POST /api/v1/auth/register`.
- `GET /api/v1/admin/users?search=...&limit=50&cursor=...&include_inactive=true` lists cafe users. Search supports smart prefix, substring, full-name, and fuzzy matching across names, username, email, phone, and country code. Pagination uses the returned `next_cursor`.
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

`GET /api/v1/sync/snapshot` returns camelCase JSON arrays across 32 tenant tables (`table_info`, `categories`, `subcategories`, `menu_items`, `menu_item_variations`, `customers`, `inventory`, `orders`, `order_items`, `invoices`, `invoice_items`, `payment_methods`, `payment_modes`, `waitlist`, `reservations`, `employees`, `attendance`, `leaves`, `expenditure_categories`, `expenditures`, `recipes`, `menu_recipes`, `combos`, `combo_items`, `taxes`, `discounts`, `extra_charges`, `stock_thresholds`, `stock_alerts`, `customer_loyalty`, `business_profiles`, and `app_settings`) bounded per table by `server.sync_snapshot_row_limit`, alongside `truncated` and `counts`.

Incremental `GET /api/v1/sync/pull` queries changed database rows (both REST mutations and sync writes) using composite `(updated_at, id)` watermarks persisted per device/entity in `sync_cursors`, plus `sync_tombstones` and `has_more` pagination. Generic offline mutations (`categories`, `subcategories`, `menu_items`, `menu_item_variations`, `table_info`, `customers`, `inventory`, `waitlist`, `reservations`, `combos`, `taxes`, `discounts`, `extra_charges`, `payment_modes`, `app_settings`, `employees`, `expenditures`, `orders`, `invoices`) validate optimistic timestamps, record stale updates into `sync_conflicts` (`GET /api/v1/sync/conflicts` and `POST /api/v1/sync/conflicts/{conflict_id}/resolve`), and invalidate Redis read caches automatically. `POST /api/v1/sync/push` queues offline batches into `sync_queue` for draining by the background sync worker.

## Notifications

The backend persists an in-app notification for each active cafe user with `orders:read` or `kitchen:read` when an order is created. Notifications are committed in the same PostgreSQL transaction as the order, are visible only to their recipient, and include only the order's public UUID in `payload`.

Authenticated users with `notifications:read` can poll `GET /api/v1/notifications?unread_only=true&limit=50`, mark one notification read with `PATCH /api/v1/notifications/{notification_id}/read`, or mark their unread inbox read with `PATCH /api/v1/notifications/read-all`. The page size defaults to 50 and is capped at 100; use the returned `next_cursor` as the `cursor` query parameter to fetch older rows. Push delivery through FCM/APNs, email, or SMS is not configured; no provider credentials or delivery guarantees are assumed.

## Authentication example

The examples below assume port `8081` (the Compose, `.env.example`, and `low-resource` default; use `8080` when running with bare `config/default.toml`):

Login:

```bash
curl -X POST http://localhost:8081/api/v1/auth/login \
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
curl -X POST http://localhost:8081/api/v1/auth/refresh \
  -H 'Content-Type: application/json' \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174001' \
  -d '{"refresh_token":"<refresh-token>"}'
```

Call a protected endpoint:

```bash
curl http://localhost:8081/api/v1/tables \
  -H 'Authorization: Bearer <access-token>' \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174002'
```

## API documentation and health

Set `COOZY__SERVER__ENABLE_DOCS=true` in `.env` and recreate the `api` container (`docker compose up -d api`) to serve Swagger UI and the live OpenAPI endpoint (`enable_docs` defaults to `false`). `/api/v1/openapi.json` and `/metrics` require `Authorization: Bearer <access-token>` plus `X-Transaction-ID`.

When using Docker Compose, open <http://localhost:8081/swagger-ui>, paste the `access_token` from `POST /api/v1/auth/login` (without `Bearer `), and click **Load OpenAPI Spec**. If you have not created an admin account yet, run `bootstrap-admin` against the Compose PostgreSQL port (`5433`):

```bash
COOZY__DATABASE__URL="postgres://coozy:$(grep ^COOZY_POSTGRES_PASSWORD= .env | cut -d= -f2)@127.0.0.1:5433/coozy" \
cargo run -- bootstrap-admin \
  --cafe-name "Coozy Cafe" \
  --first-name "Cafe" \
  --last-name "Owner" \
  --username "owner" \
  --email "owner@example.com"
```

- Swagger UI: <http://localhost:8081/swagger-ui>
- OpenAPI JSON (live, authenticated): <http://localhost:8081/api/v1/openapi.json>
- OpenAPI 3.1.0 spec (static): [`docs/openapi.json`](./docs/openapi.json)
- Postman Collection (v2.1): [`docs/coozy_backend.postman_collection.json`](./docs/coozy_backend.postman_collection.json)
- Postman Environment: [`docs/coozy_backend.postman_environment.json`](./docs/coozy_backend.postman_environment.json)
- Liveness: `http://localhost:8081/healthz`
- Readiness: `http://localhost:8081/readyz`
- Metrics (authenticated): `http://localhost:8081/metrics`

Health and readiness requests still require `X-Transaction-ID`.

```bash
curl -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174003' \
  http://localhost:8081/healthz

curl -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174004' \
  http://localhost:8081/readyz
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
| Authentication & MFA | `/api/v1/auth/{login,refresh,signup,forgot-password,reset-password,register,change-password,logout,sessions}`, `/api/v1/auth/mfa/*` |
| Users, RBAC & Audit Logs | `/api/v1/admin/users/*`, `/api/v1/admin/roles/*`, `/api/v1/admin/permissions`, `/api/v1/admin/audit-events`, `/api/v1/admin/failure-logs` |
| API Keys, Webhooks & Integrations | `/api/v1/admin/api-keys/*`, `/api/v1/admin/webhooks/*`, `/api/v1/integrations/{ping,menu,orders,inventory}` |
| Tables & Waitlist | `/api/v1/tables/*`, `/api/v1/waitlist/*` |
| Menu, Extras & Combos | `/api/v1/menu/*`, `/api/v1/combos/*`, `/api/v1/sold-out-board/*` |
| Customers, Loyalty & Reservations | `/api/v1/customers/*`, `/api/v1/loyalty/leaderboard`, `/api/v1/reservations/*` |
| Orders, KDS & Notifications | `/api/v1/orders/*`, `/api/v1/kitchen/*`, `/api/v1/ws/kitchen/*`, `/api/v1/notifications/*` (incl. `/stream` SSE) |
| Financial & POS Shifts | `/api/v1/checkout/*`, `/api/v1/invoices/*`, `/api/v1/void-refund-logs`, `/api/v1/shifts/*` |
| Inventory & Purchases | `/api/v1/inventory/*`, `/api/v1/purchases/*` (incl. `/bills`) |
| Staff Operations & Recipes | `/api/v1/staff/*`, `/api/v1/attendance/*`, `/api/v1/expenditures/*`, `/api/v1/recipes/*` |
| Reports & Drill-Downs | `/api/v1/reports/{report_name}` (21 dimensions + `demand-insights`), `/api/v1/reports/drill-down/{drill_down_name}` (9 bounded ledgers) |
| Search & Sync | `/api/v1/search/suggestions`, `/api/v1/sync/{snapshot,pull,push,batch-mutations,orders/batch,invoices/batch,conflicts}` |
| POS Configuration & Settings | `/api/v1/settings/{profile,business-profile,app,taxes,discounts,extra-charges,payment-modes,payment-methods}` |

## Project structure

```text
config/
├── default.toml
└── low-resource.toml
docs/
├── coozy_backend.postman_collection.json
├── coozy_backend.postman_environment.json
├── openapi.json
└── operations.md
scripts/
├── backup-postgres.sh
├── run-local.sh
└── setup-local.sh
src/
├── bootstrap.rs
├── config.rs
├── database/
│   ├── migrations/
│   │   ├── mod.rs
│   │   ├── runner.rs
│   │   └── v001_initial_schema.rs .. v014_platform_completeness.rs
│   ├── mod.rs
│   ├── pool.rs
│   └── seeders.rs
├── error.rs
├── http/
│   ├── admin_users/
│   │   └── rbac.rs
│   ├── admin_users.rs
│   ├── api_keys.rs
│   ├── auth.rs
│   ├── cache.rs
│   ├── customers.rs
│   ├── financial.rs
│   ├── inventory.rs
│   ├── menu.rs
│   ├── menu_extras.rs
│   ├── mfa.rs
│   ├── notifications.rs
│   ├── operations.rs
│   ├── orders.rs
│   ├── pos_config.rs
│   ├── rate_limit.rs
│   ├── remaining.rs
│   ├── reports/
│   │   ├── analytics.rs
│   │   ├── drill_down.rs
│   │   └── forecasting.rs
│   ├── reports.rs
│   ├── search.rs
│   ├── security_alerts.rs
│   ├── shifts.rs
│   ├── sync.rs
│   ├── tables.rs
│   ├── validation.rs
│   ├── waitlist.rs
│   ├── websocket.rs
│   └── workers.rs
├── http.rs
├── lib.rs
├── main.rs
└── security/
    ├── credentials.rs
    └── mod.rs
tests/
└── migrations.rs
```

## Security notes

- Store JWT and database credentials outside Git.
- Never return or log API key secrets or refresh tokens.
- Use HTTPS and a secret manager in deployed environments.
- Restrict CORS origins instead of relying on the local-development origins.
- Prefer `POST /api/v1/ws/kitchen/ticket` + `?ticket=<ticket>` for the KDS WebSocket; `?token=<JWT>` remains only as a deprecated compatibility fallback.
- HTTP requests enforce a `512`-permit concurrency cap and `30s` timeout, plus stricter rate limits on `/api/v1/auth/{login,refresh,register,signup,forgot-password,reset-password}` and heavy `/api/v1/{reports,sync}/*` endpoints.
- Refresh-token reuse, blacklisted session attempts, and rate-limit spikes trigger Redis-deduplicated `SECURITY_RED_ALERT` logs, `audit_events`, and `security_red_alert` inbox notifications for active `Owner`/`Admin`/`SuperUser` accounts.
- PostgreSQL remains the source of truth for authentication sessions and financial records (v11: analytics/sync indexes; v12: `daily_invoice_summaries` triggers & cursor index; v13: `pg_trgm` + `btree_gin` search indexes; v14: `pos_shifts`, `cash_drawer_movements`, `webhooks`, `webhook_deliveries`, `user_mfa`, `password_reset_tokens`, soft-delete partial indexes, and `sync_cursors.last_synced_id`).

## Testing

The default suite includes unit and HTTP contract tests. Real PostgreSQL migration and concurrent transaction tests use an opt-in database URL so test cleanup and data isolation are explicit.

Before deployment:

```bash
cargo fmt --all -- --check
cargo check --all-targets
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
TEST_DATABASE_URL='<isolated-postgresql-url>' \
  cargo test --test migrations -- --ignored
```

## Operations documentation

Additional deployment and operational details are in [docs/operations.md](docs/operations.md).
