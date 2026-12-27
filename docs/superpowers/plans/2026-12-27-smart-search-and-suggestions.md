# Smart Search & Typeahead Suggestions Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Replace prefix-only `LIKE` search across `coozy_backend` with typo-tolerant, multi-word, relevance-ranked PostgreSQL (`pg_trgm` + `btree_gin` + `tsvector`) search, enforce bounded pagination/limits for large datasets, and expose `GET /api/v1/search/suggestions` for typeahead UI suggestions behind a clean search abstraction.

**Architecture:** All search input normalization, query-mode tiering (fast prefix B-tree for 1–2 chars, trigram + `'simple'` full-text GIN for 3+ chars), and sanitized `to_tsquery` construction live in a dedicated `src/http/search.rs` module wired into `AppState` and `AppConfig`. Existing search endpoints preserve their response envelopes while gaining smart ranking and bounds, and `GET /api/v1/search/suggestions` adds RBAC-enforced, Redis-cached typeahead suggestions across permitted scopes.

**Tech Stack:** Rust (Axum 0.8, SQLx 0.8, Redis 0.29, Serde, Validator, Tower), PostgreSQL 17 (`pg_trgm`, `btree_gin`, `tsvector`), OpenAPI 3.1.0, Postman Collection v2.1.

## Global Constraints

- Tenant boundary: every query MUST scope by `auth.cafe_id` first (`cafe_id = $1`); never filter tenants from client input.
- Every HTTP request requires `X-Transaction-ID` (UUIDv4) and standard `SuccessEnvelope` / `ApiError` responses; protected routes require `authenticate` middleware and permission checks (`menu:read`/`write`, `customers:read`/`write`, `users:manage`/`system:admin`, `invoices:read`/`write`).
- Search input must be trimmed, collapsed for extra spaces, lowercased, and rejected when longer than 100 characters (`422 VALIDATION_FAILED` on `"search"` or `"q"`).
- No unbounded queries on searchable resources; enforce validated `limit` bounds (`1..=500` on list endpoints, `1..=25` on suggestions).
- Preserve all existing uncommitted edits in `README.md`; keep `cargo fmt --all -- --check`, `cargo check`, `cargo clippy --all-targets -- -D warnings`, and tests clean.

## Review Focus

- SQL injection or `to_tsquery` syntax errors from punctuation (`&`, `|`, `'`, `(`, `)`, `:`, `*`, `%`, `_`, `\`) in user search strings -> pin with unit tests on `SearchQueryPlan::build` and `build_prefix_tsquery`.
- 1–2 character queries triggering full-table or noisy fuzzy trigram scans -> pin `SearchMode::PrefixOnly` for queries shorter than `fuzzy_min_chars` (3).
- RBAC leak via unified `GET /api/v1/search/suggestions` -> pin `403 FORBIDDEN` HTTP tests when requesting an unauthorized `scope` or when calling `scope=all` with zero readable permissions.
- Keyset cursor pagination drift in `GET /api/v1/admin/users` -> preserve `(u.created_at, u.id)` keyset ordering while upgrading the search filter predicate.
- Cache staleness after offline sync or admin/void mutations -> invalidate `"menu"`, `"customers"`, `"users"`, and `"void_refund_logs"` namespaces across `sync.rs`, `auth.rs`, `admin_users.rs`, `remaining.rs`, and `financial.rs`.

---

### Task 1: Search Configuration & Migration v013 (`pg_trgm` + `btree_gin` + `tsvector`)

**Files:**
- Modify: `coozy_backend/config/default.toml`
- Modify: `coozy_backend/src/config.rs`
- Modify: `coozy_backend/src/http.rs` (`AppState`)
- Create: `coozy_backend/src/database/migrations/v013_smart_search_indexes.rs`
- Modify: `coozy_backend/src/database/migrations/mod.rs`
- Modify: `coozy_backend/src/database/migrations/runner.rs`
- Modify: `coozy_backend/tests/migrations.rs`

**Interfaces:**
- Produces: `config::SearchConfig` (`backend`, `default_limit`, `max_limit`, `suggestion_limit`, `max_suggestion_limit`, `fuzzy_min_chars`, `max_query_tokens`), `AppState.search: SearchConfig`, `CURRENT_SCHEMA_VERSION = 13`, migration `v013_smart_search_indexes`.

- [x] **Step 1: Write failing config tests in `src/config.rs`**
  - Test `operator_defaults_deserialize_and_validate_with_secrets_supplied` checks `[search]` defaults (`backend == "postgresql"`, `suggestion_limit == 10`, `max_limit == 500`, `fuzzy_min_chars == 3`).
  - Test `validate_rejects_invalid_search_config` asserts `validate()` fails for unsupported `backend = "invalid"`, `max_limit == 0`, `default_limit > max_limit`, `suggestion_limit > max_suggestion_limit`, or `fuzzy_min_chars < 2`.

- [x] **Step 2: Run `cargo test config::tests` to confirm RED**
  - Expected: compile error (`no field search on AppConfig`).

- [x] **Step 3: Implement `SearchConfig` in `src/config.rs`, `[search]` in `config/default.toml`, and `search: SearchConfig` on `AppState` in `src/http.rs`**
  - Derive `Clone, Debug, Deserialize` and implement `Default` on `SearchConfig`; mark `#[serde(default)]` on `AppConfig.search`.
  - Validate in `AppConfig::validate()` that `backend == "postgresql"`, `1 <= default_limit <= max_limit <= 1000`, `1 <= suggestion_limit <= max_suggestion_limit <= 100`, `2 <= fuzzy_min_chars <= 10`, `1 <= max_query_tokens <= 20`.

- [x] **Step 4: Write migration test assertion updates in `tests/migrations.rs` & migration v013**
  - Create `src/database/migrations/v013_smart_search_indexes.rs` enabling `pg_trgm` and `btree_gin`, and adding composite `(cafe_id, ...)` GIN trigram and `'simple'` 2-arg `to_tsvector` indexes on `menu_categories`, `menu_items`, `customers`, `user_logins`, and `void_refund_logs`.
  - Register `v013` in `src/database/migrations/mod.rs` and bump `CURRENT_SCHEMA_VERSION` to `13` in `src/database/migrations/runner.rs`.
  - Update `tests/migrations.rs` expected migration count to `13` and assert the new v013 indexes.

- [x] **Step 5: Run `cargo test config::tests` and `cargo test database::migrations::runner::tests` to verify GREEN**
  - Expected: PASS (`migration_registry_is_ordered_and_unique` and `config::tests::*`).

---

### Task 2: Search Query Planning, Bounds Validation & Shared Cache Delegation (`src/http/search.rs`)

**Files:**
- Create: `coozy_backend/src/http/search.rs`
- Modify: `coozy_backend/src/http/cache.rs`
- Modify: `coozy_backend/src/http.rs`

**Interfaces:**
- Produces:
  - `SearchMode::{Empty, PrefixOnly, Full}`
  - `SearchQueryPlan { raw_normalized: String, mode: SearchMode, prefix_pattern: String, contains_pattern: String, tsquery: String, fuzzy_term: Option<String> }`
  - `SearchQueryPlan::build(raw: Option<String>, fuzzy_min_chars: usize, max_tokens: usize, meta: RequestMeta) -> Result<SearchQueryPlan, ApiError>`
  - `parse_limit(limit: Option<i64>, default: i64, max: i64, meta: RequestMeta) -> Result<i64, ApiError>`
  - `parse_page(page: Option<i64>, meta: RequestMeta) -> Result<i64, ApiError>`
  - `parse_offset(offset: Option<i64>, meta: RequestMeta) -> Result<i64, ApiError>`
  - `SearchScope` & `SearchProvider` / `PostgresSearchEngine`

- [x] **Step 1: Write failing unit tests in `src/http/search.rs`**
  - `query_plan_tiers_empty_short_and_full_inputs`: `None`/`"   "` -> `Empty`; `"la"` -> `PrefixOnly`, `fuzzy_term: None`, `prefix_pattern: "la%"`; `"  Iced   Latte  "` -> `Full`, `raw_normalized: "iced latte"`, `contains_pattern: "%iced latte%"`, `tsquery: "iced:* & latte:*"`, `fuzzy_term: Some("iced latte")`.
  - `query_plan_sanitizes_sql_operators_and_punctuation_in_tsquery`: `"Tea_50% & (Hot) 'Chai'!"` -> `prefix_pattern` escapes `_`, `%`, `\\`; `tsquery` is `"tea:* & 50:* & hot:* & chai:*"`; pure punctuation `"!@#"` produces `tsquery: ""`.
  - `query_plan_caps_tokens_and_rejects_overlong_input`: 12 words capped to `max_tokens` (8); 101-char input returns `ApiError` (`VALIDATION_FAILED` on `"search"`).
  - `pagination_validators_enforce_bounds`: rejects `limit <= 0`, `limit > max`, `page <= 0`, `offset < 0`, `offset > 100_000`.

- [x] **Step 2: Verify RED with `cargo test http::search::tests`**
  - Expected: compile error (`module search not found`).

- [x] **Step 3: Implement `SearchQueryPlan`, `SearchProvider` trait, `PostgresSearchEngine`, and validation helpers in `src/http/search.rs`; delegate `cache::normalize_search` & `cache::prefix_pattern` cleanly so no logic is duplicated**

- [x] **Step 4: Run `cargo test http::search::tests` and `cargo test http::cache::tests` to verify GREEN**
  - Expected: PASS.

---

### Task 3: Upgrade All Resource Search Endpoints & Cache Invalidation

**Files:**
- Modify: `coozy_backend/src/http/menu.rs` (`list_categories`, `list_items`)
- Modify: `coozy_backend/src/http/customers.rs` (`list_customers`)
- Modify: `coozy_backend/src/http/admin_users.rs` (`list_users`, `update_user`, `update_user_status`, `replace_user_roles`)
- Modify: `coozy_backend/src/http/remaining.rs` (`list_void_refunds`, `create_void_refund`)
- Modify: `coozy_backend/src/http/sync.rs` (invalidate `"menu"` / `"customers"` on sync mutations)
- Modify: `coozy_backend/src/http/auth.rs` (invalidate `"users"` on `register`)
- Modify: `coozy_backend/src/http/financial.rs` (invalidate `"void_refund_logs"` on offline void/refund)

**Interfaces:**
- Consumes: `SearchQueryPlan`, `parse_limit`, `parse_page`, `parse_offset`, `super::reports::parse_date_bound`.
- Preserves existing JSON response shapes on all 5 endpoints while upgrading search predicates, relevance ranking (where not keyset-cursor constrained), and bounds.

- [x] **Step 1: Write failing unit & HTTP validation tests across `menu.rs`, `customers.rs`, `remaining.rs`**
  - Test `menu::tests`: `parse_category_filter` accepts UUID or integer ID and rejects malformed strings (`422` on `"category_id"`); `list_items` / `list_categories` reject `limit > 500` or `page == 0` via `tower::ServiceExt` with `AuthContext` or query validation helpers.
  - Test `customers::tests`: `list_customers` rejects `limit == 0` or `limit > 500` and overlong `search`.
  - Test `remaining::tests`: `VoidRefundListQuery` validation rejects unsupported `event_type`, inverted `from`/`to` dates, negative `offset`, and `limit > 500`.

- [x] **Step 2: Run targeted tests to verify RED**
  - Expected: compile / assertion failures.

- [x] **Step 3: Implement upgraded search queries, bounds, and cache invalidations**
  - `menu.rs`: `list_categories` supports `search` + `limit` (default `max_limit`, max `500`), ranked smart search, Redis cached. `list_items` supports `category_id` (UUID or integer), `category_hash_id`, `is_available`, `search`, `page`, `limit` (default `50` when `page` is set else `max_limit`, max `500`), ranked across `name` + `description`, Redis cached.
  - `customers.rs`: `list_customers` supports `search` + `limit` (default `max_limit`, max `500`), ranked smart search across `name`, `phone_number`, `email`, Redis cached.
  - `admin_users.rs`: `list_users` upgrades `WHERE` search filter to `SearchQueryPlan` (prefix for <3 chars, combined expression `LIKE` + `%` + `<%` for >=3 chars) while preserving `(u.created_at, u.id)` cursor pagination.
  - `remaining.rs`: `list_void_refunds` accepts `event_type`, `search`, `from`, `to`, `limit` (default `max_limit`, max `500`), `offset` (default `0`), filtering and ranking across `reason_label`, `item_name`, `table_name`, `custom_notes`.
  - Add missing `cache::invalidate` calls in `sync.rs`, `auth.rs`, `admin_users.rs`, `remaining.rs`, `financial.rs`.

- [x] **Step 4: Run `cargo test` on modified modules to verify GREEN**
  - Expected: all new and existing module tests pass.

---

### Task 4: Dedicated Typeahead Suggestions Route (`GET /api/v1/search/suggestions`) & Documentation

**Files:**
- Modify: `coozy_backend/src/http/search.rs`
- Modify: `coozy_backend/src/http.rs` (register `search::routes(state.clone())`)
- Modify: `coozy_backend/docs/openapi.json`
- Modify: `coozy_backend/docs/coozy_backend.postman_collection.json`
- Modify: `coozy_backend/README.md`

**Interfaces:**
- Exposes `GET /api/v1/search/suggestions?q=...&scope=...&limit=...` returning `SuccessEnvelope<SuggestionResponse>` (`query`, `scope`, `has_suggestions`, `count`, `suggestions`).

- [x] **Step 1: Write failing HTTP contract tests in `src/http/search.rs` (and `src/http.rs`)**
  - Unauthenticated request to `/api/v1/search/suggestions` returns `401 UNAUTHENTICATED`.
  - Authorized request with `?scope=invalid` returns `422 VALIDATION_FAILED` (`field: "scope"`).
  - Authorized request with `?limit=26` returns `422 VALIDATION_FAILED` (`field: "limit"`).
  - Authorized request with `?q=   ` (empty/whitespace) and valid read permission returns `200 OK` with `data.has_suggestions == false`, `data.count == 0`, `data.suggestions == []` (without touching DB!).
  - Waiter with only `menu:read` calling `?scope=customers&q=rah` receives `403 FORBIDDEN`; user with zero searchable permissions calling `?scope=all&q=lat` receives `403 FORBIDDEN`.
  - Test `merge_and_rank_suggestions` orders exact > prefix > substring/FTS > fuzzy across scopes and truncates to `limit`.

- [x] **Step 2: Run `cargo test http::search::tests` to confirm RED**
  - Expected: failure (route/handler not wired).

- [x] **Step 3: Implement `GET /api/v1/search/suggestions` handler, per-scope Redis-cached fetchers via `PostgresSearchEngine`, and wire `search::routes` into `src/http.rs`**

- [x] **Step 4: Update `docs/openapi.json`, `docs/coozy_backend.postman_collection.json`, and `README.md`**
  - Add `/api/v1/search/suggestions` and updated parameters on `/api/v1/menu/categories`, `/api/v1/menu/items`, `/api/v1/customers` in `docs/openapi.json`.
  - Add Search Suggestions request(s) to `docs/coozy_backend.postman_collection.json`.
  - Update the search section in `README.md` (preserving all pre-existing edits!) to document `pg_trgm` + `btree_gin` + `tsvector` smart search, bounded pagination, and `GET /api/v1/search/suggestions`.

- [x] **Step 5: Run full verification suite (`cargo fmt --all -- --check`, `cargo check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`) and inspect outputs**
  - Confirm all search/config/migration/HTTP tests pass with zero warnings or errors, and document the unrelated pre-existing failure `http::reports::tests::parse_date_bound_handles_rfc3339_and_date_only` if still present.
