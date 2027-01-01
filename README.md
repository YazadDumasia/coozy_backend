# Coozy The Cafe Backend

Production-oriented Rust backend for Coozy The Cafe. It uses Axum, Tokio, PostgreSQL, SQLx, Redis, Argon2id, JWT, and structured tracing.

## Beginner's Step-by-Step Guide (Download → Rust Build → Docker Build → Swagger)

If you are new to this project, follow these steps in order to download the repository, build the Rust project, build and start the Docker stack, generate an access token, and open Swagger UI.

### Step 1: Download the repository

Install **Git** and **Docker Engine with Docker Compose v2** (install **Rust stable** as well if you want to build and test directly on your host in Step 2; Docker itself builds inside containers, so host Rust is optional).

```bash
git clone https://github.com/YazadDumasia/coozy_backend.git
cd coozy_backend
```

Verify your tools:

```bash
git --version
docker --version
docker compose version
rustc --version        # optional: only needed for Step 2 host builds
```

### Step 2: Build and check the Rust project (host build)

*(Optional if you only want to run via Docker in Step 3.)* Compile the crate, run the unit/HTTP contract tests, lint with Clippy, and produce the optimized local binary in `target/release/coozy_backend`:

```bash
cargo check --all-targets
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

### Step 3: Build the `Dockerfile` and run Docker locally

#### How [`Dockerfile`](./Dockerfile) builds the image

[`Dockerfile`](./Dockerfile) uses a minimal **2-stage BuildKit build** (`~34.5 MB` final runtime image):

1. **`builder` stage (`rust:1.93-alpine`)**: copies `Cargo.toml`, `Cargo.lock`, `src/`, `assets/`, and `docs/openapi.json` (skipping unrelated docs/tests via [`.dockerignore`](./.dockerignore)), runs `cargo build --release --locked` with persistent BuildKit cache mounts (`/usr/local/cargo/registry`, `/usr/local/cargo/git`, `/app/target`), and extracts `/tmp/coozy_backend`.
2. **`runtime` stage (`alpine:3.23`)**: creates non-root user `coozy` (`10001:10001`), copies only the compiled `coozy_backend` binary, [`config/`](./config), and [`scripts/docker-entrypoint.sh`](./scripts/docker-entrypoint.sh), mounts `/tmp` writable while keeping the container root filesystem read-only, and exposes port `8080`.

#### Build and start the full stack in one command

```bash
docker compose up -d --build
```

(To build only the API image first without starting containers, run `docker build -t coozy-backend:local .` or `docker compose build api-blue`.)

What `docker compose up -d --build` does automatically:
1. A lightweight `secrets` init container (`alpine:3.23`) generates persistent random credentials (`postgres_password`, `redis_password`, `jwt_secret`) inside the `coozy_secrets` Docker volume if you have not created a `.env` file.
2. `postgres` (`postgres:19-alpine`, database `coozythecafe`) and `redis` (`redis:7.2.17-alpine`) start and pass healthchecks.
3. `api-blue` starts, connects to PostgreSQL and Redis, automatically applies the **embedded schema migration** (`73` tables), seeds the RBAC catalog (**8 roles** and **33 permissions**), provisions the default cafe and administrator account from [`config/default.toml`](./config/default.toml) (`[bootstrap]`) if no admin exists yet, and enables Swagger UI (`COOZY__SERVER__ENABLE_DOCS=true` by default in [`docker-compose.yml`](./docker-compose.yml)). Once `api-blue` passes `/readyz`, the **HAProxy** load balancer (`lb`) begins routing port `8081` with zero-downtime Blue/Green and Canary support (`api-green` standby slot).

Wait ~10–15 seconds, then verify every service is `(healthy)`:

```bash
docker compose ps
docker compose logs -f lb api-blue
```

Default loopback ports exposed on your machine (override in `.env` if needed):
- **API & Swagger UI**: `http://localhost:8081` (`127.0.0.1:8081` → container `8080`, `COOZY_PROFILE=low-resource`)
- **PostgreSQL 19**: `127.0.0.1:5433` (`COOZY_POSTGRES_PORT` → container `5432`)
- **Redis 7.2.17**: `127.0.0.1:6380` (`COOZY_REDIS_PORT` → container `6379`)

If you just added your user to the `docker` group and get a permission error on `/var/run/docker.sock` in your current terminal:

```bash
newgrp docker <<< "docker compose up -d --build"
```

Common Docker lifecycle commands:

```bash
./scripts/deploy-zero-downtime.sh deploy --mode bluegreen --version v2                      # Zero-downtime Blue/Green rollout (recommended)
./scripts/deploy-zero-downtime.sh deploy --mode canary --steps 1,20,25,50,100 --version v2  # Progressive canary rollout with auto-rollback
./scripts/deploy-zero-downtime.sh rollback                                                  # Instant <1s traffic rollback to warm standby
./scripts/deploy-zero-downtime.sh status                                                    # Inspect HAProxy slot status, weights, and 5xx counts
docker compose down                                                                         # Stop containers (keeps DB, Redis, & secret volumes)
docker compose down -v                                                                      # Stop containers AND wipe volumes (fresh DB reset)
```

> **Note on `.env`:** You do **not** need `.env` for Docker. If you create one with `./scripts/setup-local.sh`, avoid overwriting `COOZY_POSTGRES_PASSWORD` later while keeping the old `coozy_postgres` volume (PostgreSQL only initializes the password when creating the volume the first time). For a Flutter emulator or trusted LAN device, set `COOZY_API_BIND_ADDRESS=0.0.0.0` in `.env` and restrict access with your host firewall.

### Step 4: Default administrator login & generating tokens

On first startup, `[bootstrap]` in [`config/default.toml`](./config/default.toml) automatically creates the initial cafe (`Coozy Cafe`), default payment modes (`Cash`, `Card`, `UPI`), and an `Owner` administrator account if no admin exists yet (restarts and rebuilds skip this step once an admin exists, preserving any password changes):

- **Email:** `admin@coozy.local` (or **Username:** `admin`)
- **Default password:** `CoozyAdmin#2026!`

> **Security:** Change this initial password right after your first login via `POST /api/v1/auth/change-password` (or override the `[bootstrap]` defaults via `COOZY__BOOTSTRAP__*` before first boot).

You can log in directly inside **Swagger UI** or via `curl` (or create an additional cafe via `POST /api/v1/auth/signup`):

- **Option A — Log in & authorize directly in Swagger UI:**
  1. Open <http://localhost:8081/swagger-ui> in your browser.
  2. Expand **`authentication` → `POST /api/v1/auth/login`** → click **Try it out** → sign in with `"username": "admin@coozy.local"` (or `"admin"`) and `"password": "CoozyAdmin#2026!"` → click **Execute** (Swagger UI automatically injects `X-Transaction-ID`).
  3. Copy `data.access_token` from the response, click **Authorize** at the top right, paste the token under **`bearerAuth`**, and click **Authorize**.
  4. *(Recommended)* Update your password via **`POST /api/v1/auth/change-password`**.

- **Option B — Log in via `curl` (optional CLI flow):**

  1. Verify liveness and readiness:

     ```bash
     curl -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174003' \
       http://localhost:8081/healthz

     curl -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174004' \
       http://localhost:8081/readyz
     ```

  2. Log in (`POST /api/v1/auth/login`) with your email or username to get a JWT `access_token` (`15m` TTL) and `refresh_token` (`7d` TTL):

     ```bash
     LOGIN_JSON="$(curl -sS -X POST http://localhost:8081/api/v1/auth/login \
       -H 'Content-Type: application/json' \
       -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174000' \
       -d '{
         "email": "admin@coozy.local",
         "password": "CoozyAdmin#2026!",
         "device_name": "local-swagger"
       }')"

     export ACCESS_TOKEN="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["access_token"])' <<<"$LOGIN_JSON")"
     export REFRESH_TOKEN="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["refresh_token"])' <<<"$LOGIN_JSON")"
     echo "$ACCESS_TOKEN"
     ```

   *(To register a separate cafe/owner workspace instead, call `POST /api/v1/auth/signup`; see [token section below](#api-testing-token-generation-and-swagger-ui) for both flows.)*

### Step 5: Test endpoints in Swagger UI (or Postman)

1. In <http://localhost:8081/swagger-ui> (after signing up/logging in and clicking **Authorize** in Step 4), expand any endpoint such as **`tables` → `POST /api/v1/tables`** or **`GET /api/v1/tables`**, click **Try it out**, and click **Execute**.
   - Swagger UI loads the OpenAPI 3.1.0 specification from `/swagger-ui/openapi.json` and automatically attaches a UUIDv4 `X-Transaction-ID` on every **Execute** request.
2. For saved collection runs in **Postman**, import [`docs/coozy_backend.postman_collection.json`](./docs/coozy_backend.postman_collection.json) (includes built-in collection variables for `base_url = http://localhost:8081` and the default admin credentials; optionally also import [`docs/coozy_backend.postman_environment.json`](./docs/coozy_backend.postman_environment.json) or [`docs/coozy_backend.postman_globals.json`](./docs/coozy_backend.postman_globals.json)). Run **`01. Health Check (No Auth)`** → **`02. Auth → 1. Login (Run First)`**, then any endpoint in folders **03–12**.

Default database pool/timeouts and rate limits live in [`config/default.toml`](./config/default.toml) (with the constrained-host profile in [`config/low-resource.toml`](./config/low-resource.toml)), overridable via `COOZY__SECTION__KEY` environment variables. See [operations](./docs/operations.md) for backup scripts and production operations.

## Features

- Rust-managed PostgreSQL migration (`1` consolidated embedded schema / `73` tables) and idempotent role/permission seeders (`8` roles, `33` permissions)
- Tier-scoped user activity audit logs (`/api/v1/activity-logs*`) with `before_after` secret redaction and chunked offline sync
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
- Docker and Docker Compose deployment with HAProxy Blue/Green & progressive Canary (`1% → 20% → 25% → 50% → 100%`) rollouts, instant rollback, two-phase graceful draining (clean `1012` WebSocket & SSE close), Expand-and-Contract migration compatibility, version-isolated Redis read caches, and Kubernetes + Argo Rollouts manifests (`deploy/k8s/`)

## Requirements

- Docker Engine with Docker Compose v2, or Podman with a Compose provider, for containerized setup (no local Rust, PostgreSQL, or Redis required)
- Rust stable, PostgreSQL 19 or compatible (18+ uses `/var/lib/postgresql` volume mount), and Redis 7.2.17 / 8 or compatible for native/bare-metal development

## Quick start with Podman

The same `docker-compose.yml` and Dockerfile work with Podman. `podman compose` delegates to an installed Compose provider (`podman-compose` or `docker-compose`), so use a provider that supports `depends_on.condition: service_healthy` and `service_completed_successfully`; check the selected provider before starting:

```bash
podman compose version
podman compose up --build -d
podman compose ps
podman compose logs -f lb api-blue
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
COOZY__DATABASE__URL=postgres://coozy:change-me@localhost:5432/coozythecafe
COOZY__REDIS__URL=redis://127.0.0.1:6379
COOZY__AUTH__JWT_SECRET=replace-with-at-least-32-random-bytes
```

(`config/default.toml` uses port `8080` when `COOZY_PROFILE` is unset and `COOZY__SERVER__PORT` is not overridden.)

### Running locally with external PostgreSQL and Redis (e.g., Layerbase / managed cloud)

If you want to run the API locally on your machine while connecting to an external/managed PostgreSQL and Redis (including TLS-enabled Redis with SNI):

1. **Configure `.env`** with your external connection strings and a 32+ byte JWT secret (use `rediss://` for TLS Redis):

   ```dotenv
   COOZY_PROFILE=low-resource
   COOZY__SERVER__HOST=0.0.0.0
   COOZY__SERVER__PORT=8081
   COOZY__SERVER__ENABLE_DOCS=true
   COOZY__DATABASE__URL=postgresql://<user>:<password>@<external-pg-host>:5432/<db_name>
   COOZY__REDIS__URL=rediss://:<password>@<external-redis-host>:6379
   COOZY__AUTH__JWT_SECRET=<32-plus-byte-random-secret>
   ```

   *(TLS/SNI support for `rediss://` is enabled via `tokio-rustls-comp` and `tls-rustls-webpki-roots` in [`Cargo.toml`](./Cargo.toml). Optional initial admin credentials can be overridden with `COOZY__BOOTSTRAP__*` or disabled with `COOZY__BOOTSTRAP__ENABLED=false`.)*

2. **Test external connectivity (optional):**

   ```bash
   set -a && source .env && set +a
   psql "$COOZY__DATABASE__URL" -c "SELECT version(), current_database();"
   REDIS_HOST="$(printf '%s' "$COOZY__REDIS__URL" | sed -E 's|^rediss?://([^@]+@)?([^:/]+).*|\2|')"
   redis-cli -u "$COOZY__REDIS__URL" --tls --sni "$REDIS_HOST" PING
   ```

3. **Make sure the port (`8081`) is free** (if the Docker `api` container is currently running, stop it or use another port like `COOZY__SERVER__PORT=8082`):

   ```bash
   docker stop coozy_backend-api-1   # optional: only if Compose api container is running on 8081
   ```

4. **Run the server** (automatically applies migrations, seeds RBAC, provisions the initial admin if none exists, and starts HTTP + Swagger UI):

   - **Release mode (recommended):**

     ```bash
     ./scripts/run-local.sh
     ```

   - **Development mode:**

     ```bash
     set -a && source .env && set +a
     cargo run
     ```

5. **Verify & log in:** check `http://127.0.0.1:8081/readyz` or open <http://127.0.0.1:8081/swagger-ui> and sign in with `admin@coozy.local` / `CoozyAdmin#2026!` (or your overridden `COOZY__BOOTSTRAP__*` credentials).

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

## Initial state and account setup

On startup, `coozy_backend` automatically runs the consolidated embedded PostgreSQL migration (`73` tables) and seeds the RBAC catalog (`8` roles: `superuser`, `admin`, `owner`, `manager`, `waiter`, `cashier`, `chef`, `staff`; and `33` permissions).

When `bootstrap.enabled = true` (default in [`config/default.toml`](./config/default.toml)), startup also idempotently provisions the first cafe (`Coozy Cafe`), default payment modes (`Cash`, `Card`, `UPI`), and default `owner` account (`admin@coozy.local` / `admin` / `CoozyAdmin#2026!`) **only if no `superuser`, `owner`, or `admin` exists yet**. Subsequent restarts skip this step so password changes via `POST /api/v1/auth/change-password` are preserved.

To disable automatic bootstrap (`COOZY__BOOTSTRAP__ENABLED=false`) or create additional workspaces/accounts:

1. **Self-service signup over HTTP (`POST /api/v1/auth/signup`):** creates a new cafe, business profile, default payment modes (`Cash`, `Card`, `UPI`), and `owner` account, and immediately returns `access_token` (`900s` / 15-minute TTL) and `refresh_token` (7-day TTL).
2. **One-time CLI administrator bootstrap (`bootstrap-admin`):** creates the first cafe, business profile, and `owner` account interactively (minimum 12-character password) and refuses to run once any `superuser`, `owner`, or `admin` account exists. Afterward, call `POST /api/v1/auth/login` to obtain tokens.

   With Docker Compose:

   ```bash
   docker compose exec -it api-blue /app/entrypoint.sh bootstrap-admin \
     --cafe-name "Coozy Cafe" \
     --first-name "Cafe" \
     --last-name "Owner" \
     --username "owner" \
     --email "owner@example.com"
   ```

   Or with local Rust:

   ```bash
   cargo run -- bootstrap-admin \
     --cafe-name "Coozy Cafe" \
     --first-name "Cafe" \
     --last-name "Owner" \
     --username "owner" \
     --email "owner@example.com"
   ```

## Required request headers

Every HTTP request (except `/swagger-ui`, `/swagger-ui/`, `/swagger-ui/openapi.json`, and Swagger UI assets when `enable_docs = true`) must include a UUIDv4 transaction ID (Swagger UI injects this header automatically on **Try it out** requests):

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

Menu categories, menu items, customers, admin users, and void/refund logs accept a `search` query (such as `/api/v1/menu/items?search=latte`) backed by tiered PostgreSQL search (`pg_trgm` trigram + `btree_gin` tenant-scoped indexes + `'simple'` full-text `tsvector` indexes):

- **1–2 character queries** use fast B-tree prefix indexes (`lower(...) LIKE '<term>%'`) so short inputs do not trigger noisy fuzzy scans.
- **3+ character queries** match exact, prefix, substring, multi-word `'simple'` full-text tokens, and typo-tolerant trigram similarity (`%` / `<%`), ranked by match relevance and bounded with validated `limit` / `page` / `offset` caps for large datasets (`limit` `1..=500` on menu/customers/void-refund lists, `1..=100` cursor-paginated on `/api/v1/admin/users`, and query strings capped at 100 characters).
- **Typeahead suggestions (`GET /api/v1/search/suggestions?q=...&scope=all&limit=10`)** return RBAC-filtered ranked suggestions (`limit` `1..=25`) with `has_suggestions`, `count`, `label`, `subtitle`, `matched_field`, `match_kind`, and `score` across `menu_categories`, `menu_items`, `customers`, `users`, and `void_refund_logs`.

Menu, customer, user, and void/refund reads/suggestions use a 45-second Redis cache scoped by cafe, resource namespace, and normalized filter. Writes advance the relevant cafe-specific cache generation (`menu`, `customers`, `users`, `void_refund_logs`), including offline sync mutations. If Redis cache access fails, the request logs the cache error and reads from PostgreSQL.

The schema includes base B-tree prefix/list indexes, user-search indexes, and `pg_trgm` + `btree_gin` composite `(cafe_id, ...)` GIN indexes. Reorder endpoints update the submitted ordered IDs with one PostgreSQL set-based statement inside a transaction, instead of issuing one update per list item. `PUT /api/v1/menu/items/reorder` accepts `item_ids` in display order; optionally provide `category_hash_id` to reorder that category's complete item list. Without it, `item_ids` must cover the cafe's complete menu item list.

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

The schema includes search, user pagination, and recent-session indexes, the `user_permissions` grant table and lookup index, and aligns the `33`-permission catalog with the Flutter client's `30` app scopes (`users:manage`, `activity:read`, `activity:delete`, `reservations:write`, `sold_out:write`, `expenditure:write`, `ai:use`, etc., while preserving backend `api_keys:manage`, `system:admin`, and legacy `user:manage` compatibility), granting `sold_out:write` to `chef`, `reservations:write` to `waiter`, and keeping `activity:delete` restricted to `owner` and `superuser`. Default role grants are seeded only when a role has no permission assignments.

Both the Flutter `UserRole` enum and `coozy_backend` expose all 8 built-in roles (`superuser`, `owner`, `admin`, `manager`, `waiter`, `cashier`, `chef`, `staff`), so Chef, Waiter, Cashier, and custom-role accounts can be assigned and synced seamlessly across client and backend.

## Flutter synchronization contract

The synchronization upload routes accept the Flutter app's camelCase JSON fields. Chunk uploads include a `mutationIds` array aligned by index with the records; the server returns per-mutation acknowledgements and records each result in `sync_queue`.

- `POST /api/v1/sync/batch-mutations`: `cafeId`, `deviceId`, `batchId`, `clientTimestamp`, and `mutations`
- `POST /api/v1/sync/orders/batch`, `/api/v1/sync/invoices/batch`, and `/api/v1/sync/activity-logs/batch`: `cafeId`, `deviceId`, `batchSessionId`, chunk metadata (`chunkIndex`, `totalChunks`, `batchSize`, `isLastBatch`, `mutationIds`), and the matching `orders`, `invoices`, or `activityLogs` array (chunks of up to 20 records)

The tenant is taken from the authenticated user's token; the client-supplied `cafeId` is not used for authorization. These routes require `sync:write`; snapshot and pull require `sync:read`. Entity-level write checks during sync push also honor granular scopes (`sold_out:write` alongside `menu:write`, `reservations:write` alongside `tables:write`, and `expenditure:write` alongside `staff:manage`). The initial seeder grants core sync permissions to administrators, owners, and managers. The Flutter app persists a per-install device UUID rather than sharing a hardcoded device identity. Menu and variation sync payloads also support Drift v3 fields (`duration` in minutes, `durationSeconds`, `isSimpleVariation`, flexible `foodType` labels, nullable variation `name`, and string-or-number `quantity`).

Order `CREATE` mutations carry a complete aggregate with stable public UUID references and an idempotency key. The server resolves menu prices and calculates totals from canonical data. Order deletion is soft-deleted on the server and conflicts if an invoice already exists. Order `UPDATE` mutations are returned as conflicts until an explicit safe update workflow is implemented. Invoice `CREATE` mutations carry the stable order/invoice IDs, checkout adjustments, and tenders; totals are recomputed server-side and invoice application is idempotent. Invoice updates/deletes and unsupported generic mutations are reported as item failures rather than acknowledged as successful.

`GET /api/v1/sync/snapshot` returns camelCase JSON arrays across 32 tenant tables (`table_info`, `categories`, `subcategories`, `menu_items`, `menu_item_variations`, `customers`, `inventory`, `orders`, `order_items`, `invoices`, `invoice_items`, `payment_methods`, `payment_modes`, `waitlist`, `reservations`, `employees`, `attendance`, `leaves`, `expenditure_categories`, `expenditures`, `recipes`, `menu_recipes`, `combos`, `combo_items`, `taxes`, `discounts`, `extra_charges`, `stock_thresholds`, `stock_alerts`, `customer_loyalty`, `business_profiles`, and `app_settings`) bounded per table by `server.sync_snapshot_row_limit`, alongside `truncated` and `counts`.

Incremental `GET /api/v1/sync/pull` queries changed database rows (both REST mutations and sync writes) using composite `(updated_at, id)` watermarks persisted per device/entity in `sync_cursors` (with separate `user_activity_logs` and `user_activity_logs_below_owner` cursor isolation so Manager syncs never skip Owner-tier events for subsequent Owner syncs on shared devices), plus `sync_tombstones` and `has_more` pagination. Generic offline mutations (`categories`, `subcategories`, `menu_items`, `menu_item_variations`, `table_info`, `customers`, `inventory`, `waitlist`, `reservations`, `combos`, `taxes`, `discounts`, `extra_charges`, `payment_modes`, `app_settings`, `employees`, `expenditures`, `orders`, `invoices`, `user_activity_logs`) validate optimistic timestamps, record stale updates into `sync_conflicts` (`GET /api/v1/sync/conflicts` and `POST /api/v1/sync/conflicts/{conflict_id}/resolve`), and invalidate Redis read caches automatically. `POST /api/v1/sync/push` queues offline batches into `sync_queue` for draining by the background sync worker.

## User Activity Audit Logs

The schema includes the indexed `user_activity_logs` table (mirroring non-sync `audit_events` transactions automatically via `mirror_audit_event_tx` while redacting sensitive `before -> after` fields) and exposes tier-scoped endpoints under `/api/v1/activity-logs`:

- `GET /api/v1/activity-logs`: Filter by `user_hash_id`, `username`, `direction` (`all`, `by_user`, `on_user`), `from_date`, `to_date` (`YYYY-MM-DD`), `op_type`, `module`, `q`, `limit` (`1..=200`), and `offset`, returning `items`, `has_more`, `summary` KPI totals, `can_delete`, and `include_owner_tier`. Tier 1 (`owner`, `superuser`, `admin`) inspects all tiers; Tier 2 (`manager`, custom management roles) inspects strictly below-owner operations (`actor_tier > 1 AND (target_tier IS NULL OR target_tier > 1)`); Tier 3 returns HTTP `403`.
- `POST /api/v1/activity-logs`: Ingest single or chunked batches (`batch_session_id`, `chunk_index`, `total_chunks`, up to 200 items) idempotently by `hash_id`.
- `DELETE /api/v1/activity-logs/{hash_id}` and `POST|DELETE /api/v1/activity-logs/purge`: Restricted to **`owner`, `superuser`, or explicit `activity:delete` permission** (never seeded to `admin`, `manager`, or API keys), recording `sync_tombstones` so deletions propagate across devices on incremental `/api/v1/sync/pull`.

The menu and RBAC schema aligns with the Flutter Drift v3 schema: including `duration_seconds` (`0..=59`) on `menu_items` and `menu_item_variations`, `duration` stored in minutes, nullable `menu_item_variations.name`, flexible `VARCHAR(50)` `menu_item_variations.quantity`, non-empty `menu_items.food_type` up to 50 chars, `is_simple_variation` flags, and all 33 seeded permissions (`activity:read`, `activity:delete`, `reservations:write`, `sold_out:write`, `expenditure:write`, `ai:use`, etc.).

## Notifications

The backend persists an in-app notification for each active cafe user with `orders:read` or `kitchen:read` when an order is created. Notifications are committed in the same PostgreSQL transaction as the order, are visible only to their recipient, and include only the order's public UUID in `payload`.

Authenticated users with `notifications:read` can poll `GET /api/v1/notifications?unread_only=true&limit=50`, mark one notification read with `PATCH /api/v1/notifications/{notification_id}/read`, or mark their unread inbox read with `PATCH /api/v1/notifications/read-all`. The page size defaults to 50 and is capped at 100; use the returned `next_cursor` as the `cursor` query parameter to fetch older rows. Push delivery through FCM/APNs, email, or SMS is not configured; no provider credentials or delivery guarantees are assumed.

## API testing, token generation, and Swagger UI

The examples below assume port `8081` (the Docker Compose, `.env.example`, and `low-resource` default; use `8080` when running bare `config/default.toml`). Every HTTP API request except `/healthz`, `/readyz`, `/swagger-ui`, `/swagger-ui/`, `/swagger-ui/openapi.json`, and Swagger UI assets (when `enable_docs = true`) requires a UUIDv4 `X-Transaction-ID` header; Swagger UI injects it automatically on **Try it out** requests.

### 1. Check health and readiness

```bash
curl http://localhost:8081/healthz

curl http://localhost:8081/readyz
```

- `/healthz`: process liveness (`200 OK`, exempt from Redis rate limiting).
- `/readyz`: verifies draining state, PostgreSQL connectivity, compatible schema version, and Redis `PING` (`503 SERVICE_UNAVAILABLE` during shutdown drain or dependency failure; exempt from Redis rate limiting).

### 2. Generate tokens (`signup` or `login`)

**Option A — Create a workspace and get tokens in one call (`POST /api/v1/auth/signup`):**

(`password` requires at least 12 characters; `username` requires at least 3 characters using ASCII letters, digits, `.`, `_`, or `-`.)

```bash
SIGNUP_JSON="$(curl -sS -X POST http://localhost:8081/api/v1/auth/signup \
  -H 'Content-Type: application/json' \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174000' \
  -d '{
    "cafe_name": "Coozy Cafe",
    "first_name": "Cafe",
    "last_name": "Owner",
    "username": "owner",
    "email": "owner@example.com",
    "password": "StrongLocalPassword123!",
    "device_name": "local-swagger"
  }')"

export ACCESS_TOKEN="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["access_token"])' <<<"$SIGNUP_JSON")"
export REFRESH_TOKEN="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["refresh_token"])' <<<"$SIGNUP_JSON")"
export CAFE_HASH_ID="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["cafe_hash_id"])' <<<"$SIGNUP_JSON")"
echo "ACCESS_TOKEN ready (${#ACCESS_TOKEN} chars), CAFE_HASH_ID=$CAFE_HASH_ID"
```

**Option B — Log in with an existing account (`POST /api/v1/auth/login`, accepts `"username"` or `"email"`):**

```bash
LOGIN_JSON="$(curl -sS -X POST http://localhost:8081/api/v1/auth/login \
  -H 'Content-Type: application/json' \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174001' \
  -d '{
    "email": "admin@coozy.local",
    "password": "CoozyAdmin#2026!",
    "device_name": "local-swagger"
  }')"

export ACCESS_TOKEN="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["access_token"])' <<<"$LOGIN_JSON")"
export REFRESH_TOKEN="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["refresh_token"])' <<<"$LOGIN_JSON")"
```

(If the same `username` exists in multiple cafes, include `"cafe_hash_id": "<uuid>"`. If MFA is enabled on the account, include `"totp_code"` or `"recovery_code"`.)

### 3. Open and use Swagger UI smoothly

1. In local Docker Compose, Swagger UI is enabled by default (`COOZY__SERVER__ENABLE_DOCS=true`; to disable it, set `COOZY__SERVER__ENABLE_DOCS=false` in `.env` and run `./scripts/deploy-zero-downtime.sh deploy --mode bluegreen`). When running natively with Cargo without `.env`, export `COOZY__SERVER__ENABLE_DOCS=true` first (`config/default.toml` keeps `enable_docs = false`).

2. Open <http://localhost:8081/swagger-ui> in your browser.
3. Swagger UI loads the OpenAPI 3.1.0 spec from `/swagger-ui/openapi.json` and automatically attaches a UUIDv4 `X-Transaction-ID` header on **Try it out → Execute** calls.
4. Expand **`POST /api/v1/auth/signup`** (or `POST /api/v1/auth/login`) to generate an `access_token`, click **Authorize**, and paste the token into **`bearerAuth`** (without `Bearer `).
5. For saved collection testing in **Postman**, import [`docs/coozy_backend.postman_collection.json`](./docs/coozy_backend.postman_collection.json) (collection variables already set `base_url = http://localhost:8081`, `admin_email`, and `admin_password`; optionally also import [`docs/coozy_backend.postman_environment.json`](./docs/coozy_backend.postman_environment.json) or [`docs/coozy_backend.postman_globals.json`](./docs/coozy_backend.postman_globals.json)). Start with **`01. Health Check (No Auth)`** → **`02. Auth → 1. Login (Run First)`** to automatically save `access_token` and `refresh_token`, then call any endpoint in folders **03–12**.

### 4. Test protected endpoints, token rotation, and metrics

Create and list a table:

```bash
curl -sS -X POST http://localhost:8081/api/v1/tables \
  -H "Authorization: Bearer ${ACCESS_TOKEN}" \
  -H 'Content-Type: application/json' \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174005' \
  -d '{"table_no":"T1","table_label":"Window","nos_of_chairs":4}'

curl -sS http://localhost:8081/api/v1/tables \
  -H "Authorization: Bearer ${ACCESS_TOKEN}" \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174006'
```

Fetch the live OpenAPI spec and Prometheus metrics:

```bash
curl -sS http://localhost:8081/api/v1/openapi.json \
  -H "Authorization: Bearer ${ACCESS_TOKEN}" \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174007' | head -c 400

curl -sS http://localhost:8081/metrics \
  -H "Authorization: Bearer ${ACCESS_TOKEN}" \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174008'
```

Rotate tokens (`POST /api/v1/auth/refresh` returns a new `access_token` + `refresh_token` and invalidates the previous refresh token—never reuse an old `refresh_token`, or the server revokes the session family and emits a `SECURITY_RED_ALERT`), inspect active sessions, or log out:

```bash
REFRESH_JSON="$(curl -sS -X POST http://localhost:8081/api/v1/auth/refresh \
  -H 'Content-Type: application/json' \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174009' \
  -d "{\"refresh_token\":\"${REFRESH_TOKEN}\"}")"

export ACCESS_TOKEN="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["access_token"])' <<<"$REFRESH_JSON")"
export REFRESH_TOKEN="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["refresh_token"])' <<<"$REFRESH_JSON")"

curl -sS http://localhost:8081/api/v1/auth/sessions \
  -H "Authorization: Bearer ${ACCESS_TOKEN}" \
  -H 'X-Transaction-ID: 123e4567-e89b-42d3-a456-426614174010'
```

### Docs & observability URLs

- Swagger UI: <http://localhost:8081/swagger-ui> (enabled by default in local Compose; set `COOZY__SERVER__ENABLE_DOCS=true` when using bare `config/default.toml`)
- OpenAPI JSON (Swagger UI feed, docs-enabled): <http://localhost:8081/swagger-ui/openapi.json>
- OpenAPI JSON (live, authenticated): <http://localhost:8081/api/v1/openapi.json> (when `enable_docs = true`)
- OpenAPI 3.1.0 spec (static): [`docs/openapi.json`](./docs/openapi.json)
- Postman Collection (v2.1): [`docs/coozy_backend.postman_collection.json`](./docs/coozy_backend.postman_collection.json)
- Postman Environment: [`docs/coozy_backend.postman_environment.json`](./docs/coozy_backend.postman_environment.json)
- Postman Globals: [`docs/coozy_backend.postman_globals.json`](./docs/coozy_backend.postman_globals.json)
- Liveness: `http://localhost:8081/healthz`
- Readiness: `http://localhost:8081/readyz`
- Metrics (authenticated): `http://localhost:8081/metrics`

## Database migrations & CLI modes

Migrations are registered and executed from Rust code. By default (`database.auto_migrate = true`), server startup runs pending migrations automatically; for multi-replica production deployments, set `COOZY__DATABASE__AUTO_MIGRATE=false` and run dedicated CLI subcommands:

- `./coozy_backend serve` (default): HTTP + WebSocket/SSE server (and background workers when `server.enable_background_workers = true`)
- `./coozy_backend migrate`: apply migrations and seed roles/permissions idempotently, then exit
- `./coozy_backend worker`: run dedicated background workers (outbox relay, sync drainer, retention cleanup) with graceful `SIGTERM` drain

During migration execution, the application:

1. Creates/updates the `schema_migrations` history table (tracking `min_compatible_version` for N-1 Expand-and-Contract rollback safety)
2. Acquires a PostgreSQL advisory lock
3. Checks migration version, backward-compatibility window, and checksum
4. Executes pending migrations transactionally (allowing safe overlap/rollback across expand migrations while blocking unsafe contract rollbacks)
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
| Users, RBAC & Audit Logs | `/api/v1/admin/users/*`, `/api/v1/admin/roles/*`, `/api/v1/admin/permissions`, `/api/v1/admin/audit-events`, `/api/v1/admin/failure-logs`, `/api/v1/activity-logs*` |
| API Keys, Webhooks & Integrations | `/api/v1/admin/api-keys/*`, `/api/v1/admin/webhooks/*`, `/api/v1/integrations/{ping,menu,orders,inventory}` |
| Tables & Waitlist | `/api/v1/tables/*`, `/api/v1/waitlist/*` |
| Menu, Extras & Combos | `/api/v1/menu/*`, `/api/v1/combos/*`, `/api/v1/sold-out-board/*` |
| Customers, Loyalty & Reservations | `/api/v1/customers/*`, `/api/v1/loyalty/leaderboard`, `/api/v1/reservations/*` |
| Orders, KDS & Notifications | `/api/v1/orders/*`, `/api/v1/kitchen/*`, `/api/v1/ws/kitchen/*`, `/api/v1/notifications/*` (incl. `/stream` SSE) |
| Financial & POS Shifts | `/api/v1/checkout/*`, `/api/v1/invoices/*`, `/api/v1/void-refund-logs`, `/api/v1/shifts/*` |
| Inventory & Purchases | `/api/v1/inventory/*`, `/api/v1/purchases/*` (incl. `/bills`) |
| Staff Operations & Recipes | `/api/v1/staff/*`, `/api/v1/attendance/*`, `/api/v1/expenditures/*`, `/api/v1/recipes/*` |
| Reports & Drill-Downs | `/api/v1/reports/{report_name}` (21 dimensions + `demand-insights`), `/api/v1/reports/drill-down/{drill_down_name}` (9 bounded ledgers) |
| Search & Sync | `/api/v1/search/suggestions`, `/api/v1/sync/{snapshot,pull,push,batch-mutations,orders/batch,invoices/batch,activity-logs/batch,conflicts}` |
| POS Configuration & Settings | `/api/v1/settings/{profile,business-profile,app,taxes,discounts,extra-charges,payment-modes,payment-methods}` |

## Project structure

```text
assets/
└── swagger-ui/
    ├── swagger-initializer.js
    ├── swagger-ui-bundle.js
    ├── swagger-ui-standalone-preset.js
    └── swagger-ui.css
config/
├── default.toml
└── low-resource.toml
deploy/
├── haproxy/
│   └── haproxy.cfg
└── k8s/
    ├── README.md
    ├── analysis-template.yaml
    ├── configmap.yaml
    ├── kustomization.yaml
    ├── migration-job.yaml
    ├── pdb.yaml
    ├── rollout.yaml
    ├── services.yaml
    └── worker-deployment.yaml
docs/
├── coozy_backend.postman_collection.json
├── coozy_backend.postman_environment.json
├── coozy_backend.postman_globals.json
├── openapi.json
├── operations.md
└── screens/
    ├── README.md
    └── 01..11-*.md
scripts/
├── backup-postgres.sh
├── deploy-zero-downtime.sh
├── docker-entrypoint.sh
├── run-local.sh
└── setup-local.sh
src/
├── bootstrap.rs
├── config.rs
├── database/
│   ├── migrations/
│   │   ├── mod.rs
│   │   ├── runner.rs
│   │   └── v001_initial_schema.rs
│   ├── mod.rs
│   ├── pool.rs
│   └── seeders.rs
├── error.rs
├── http/
│   ├── activity_logs.rs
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
- PostgreSQL remains the source of truth for authentication sessions and financial records (including analytics/sync indexes, `daily_invoice_summaries` triggers & cursor index, `pg_trgm` + `btree_gin` search indexes, `pos_shifts`, `cash_drawer_movements`, `webhooks`, `webhook_deliveries`, `user_mfa`, `password_reset_tokens`, soft-delete partial indexes, `sync_cursors.last_synced_id`, `user_activity_logs` composite tier/actor/target/day-key/operation/module audit indexes, `duration_seconds`, nullable variation `name`, text variation `quantity`, flexible `food_type`, and 33-permission RBAC parity).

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

## API, screen & operations documentation

- Screen-by-screen Flutter-to-backend mapping, sync entity matrix, RBAC permissions, and payloads live in [docs/screens/README.md](docs/screens/README.md).
- Complete OpenAPI 3.1.0 specification and Postman collection live in [docs/openapi.json](docs/openapi.json) and [docs/coozy_backend.postman_collection.json](docs/coozy_backend.postman_collection.json).
- Additional deployment and operational details are in [docs/operations.md](docs/operations.md).
