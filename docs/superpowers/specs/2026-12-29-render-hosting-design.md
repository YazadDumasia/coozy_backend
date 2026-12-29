# Render Hosting Design (`dashboard.render.com`)

**Date:** 2026-12-29  
**Size:** Small change (Blueprint configuration, container entrypoint `PORT` mapping, platform health probe, reverse-proxy IP handling, env-list parsing, and deployment documentation)

## Intent & Why

Prepare `coozy_backend` to deploy cleanly on Render (`https://dashboard.render.com/`) via a Blueprint (`render.yaml`) so the Rust API, PostgreSQL database, and Redis-compatible Key Value store provision and wire together automatically without disrupting local Docker Compose or host builds.

## Goals, Non-Goals & Anti-Goals

- **Goals:**
  - Provide a one-click `render.yaml` Blueprint at the repository root for Render's **New → Blueprint** flow using the existing `Dockerfile`, `COOZY_PROFILE=low-resource`, Render PostgreSQL, and Render Key Value.
  - Honor Render's injected `PORT` environment variable inside the container without breaking `docker-compose.yml` (`COOZY__SERVER__PORT=8080`).
  - Provide a headerless HTTP health check path (`GET /up`) compatible with Render's `healthCheckPath` while keeping `/healthz` and `/readyz` contracts (`X-Transaction-ID` UUIDv4 required) intact.
  - Resolve client IPs behind Render's reverse proxy (`X-Forwarded-For`) when explicitly enabled, and support comma-separated environment values for `server.cors_allowed_origins` and `server.trusted_proxy_ips`.
  - Disable default hardcoded admin provisioning on Render (`COOZY__BOOTSTRAP__ENABLED=false`) and document safe first-account creation and production hardening for `dashboard.render.com`.
- **Non-Goals:**
  - Adding database migrations, altering existing API business logic, or changing `/healthz`/`/readyz` header validation.
  - Provisioning external (non-Render) databases in the Blueprint.
- **Anti-Goals:**
  - Exposing the default `admin@coozy.local` / `CoozyAdmin#2026!` credentials on a public Render URL.
  - Breaking existing `docker-compose.yml`, `./scripts/run-local.sh`, or unit tests.
  - Allowing all public traffic behind Render's proxy to collapse into a single IP rate-limit bucket.

## Constraints

- **Render Free Tier Behavior:** `render.yaml` targets `free` plans so the stack can be tested immediately at zero cost. On Render's free tier, Web Services spin down after 15 minutes of inactivity, Key Value is capped at 25 MB without persistence, and Free PostgreSQL databases expire 30 days after creation (plus a 14-day grace period). Switching `plan` fields to `starter` (or higher) makes the deployment persistent and always-on.
- **Memory Budget:** Render Free/Starter Web Services run with 512 MB RAM; `COOZY_PROFILE=low-resource` (`config/low-resource.toml`) bounds PostgreSQL pool connections (`5`), worker threads (`1`), in-flight requests (`64`), and Argon2 memory (`19456` KiB).
- **Render Blueprint Schema:** Render `keyvalue` services require `ipAllowList` (set to `[]` for private internal-only access), and `COOZY__AUTH__JWT_SECRET` generated via `generateValue: true` satisfies the 32-byte minimum requirement.

## Approaches Considered

1. **Approach 1 (Selected): Full Render Blueprint (`render.yaml`)**  
   Defines the Docker Web Service, Render Key Value (`type: keyvalue`), and Render PostgreSQL (`databases:`) together, wiring `COOZY__DATABASE__URL` (`fromDatabase`) and `COOZY__REDIS__URL` (`fromService`) automatically. Selected for one-step import on `dashboard.render.com` and zero manual connection-string management.
2. **Approach 2: Render Web Service Only + External PostgreSQL & Redis**  
   Same repo fixes with external managed PostgreSQL/Redis credentials entered manually in Render's Environment tab. Avoids Render's 30-day Free Postgres expiry, at the cost of extra manual setup across multiple vendors.
3. **Dropped: Render Native Rust Runtime (`runtime: rust`)**  
   Bypasses the existing ~34 MB Alpine `Dockerfile` (which pins Rust `1.93` for edition `2024` and packages `config/` and `scripts/docker-entrypoint.sh`) for no benefit.

## Design Changes

- **`render.yaml` (new):**
  - Web Service `coozy-backend` (`runtime: docker`, `plan: free`, `dockerfilePath: ./Dockerfile`, `dockerContext: .`, `healthCheckPath: /up`).
  - Env vars: `COOZY_PROFILE=low-resource`, `COOZY__SERVER__HOST=0.0.0.0`, `COOZY__SERVER__TRUST_PRIVATE_PROXY_IPS=true`, `COOZY__SERVER__ENABLE_DOCS=true`, `COOZY__BOOTSTRAP__ENABLED=false`, `COOZY__AUTH__JWT_SECRET` (`generateValue: true`), `COOZY__DATABASE__URL` (`fromDatabase`), and `COOZY__REDIS__URL` (`fromService`).
  - `coozy-redis` (`type: keyvalue`, `plan: free`, `maxmemoryPolicy: allkeys-lru`, `ipAllowList: []`).
  - `coozy-postgres` (`plan: free`, `databaseName: coozythecafe`, `user: coozy`).
- **`scripts/docker-entrypoint.sh`:**
  - If `PORT` is set and `COOZY__SERVER__PORT` is unset, export `COOZY__SERVER__PORT="$PORT"` before launching `/app/coozy_backend`. Existing Compose overrides (`COOZY__SERVER__PORT: 8080`) remain unaffected.
- **`src/config.rs` & `config/default.toml`:**
  - Add `server.trust_private_proxy_ips: bool` (default `false`) to `ServerConfig` and `config/default.toml`.
  - Enable comma-separated env parsing specifically for `server.cors_allowed_origins` and `server.trusted_proxy_ips` without altering string secret parsing.
- **`src/http.rs` & `src/http/auth.rs`:**
  - Mount `GET /up` returning `200 OK` with the standard `HealthStatus { status: "ok" }` JSON envelope, exempt from `X-Transaction-ID` validation (generating a UUIDv4 correlation ID server-side when omitted) and exempt from Redis rate limiting.
  - Extend `trusted_client_ip` (used by `enforce_rate_limit` and `auth::login`) with a `trust_private_proxy_ips` flag so private/loopback/link-local/CGNAT proxy hops are trusted only when configured (such as on Render).
  - Add unit tests covering `/up`, `trust_private_proxy_ips` forwarding resolution, and comma-separated env list overrides.
- **`README.md` & `docs/operations.md`:**
  - Add a **Hosting on Render (`dashboard.render.com`)** section detailing Blueprint deployment, initial account creation (`POST /api/v1/auth/signup` or custom `COOZY__BOOTSTRAP__*`), configuring `COOZY__SERVER__CORS_ALLOWED_ORIGINS`, disabling Swagger UI (`COOZY__SERVER__ENABLE_DOCS=false`) when hardening, and upgrading `plan` tiers for always-on/persistent production.

## Left to Planning / Implementation

- Verify exact `config` `0.15` `Environment::list_separator` + `with_list_parse_key` behavior via unit test so secret strings containing commas or digits are never coerced.
- Run `cargo fmt --all -- --check`, `cargo check --all-targets`, `cargo test`, and `cargo clippy --all-targets -- -D warnings` after edits.
