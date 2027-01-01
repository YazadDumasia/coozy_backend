# Enterprise Zero-Downtime Rollout, Canary, and Rollback Design

## Intent & Context

Enable `coozy_backend` to roll out new releases with near-zero downtime behind any enterprise load balancer, supporting both:
1. **Blue/Green zero-downtime switching** with pre-traffic verification and warm-standby instant rollback (recommended default for POS/KDS consistency).
2. **Progressive canary traffic shifting** (`1% -> 20% -> 25% -> 50% -> 100%`) with automated error-rate gating and instant rollback to `0%` canary.

Because this codebase is shared across senior backend developers and environments, zero-downtime primitives live inside the Rust service (orchestrator-agnostic), while the repository ships both a runnable **Docker Compose + HAProxy** stack (local/CI/single-VM) and **Kubernetes + Argo Rollouts** manifests (`deploy/k8s/`).

## Goals

- Standard, load-balancer-compatible `/healthz` and `/readyz` probes (no mandatory `X-Transaction-ID`, `/readyz` exempt from IP rate limits).
- Two-phase graceful drain on `SIGTERM`: flip `/readyz` to `503` during a configurable pre-stop drain window while continuing to serve requests, then gracefully close HTTP, SSE (`/api/v1/notifications/stream`), KDS WebSockets (`1012 Service Restart`), background workers, and PostgreSQL pool.
- Expand-and-Contract database migration compatibility (`min_compatible_version`) plus decoupled `./coozy_backend migrate` and `./coozy_backend worker` CLI subcommands.
- Version-isolated Redis read cache keys (`coozy:read:{contract}:...`) so mixed `v1`/`v2` instances never clash on cached JSON.
- Trusted proxy CIDR + IP resolution so `X-Forwarded-For` works reliably behind dynamic LB/Ingress networks.
- Version/draining observability on `/metrics` (`coozy_build_info`, `coozy_backend_draining`).
- Runnable HAProxy Blue/Green + Canary Docker Compose stack with automated rollout/rollback CLI (`scripts/deploy-zero-downtime.sh`) and Kubernetes/Argo Rollouts manifests (`deploy/k8s/`).

## Non-Goals & Constraints

- No external crates added to `Cargo.toml` (`Dockerfile` builds with `--locked`).
- Preserve existing tenant-isolation, RBAC, and `SuccessEnvelope`/`ApiError` contracts on all API endpoints.
- Keep `docker compose up -d --build` working as a single-command local/staging startup.
- Keep destructive schema changes (`DROP COLUMN`, `RENAME`, breaking `ALTER`) disallowed inside backward-compatible expand migrations via unit tests.

## Approaches Considered & Chosen Architecture

- **Docker Compose + HAProxy only:** Great for single hosts, insufficient for multi-node HA teams.
- **Kubernetes + Argo Rollouts only:** Great for multi-node production, forces cluster setup on developers just to verify draining/canary shifts.
- **Chosen — Shared Rust Lifecycle Contracts + Dual Deployment Targets:**
  - **Rust Service Core (`src/`):** Implements probe exemptions, draining state machine, clean SSE/WS close, `migrate`/`worker` CLIs, N-1 migration compatibility, Redis cache key versioning, and CIDR-based proxy trust.
  - **Single-Host / CI / Staging (`docker-compose.yml` + `deploy/haproxy/` + `scripts/deploy-zero-downtime.sh`):** HAProxy front-end routing between `api-blue` and `api-green` slots with live runtime-socket weight shifting (`0-100%`) and automatic `/readyz` + `/metrics` rollback.
  - **Enterprise Multi-Node (`deploy/k8s/`):** Argo `Rollout` (`1 -> 20 -> 25 -> 50 -> 100`), `PreSync` migration `Job`, Prometheus `AnalysisTemplate` auto-rollback, dedicated `worker` `Deployment`, and `PodDisruptionBudget`.

## Rollback & Migration Discipline

1. Every schema evolution that overlaps `v(N-1)` and `v(N)` must use **Expand-and-Contract**:
   - **Expand release (`min_compatible_version < version`):** Additive changes only (nullable columns, new tables, `IF NOT EXISTS` indexes). Old `v(N-1)` instances continue running and can be rolled back to without crashing.
   - **Contract release (`min_compatible_version == version`):** Drops deprecated columns/constraints only after `v(N-1)` is retired and the rollback window is closed.
2. Keep the previous release slot warm at `weight 0` during a bake window so rollback is a sub-second traffic flip rather than an image rebuild.
