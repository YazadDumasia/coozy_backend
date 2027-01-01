# 06 — Customers & Loyalty Program

**Flutter Package:** `customer`  
**Backend Modules:** [`src/http/customers.rs`](../../src/http/customers.rs), [`src/http/search.rs`](../../src/http/search.rs), [`src/http/sync.rs`](../../src/http/sync.rs)

---

## Screen Inventory

| Screen | Package | Purpose | Backend Integration |
|---|---|---|---|
| `CustomerListScreen` | `customer` | Search/filter customers, add/edit/delete customer profiles, view loyalty points/tier & leaderboard | REST `/api/v1/customers*`, `/api/v1/loyalty/leaderboard`, `/api/v1/search/suggestions?scope=customers` + Sync `customers` (`CREATE`, `UPDATE`, `DELETE`) |

---

## 1. Direct REST Endpoints

| Action | Method & Path | RBAC Permission | Notes |
|---|---|---|---|
| Search customers | `GET /api/v1/customers?search=&limit=500` | `customers:read` \| `customers:write` | Tiered prefix/substring/full-text/trigram search across name, phone, email; 45s Redis cache (`customers` namespace). |
| Typeahead | `GET /api/v1/search/suggestions?q=&scope=customers&limit=10` | `customers:read` \| `customers:write` | Ranked typeahead suggestions. |
| Create customer | `POST /api/v1/customers` | `customers:write` | Requires `phone_number` (`4..30`), optional `name`, `iso_code` (default `"+91"`), `email`. |
| Get customer | `GET /api/v1/customers/{customer_id}` | `customers:read` \| `customers:write` | Returns `CustomerData`. |
| Update customer | `PUT/PATCH /api/v1/customers/{customer_id}` | `customers:write` | Updates profile and invalidates `customers` cache. |
| Delete customer | `DELETE /api/v1/customers/{customer_id}` | `customers:write` | Soft-deletes customer and writes `sync_tombstones`. |
| Get loyalty | `GET /api/v1/customers/{customer_id}/loyalty` | `customers:read` \| `customers:write` | Returns balance, tier (`Bronze`, `Silver`, `Gold`, `Platinum`), lifetime earned/redeemed, and recent loyalty transactions. |
| Earn points | `POST /api/v1/customers/{customer_id}/loyalty/earn` | `customers:write` \| `invoices:write` | `{ points (1..1_000_000), bill_amount?, order_hash_id?, invoice_hash_id?, notes? }`. |
| Redeem points | `POST /api/v1/customers/{customer_id}/loyalty/redeem` | `customers:write` \| `invoices:write` | Rejects with `409` if balance insufficient. |
| Adjust points | `POST /api/v1/customers/{customer_id}/loyalty/adjust` | `customers:write` | `{ points_delta, notes? }`. |
| Leaderboard | `GET /api/v1/loyalty/leaderboard` | `customers:read` \| `customers:write` | Top cafe customers ordered by points/spend. |

### Example Request (`POST /api/v1/customers/{customer_id}/loyalty/earn`)
```json
{
  "points": 25,
  "bill_amount": 250.00,
  "notes": "Counter reward"
}
```

---

## 2. Offline Sync Contract

- `CustomerRepositoryImpl` dispatches `SyncEntityType.customers.key` (`"customers"`) with `CREATE`, `UPDATE`, `DELETE`.
- `sync.rs` handles `("customers", "CREATE" | "UPDATE" | "DELETE")` under `customers:write`, writes tombstones on delete, and invalidates Redis `customers` cache.
- `customer_loyalty` is replicated downward via `GET /api/v1/sync/snapshot` and `GET /api/v1/sync/pull`, while point mutations run server-side on invoice creation (`POST /api/v1/invoices` / `sync/invoices/batch`) or loyalty endpoints.
