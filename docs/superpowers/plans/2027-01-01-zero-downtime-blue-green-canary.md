# Enterprise Zero-Downtime Blue/Green & Canary Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Harden `coozy_backend` for zero-downtime rolling, blue/green, and progressive canary updates (`1% -> 20% -> 25% -> 50% -> 100%`) with N-1 rollback safety, and provide both Docker Compose + HAProxy and Kubernetes + Argo Rollouts orchestration.

**Architecture:** The Rust binary implements orchestrator-agnostic lifecycle contracts (probe exemption, two-phase drain on `SIGTERM`, clean WS/SSE shutdown, `migrate`/`worker` CLIs, N-1 schema compatibility in `schema_migrations`, versioned Redis cache keys, CIDR proxy trust, and build/drain metrics). Docker Compose + HAProxy (`deploy/haproxy/`, `scripts/deploy-zero-downtime.sh`) provides runnable local/single-VM blue/green & canary switching, while `deploy/k8s/` provides Kubernetes + Argo Rollouts manifests.

**Tech Stack:** Rust (Axum 0.8, SQLx 0.8, Redis 0.29, Tokio 1), PostgreSQL, Redis, Docker Compose, HAProxy 3.0 Alpine, Kubernetes + Argo Rollouts.

**Spec:** [2027-01-01-zero-downtime-canary-design.md](../specs/2027-01-01-zero-downtime-canary-design.md)

## Global Constraints

- Keep `cargo fmt --all -- --check`, `cargo check --all-targets`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` clean with zero warnings.
- Do not add crates to `Cargo.toml` (`Dockerfile` uses `--locked`).
- Maintain backward compatibility for existing `config/default.toml`, `config/low-resource.toml`, `AppState::new`, and all protected API routes requiring `X-Transaction-ID`.
- Verify live Docker Compose build, HAProxy weighted traffic shifting (`1 -> 20 -> 25 -> 50 -> 100`), zero-downtime draining, and instant rollback before finishing.

## Review Focus

- `trusted_proxy_cidrs` supplied via comma-separated env var vs TOML array -> pin with `config::tests` + `TrustedProxies` unit tests.
- Rolling back to `v(N-1)` when DB `schema_migrations` is at an expand version `N` -> pin with `runner::tests::evaluate_schema_compatibility_*` and `audit_expand_migration_safety` DDL lint tests.
- Standard load balancer probing `/healthz` or `/readyz` without `X-Transaction-ID` or exceeding rate limits -> pin with router HTTP tests in `src/http.rs`.
- `/readyz` returning `503` immediately during `SIGTERM` drain while `/healthz` stays `200` and SSE/WS streams close cleanly -> pin with drain/shutdown tests in `src/http.rs`, `src/http/websocket.rs`, and `src/http/notifications.rs`.
- Mixed-version Redis cache isolation -> pin with `cache::tests::read_cache_key_isolates_by_contract_version`.

---

### Task 1: Expand-and-Contract Migration Compatibility & DDL Audits
- [x] **Files:** `src/database/migrations/runner.rs`, `src/database/migrations/v001_initial_schema.rs`, `src/database/migrations/mod.rs`
- [x] **Tests:** `database::migrations::runner::tests::*`, `database::migrations::schema_sql_audit_tests::*`

### Task 2: Lifecycle Config, CIDR Proxy Matcher, Cache Versioning & CLI Subcommands
- [x] **Files:** `config/default.toml`, `src/config.rs`, `src/http/cache.rs`, `src/main.rs`, `src/bootstrap.rs`
- [x] **Tests:** `config::tests::*`, `http::cache::tests::*`

### Task 3: Drain-Aware `/readyz`, LB Probe Support, Build Metrics & Clean WS/SSE Shutdown
- [x] **Files:** `src/http.rs`, `src/http/websocket.rs`, `src/http/notifications.rs`, `src/bootstrap.rs`
- [x] **Tests:** `http::tests::*`, `http::websocket::tests::*`, `http::notifications::tests::*`

### Task 4: HAProxy + Docker Compose Blue/Green & Canary Rollout Stack
- [x] **Files:** `Dockerfile`, `docker-compose.yml`, `deploy/haproxy/haproxy.cfg`, `scripts/deploy-zero-downtime.sh`, `.dockerignore`
- [x] **Verification:** `docker compose config`, HAProxy config check, live Docker Compose blue/green & `1->20->25->50->100` canary + rollback test with zero failed requests.

### Task 5: Kubernetes + Argo Rollouts Manifests & Enterprise Operations Runbook
- [x] **Files:** `deploy/k8s/*`, `docs/operations.md`, `README.md`
- [x] **Verification:** YAML validation, full `cargo fmt`, `cargo clippy`, `cargo test`, `docker compose` end-to-end verification, and `git status`/`git diff` review.
