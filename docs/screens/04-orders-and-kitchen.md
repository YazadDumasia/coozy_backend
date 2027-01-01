# 04 — Waiter Order Placement, Order Management & Kitchen Display (KDS)

**Flutter Packages:** `waiter_order_placement`, `order_management`, `kitchen_management`  
**Backend Modules:** [`src/http/orders.rs`](../../src/http/orders.rs), [`src/http/remaining.rs`](../../src/http/remaining.rs), [`src/http/websocket.rs`](../../src/http/websocket.rs), [`src/http/search.rs`](../../src/http/search.rs), [`src/http/sync.rs`](../../src/http/sync.rs)

---

## Screen Inventory

| Screen | Package | Primary Purpose | Backend Integration |
|---|---|---|---|
| `WaiterOrderPlacementScreen` | `waiter_order_placement` | Build cart & submit dine-in/takeaway/delivery order | `POST /api/v1/orders`, `DELETE` / chunk sync `POST /api/v1/sync/orders/batch` |
| `MenuItemPickerScreen` / `MenuItemSearchScreen` | `waiter_order_placement` | Browse menu & typeahead search | `GET /api/v1/menu/items`, `GET /api/v1/search/suggestions?scope=menu_items` |
| `OrderListScreen` / `OrderInfoScreen` / `DeleteOrderDialog` | `order_management` | Inspect active orders, add items, transfer table, cancel, reorder display | `GET/POST/PATCH/DELETE /api/v1/orders*`, `POST /api/v1/orders/reorder` |
| `KitchenPage` | `kitchen_management` | Live kitchen queue, start cooking / mark ready / serve, real-time WS updates | `GET /api/v1/kitchen/items`, `PATCH /api/v1/kitchen/items/{item_id}/status`, `POST /api/v1/ws/kitchen/ticket`, WS `GET /api/v1/ws/kitchen?ticket=...` |

---

## 1. Waiter Order Placement & Order Management

### Direct REST Endpoints
| Action | Method & Path | RBAC Permission | Notes |
|---|---|---|---|
| List orders | `GET /api/v1/orders?status=&include_items=true&limit=500` | `orders:read` \| `orders:write` \| `kitchen:read` | Optional `status` and `include_items=true`. |
| Create order | `POST /api/v1/orders` | `orders:write` | Supports `X-Idempotency-Key`. Prices items server-side, deducts BOM recipe stock, notifies `orders:read`/`kitchen:read` users, and emits `order.created` outbox event. |
| Get order | `GET /api/v1/orders/{order_id}` | `orders:read` \| `orders:write` \| `kitchen:read` | Returns `OrderData` with `items`. |
| Add order item | `POST /api/v1/orders/{order_id}/items` | `orders:write` | Appends `OrderItemRequest` to open ticket and recalculates totals. |
| Void order item | `DELETE /api/v1/orders/{order_id}/items/{item_hash_id}` | `orders:write` | Cancels line item, restores BOM stock, recalculates totals. |
| Transition status | `PATCH /api/v1/orders/{order_id}/status` | `orders:write` | `{ "status": "inProgress" }` — emits KDS outbox event. |
| Cancel order | `POST /api/v1/orders/{order_id}/cancel` | `orders:write` | Optional `{ reason_code, reason_label, notes }`; restores BOM stock & records void/refund log. |
| Transfer table | `POST /api/v1/orders/{order_id}/transfer-table` | `orders:write` | `{ "table_hash_id": "<uuid>", "table_name"?: "T4" }`. |
| Reorder display | `POST /api/v1/orders/reorder` | `orders:write` | `{ "order_ids": ["<uuid>", ...] }` (`1..500`, unique). |

### Typeahead Search (`MenuItemSearchScreen`)
- `GET /api/v1/search/suggestions?q=lat&scope=menu_items&limit=10` (requires `menu:read`/`menu:write` for `menu_items` scope). Returns ranked `SuggestionItem` entries (`exact`, `prefix`, `substring`, `full_text`, `fuzzy`).

---

## 2. Kitchen Display System (`KitchenPage`)

### Real-Time WebSocket Auth Flow
1. Issue a single-use 60-second ticket:
   - `POST /api/v1/ws/kitchen/ticket` (`kitchen:read` or `kitchen:write`) -> `{ "ticket": "<64-hex>", "expires_in_seconds": 60 }`.
2. Upgrade WebSocket connection:
   - `GET /api/v1/ws/kitchen?ticket=<ticket>` (`101 Switching Protocols`).
   - `?token=<JWT>` is a deprecated fallback disabled by default when `auth.allow_legacy_ws_query_token = false`.
   - Enforces per-user (`5`) and per-cafe (`50`) concurrent connection limits and `300s` idle timeout.

### Queue & Status Updates
- `GET /api/v1/kitchen/items?status=pending` (`kitchen:read` | `kitchen:write` | `orders:read`).
- `PATCH /api/v1/kitchen/items/{item_id}/status` (`kitchen:write`) — accepts numeric `id` or UUID `hash_id` and `{ "status": "preparing" | "ready" | "served" | "cancelled" }`. Publishes updates via Redis pub/sub and outbox.

---

## 3. Offline Sync Contract

- **Order Chunked Batch (`POST /api/v1/sync/orders/batch`):**
  - Requires `sync:write` + `orders:write`.
  - Accepts `1..20` order payloads per chunk (`OfflineOrderPayload` / `OfflineOrderUpdate` / `OfflineOrderDeletion`).
  - `CREATE`: idempotent via `idempotencyKey`, resolves menu prices server-side, deducts BOM stock.
  - `DELETE`: soft-deletes uninvoiced orders (returns conflict if an invoice already exists).
  - `UPDATE`: updates pre-invoice orders via `OfflineOrderUpdate` when valid or returns `CONFLICT_STATE`.
- **Generic Mutation Gaps to Note:**
  - `KitchenLocalDataSourceImpl` dispatches `SyncEntityType.orderItems.key` (`"order_items"`, `UPDATE`) and `orders` (`UPDATE`); `OrderManagementLocalDataSourceImpl` dispatches `"orders"` (`UPDATE`).
  - `apply_generic_mutation_inner` in [`src/http/sync.rs`](../../src/http/sync.rs) does **not** handle `orders` or `order_items` generic batch mutations (returning `CONFLICT_STATE` in `failures`); `orders` must be routed through `POST /api/v1/sync/orders/batch` (as [`sync_repository_impl.dart`](../../../coozy_the_cafe/lib/packages/synchronise/data/repositories/sync_repository_impl.dart#L308) already separates `orders`).
