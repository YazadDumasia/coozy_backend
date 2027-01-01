# Kubernetes & Argo Rollouts Deployment

These manifests provide multi-node zero-downtime progressive canary rollouts (`1% -> 20% -> 25% -> 50% -> 100%`) with automated Prometheus rollback and separated database migrations.

## Prerequisites

1. Create `coozy-backend-secrets` with `COOZY__DATABASE__URL`, `COOZY__REDIS__URL`, and `COOZY__AUTH__JWT_SECRET` (at least 32 bytes).
2. Configure your cluster Ingress/Gateway traffic router in `rollout.yaml` (`trafficRouting`) for exact fractional weights; without a traffic router, Argo Rollouts adjusts canary vs stable pod replica ratios.
3. Ensure `COOZY__SERVER__TRUSTED_PROXY_CIDRS` in `configmap.yaml` matches your cluster Ingress/Gateway/LB subnet CIDRs.

## Rollout & Instant Rollback Commands

```bash
# Run expand-compatible migrations before rolling pods
kubectl apply -f deploy/k8s/migration-job.yaml
kubectl wait --for=condition=complete job/coozy-backend-migrate --timeout=120s

# Deploy / update Rollout + worker + PDB
kubectl apply -k deploy/k8s/
kubectl argo rollouts status coozy-api --watch

# Instant rollback to previous stable revision
kubectl argo rollouts undo coozy-api
```
