# Render Hosting Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Configure `coozy_backend` for one-click Blueprint deployment on Render (`https://dashboard.render.com/`) with dynamic `PORT` binding, a Render-compatible health check, reverse-proxy IP resolution, comma-separated env-list parsing, and safe public defaults.

**Architecture:** Keep the existing multi-stage Alpine `Dockerfile` and `COOZY_PROFILE=low-resource` tuning, map Render's `PORT` env var inside `scripts/docker-entrypoint.sh`, add a dedicated headerless `GET /up` liveness probe and opt-in private-proxy `X-Forwarded-For` resolution in Axum, and provide a `render.yaml` Blueprint wiring the Docker Web Service to Render PostgreSQL and Render Key Value.

**Tech Stack:** Rust (edition `2024`, Axum `0.8`, `config` `0.15`, `serde`, `tokio`), POSIX `/bin/sh` container entrypoint, Docker (`rust:1.93-alpine` → `alpine:3.23`), Render Blueprint v1 (`render.yaml`).

**Spec:** [2026-12-29-render-hosting-design.md](../specs/2026-12-29-render-hosting-design.md)

## Global Constraints

- Preserve existing `GET /healthz` and `GET /readyz` contracts (`X-Transaction-ID` UUIDv4 required; missing/invalid returns `422 VALIDATION_FAILED`).
- Preserve existing `docker-compose.yml` behavior (`COOZY__SERVER__PORT=8080`, secret-file fallback in `/run/coozy-secrets`).
- Default `server.trust_private_proxy_ips` to `false` in `config/default.toml` so direct deployments do not trust arbitrary forwarding headers.
- Disable hardcoded bootstrap admin creation in `render.yaml` (`COOZY__BOOTSTRAP__ENABLED=false`) so default credentials (`CoozyAdmin#2026!`) are never exposed on a public Render URL.
- Declare `ipAllowList: []` on the `keyvalue` service in `render.yaml` and wire `COOZY__DATABASE__URL` (`fromDatabase`) and `COOZY__REDIS__URL` (`fromService`) internally.
- All `cargo fmt --all -- --check`, `cargo check --all-targets`, `cargo test`, and `cargo clippy --all-targets -- -D warnings` checks must pass with zero warnings.

## Review Focus

- **Secrets with digits or commas:** Ensure env-list parsing applies only to `server.cors_allowed_origins` and `server.trusted_proxy_ips` so numeric or comma-containing `COOZY__AUTH__JWT_SECRET` / `COOZY__BOOTSTRAP__PASSWORD` values remain uncoerced strings (pinned in Task 1).
- **Whitespace, trailing commas, or empty strings in comma-separated list env vars:** Clearing `COOZY__SERVER__CORS_ALLOWED_ORIGINS=""` or padding `"https://a.example, https://b.example, "` must produce clean trimmed entries without phantom empty-string validation errors (pinned in Task 1).
- **Spoofed or malformed `X-Forwarded-For` behind Render's proxy:** When `trust_private_proxy_ips = true`, direct public peers must still ignore `X-Forwarded-For`, private/CGNAT proxy peers (`10.x.x.x`, `100.64.x.x`) must resolve the rightmost untrusted client hop rather than a spoofed leftmost value, and missing/malformed headers must fall back safely to `remote_ip` (pinned in Task 2).
- **`GET /up` without `X-Transaction-ID` and without Redis vs `/healthz`:** `GET /up` without `X-Transaction-ID` must succeed (`200 OK`, server-generated UUIDv4 header, exempt from Redis rate limiting), while `GET /healthz` without `X-Transaction-ID` still returns `422` (pinned in Task 2).
- **Container entrypoint `PORT` & secret-dir behavior:** `scripts/docker-entrypoint.sh` must map `PORT` → `COOZY__SERVER__PORT` only when `COOZY__SERVER__PORT` is unset, preserve explicit `COOZY__SERVER__PORT`, and succeed under `set -eu` when `/run/coozy-secrets` does not exist and `COOZY__DATABASE__URL` / `COOZY__REDIS__URL` are pre-set (pinned in Task 3).

---

## File Structure

- `config/default.toml`: Add `trust_private_proxy_ips = false` under `[server]`.
- `src/config.rs`: Add `trust_private_proxy_ips: bool` on `ServerConfig`, `load_with_profile_and_env` helper + custom comma-separated `Vec<T>` serde deserializers for `cors_allowed_origins` and `trusted_proxy_ips`, and unit tests.
- `src/http.rs`: Store `trust_private_proxy_ips` on `AppState`, mount `GET /up`, exempt `/up` from missing `X-Transaction-ID` and rate limiting, update `trusted_client_ip` with private/loopback/link-local/CGNAT range checks, and add unit tests.
- `src/http/auth.rs`: Pass `state.trust_private_proxy_ips` into `super::trusted_client_ip` inside `login`.
- `scripts/docker-entrypoint.sh`: Map `PORT` → `COOZY__SERVER__PORT` when `COOZY__SERVER__PORT` is unset.
- `render.yaml`: New Render Blueprint v1 manifest (`coozy-backend`, `coozy-redis`, `coozy-postgres`).
- `README.md` & `docs/operations.md`: Add Render (`dashboard.render.com`) Blueprint deployment, signup/bootstrap, CORS, docs-hardening, and plan-upgrade guidance.

---

### Task 1: Config Proxy Flag & Env List Parsing

**Files:**
- Modify: `config/default.toml`
- Modify: `src/config.rs`
- Test: `src/config.rs` (module `tests`)

**Interfaces:**
- Produces:
  - `ServerConfig::trust_private_proxy_ips: bool`
  - `AppConfig::load_with_profile_and_env(profile: Option<&str>, env_source: Environment) -> Result<Self, ConfigError>` (called by `load_with_profile` with `Environment::with_prefix("COOZY").separator("__")`)

- [ ] **Step 1: Write failing tests in `src/config.rs`**

Add unit tests in `src/config.rs::tests`:
- `default_config_disables_private_proxy_trust`: verifies `config/default.toml` deserializes `settings.server.trust_private_proxy_ips == false`.
- `env_source_parses_comma_separated_cors_and_proxy_ips_while_keeping_secrets_as_strings`: constructs an `Environment::with_prefix("COOZY").separator("__").source(Some(HashMap::from([...])))` containing:
  - `COOZY__DATABASE__URL = "postgres://localhost/coozy"`
  - `COOZY__AUTH__JWT_SECRET = "123456,78901234567890123456789012"` (digits + comma)
  - `COOZY__SERVER__TRUST_PRIVATE_PROXY_IPS = "true"`
  - `COOZY__SERVER__CORS_ALLOWED_ORIGINS = "https://app.example.com, https://admin.example.com, "` (spaces + trailing comma)
  - `COOZY__SERVER__TRUSTED_PROXY_IPS = "10.0.0.1, 100.64.0.2"`
  and asserts `validate().is_ok()`, `settings.server.trust_private_proxy_ips == true`, `cors_allowed_origins == vec!["https://app.example.com", "https://admin.example.com"]`, `trusted_proxy_ips == vec!["10.0.0.1".parse()?, "100.64.0.2".parse()?]`, and `jwt_secret` matches unchanged.
- `env_source_empty_cors_origins_yields_empty_vec`: passes `COOZY__SERVER__CORS_ALLOWED_ORIGINS = " , "` and asserts `cors_allowed_origins.is_empty()` and `validate().is_ok()`.

- [ ] **Step 2: Run config tests to verify they fail**

Run: `cargo test config::tests`
Expected: FAIL to compile (`no field trust_private_proxy_ips on type ServerConfig` / `load_with_profile_and_env` not defined).

- [ ] **Step 3: Implement `trust_private_proxy_ips` and comma-separated deserializers in `config/default.toml` and `src/config.rs`**

1. In `config/default.toml` under `[server]`, add `trust_private_proxy_ips = false` right after `trusted_proxy_ips = []`.
2. In `src/config.rs`:
   - Add `#[serde(default)] pub trust_private_proxy_ips: bool` on `ServerConfig`.
   - Implement two small serde helper functions (or one generic `deserialize_comma_list<'de, D, T: FromStr>`) supporting both TOML sequences (`visit_seq`) and comma-separated env strings (`visit_str`, trimming whitespace and skipping empty items, propagating parse errors for invalid `IpAddr`). Attach them via `#[serde(deserialize_with = ...)]` on `ServerConfig::trusted_proxy_ips` and `ServerConfig::cors_allowed_origins` (do NOT enable `try_parsing(true)` globally on `Environment`).
   - Extract `pub fn load_with_profile_and_env(profile: Option<&str>, env_source: Environment) -> Result<Self, ConfigError>` and delegate `load_with_profile` to it using `Environment::with_prefix("COOZY").separator("__")`.

- [ ] **Step 4: Run config tests to verify they pass**

Run: `cargo test config::tests`
Expected: PASS (all existing and new tests in `config::tests` pass).

- [ ] **Step 5: Commit Task 1**

```bash
git add config/default.toml src/config.rs
git commit -m "feat: add private proxy trust setting and env list parsing"
```

---

### Task 2: Render Health Probe (`/up`) & Private-Proxy IP Resolution

**Files:**
- Modify: `src/http.rs`
- Modify: `src/http/auth.rs`
- Test: `src/http.rs` (module `tests`)

**Interfaces:**
- Consumes: `ServerConfig::trust_private_proxy_ips` from Task 1.
- Produces:
  - `GET /up` route (`mounted_routes`, `request_context`, `enforce_rate_limit`)
  - `AppState::trust_private_proxy_ips: bool` (initialized `false` in `AppState::new`, `config.server.trust_private_proxy_ips` in `AppState::from_config`)
  - `trusted_client_ip<'a>(remote_ip: IpAddr, forwarded_for: impl IntoIterator<Item = &'a HeaderValue>, trusted_proxy_ips: &HashSet<IpAddr>, trust_private_proxy_ips: bool) -> IpAddr`

- [ ] **Step 1: Write failing tests in `src/http.rs`**

Update existing calls to `trusted_client_ip(..., false)` in `forwarded_client_ip_is_used_only_through_trusted_proxies`, and add tests in `src/http.rs::tests`:
- `up_probe_succeeds_without_transaction_id_or_redis`: calls `test_router().oneshot(GET "/up")` with no `x-transaction-id` header (note `test_router()` uses unreachable dummy Redis `127.0.0.1` so this also pins rate-limit exemption), asserts `200 OK`, a valid UUIDv4 `x-transaction-id` response header, and `json["data"]["status"] == "ok"`. Also asserts `GET /up` with an explicit UUIDv4 `x-transaction-id` echoes that exact UUIDv4.
- `private_proxy_forwarding_resolves_cgnat_and_rfc1918_proxies_only_when_enabled`: tests `trusted_client_ip` with:
  - `trust_private_proxy_ips = false` and CGNAT peer `100.64.0.10` + `X-Forwarded-For: 198.51.100.7` → returns `100.64.0.10`
  - `trust_private_proxy_ips = true` and CGNAT peer `100.64.0.10` + `X-Forwarded-For: 203.0.113.9, 198.51.100.7, 10.0.0.5` → returns `198.51.100.7` (rightmost non-private/non-trusted hop, ignoring spoofed leftmost `203.0.113.9` and inner private `10.0.0.5`)
  - `trust_private_proxy_ips = true` and public peer `203.0.113.9` + `X-Forwarded-For: 198.51.100.7` → returns `203.0.113.9`
  - `trust_private_proxy_ips = true` and private peer `10.0.0.1` with missing or invalid (`"bad-ip"`) `X-Forwarded-For` → falls back to `10.0.0.1`.

- [ ] **Step 2: Run HTTP tests to verify they fail**

Run: `cargo test http::tests`
Expected: FAIL (`trusted_client_ip` signature mismatch / `GET /up` returns `422` or `404`).

- [ ] **Step 3: Implement `/up` and `trust_private_proxy_ips` in `src/http.rs` and `src/http/auth.rs`**

1. Add `trust_private_proxy_ips: bool` to `AppState` (`false` in `AppState::new`, `config.server.trust_private_proxy_ips` in `AppState::from_config`).
2. In `mounted_routes`, add `.route("/up", get(liveness))`.
3. In `enforce_rate_limit`, update exemption to `if path == "/healthz" || path == "/up" || request.method() == Method::OPTIONS`.
4. In `request_context`, exempt `request.uri().path() == "/up" && raw_transaction_header.is_none()` alongside `is_mcp_without_header` (do NOT exempt `/healthz` or `/readyz`).
5. Implement `is_private_or_cgnat_ip(ip: IpAddr) -> bool` (covering `Ipv4Addr`: loopback, private RFC1918, link-local, CGNAT `100.64.0.0/10` (`(octets[0] == 100) && (octets[1] & 0b1100_0000 == 64)`), unspecified; `Ipv6Addr`: loopback `::1`, ULA `fc00::/7`, link-local `fe80::/10`, and `to_ipv4_mapped()` delegation). Update `trusted_client_ip` and its call sites in `enforce_rate_limit` (`src/http.rs`) and `login` (`src/http/auth.rs`) to pass `state.trust_private_proxy_ips`.

- [ ] **Step 4: Run HTTP and auth tests to verify they pass**

Run: `cargo test http::tests`
Expected: PASS (all tests including `missing_transaction_id_is_rejected_with_standard_envelope`, `up_probe_succeeds_without_transaction_id_or_redis`, and `private_proxy_forwarding_resolves_cgnat_and_rfc1918_proxies_only_when_enabled` pass).

- [ ] **Step 5: Commit Task 2**

```bash
git add src/http.rs src/http/auth.rs
git commit -m "feat: add /up render health probe and private proxy IP trust"
```

---

### Task 3: Render Blueprint (`render.yaml`), Entrypoint `PORT` Wiring & Docs

**Files:**
- Modify: `scripts/docker-entrypoint.sh`
- Create: `render.yaml`
- Modify: `README.md`
- Modify: `docs/operations.md`

**Interfaces:**
- Consumes:
  - `GET /up` and `COOZY__SERVER__TRUST_PRIVATE_PROXY_IPS` from Tasks 1–2.
  - Existing `Dockerfile`, `config/low-resource.toml`, and `scripts/docker-entrypoint.sh`.

- [ ] **Step 1: Define entrypoint & Blueprint verification checks**

Target assertions to verify after implementation:
- `scripts/docker-entrypoint.sh` with `PORT=10000`, `COOZY__DATABASE__URL=postgres://u:p@h/db`, `COOZY__REDIS__URL=redis://h:6379`, and missing `/run/coozy-secrets` exports `COOZY__SERVER__PORT=10000` and preserves the DB/Redis URLs without failing under `set -eu`.
- `scripts/docker-entrypoint.sh` with `PORT=10000` and `COOZY__SERVER__PORT=8080` preserves `COOZY__SERVER__PORT=8080`.
- `render.yaml` parses cleanly as valid YAML and declares `coozy-backend` (`runtime: docker`, `healthCheckPath: /up`), `coozy-redis` (`type: keyvalue`, `ipAllowList: []`), and `coozy-postgres` under `databases:`.

- [ ] **Step 2: Update `scripts/docker-entrypoint.sh`**

Before `exec /app/coozy_backend "$@"`, add:
```sh
if [ -n "${PORT:-}" ] && [ -z "${COOZY__SERVER__PORT:-}" ]; then
  export COOZY__SERVER__PORT="$PORT"
fi
```

- [ ] **Step 3: Create `render.yaml`**

Create `render.yaml` at the repo root with:
- `services`:
  - `type: web`, `name: coozy-backend`, `runtime: docker`, `plan: free` (with inline comment noting `starter` for always-on), `dockerfilePath: ./Dockerfile`, `dockerContext: .`, `healthCheckPath: /up`, and `envVars`:
    - `COOZY_PROFILE=low-resource`
    - `COOZY__SERVER__HOST=0.0.0.0`
    - `COOZY__SERVER__TRUST_PRIVATE_PROXY_IPS=true`
    - `COOZY__SERVER__ENABLE_DOCS=true` (comment: set `"false"` in production once verified)
    - `COOZY__BOOTSTRAP__ENABLED=false` (comment: prevents exposing default password; sign up via `POST /api/v1/auth/signup` or enable with custom `COOZY__BOOTSTRAP__*`)
    - `COOZY__AUTH__JWT_SECRET` (`generateValue: true`)
    - `COOZY__DATABASE__URL` (`fromDatabase: { name: coozy-postgres, property: connectionString }`)
    - `COOZY__REDIS__URL` (`fromService: { type: keyvalue, name: coozy-redis, property: connectionString }`)
  - `type: keyvalue`, `name: coozy-redis`, `plan: free` (comment: upgrade to `starter` for persistence), `maxmemoryPolicy: allkeys-lru`, `ipAllowList: []`
- `databases`:
  - `name: coozy-postgres`, `plan: free` (comment: free databases expire after 30 days; upgrade to `basic-256mb` / `starter` for persistent production), `databaseName: coozythecafe`, `user: coozy`

- [ ] **Step 4: Update `README.md` and `docs/operations.md`**

1. In `README.md`, add a concise **Hosting on Render (`dashboard.render.com`)** section covering:
   - **New → Blueprint** on `https://dashboard.render.com/` using `render.yaml`.
   - First-owner workspace creation via `https://<your-service>.onrender.com/swagger-ui` (`POST /api/v1/auth/signup`) or setting `COOZY__BOOTSTRAP__ENABLED=true` with custom `COOZY__BOOTSTRAP__EMAIL` and `COOZY__BOOTSTRAP__PASSWORD` in Render's Environment tab.
   - Setting `COOZY__SERVER__CORS_ALLOWED_ORIGINS` (comma-separated) for browser/Flutter-web clients, setting `COOZY__SERVER__ENABLE_DOCS=false` after testing, and upgrading from `free` to paid plans to avoid 15-minute idle spin-down, ephemeral 25 MB Key Value, and 30-day Free Postgres expiration.
   - Add `render.yaml` to the `Project structure` tree in `README.md`.
2. In `docs/operations.md`, document `GET /up` under `Health probes`, `server.trust_private_proxy_ips` under `Rate limiting and authorization`, and a short `Render Blueprint` note under `Docker`.

- [ ] **Step 5: Verify entrypoint behavior, YAML validity, and full Rust check suite**

Run:
1. Shell subshell checks verifying `scripts/docker-entrypoint.sh` `PORT` fallback, explicit `COOZY__SERVER__PORT` precedence, and absence of `/run/coozy-secrets`.
2. `python3 -c 'import yaml; yaml.safe_load(open("render.yaml"))'` (or PyYAML/ruby YAML check) to confirm `render.yaml` parses cleanly.
3. Full Rust verification suite:
   ```bash
   cargo fmt --all -- --check && cargo check --all-targets && cargo test && cargo clippy --all-targets -- -D warnings
   ```
Expected: All entrypoint checks pass, `render.yaml` is valid YAML, `cargo fmt`, `cargo check`, `cargo test`, and `cargo clippy` all exit `0` with zero warnings.

- [ ] **Step 6: Commit Task 3**

```bash
git add scripts/docker-entrypoint.sh render.yaml README.md docs/operations.md
git commit -m "feat: add Render Blueprint, container PORT mapping, and deploy docs"
```
