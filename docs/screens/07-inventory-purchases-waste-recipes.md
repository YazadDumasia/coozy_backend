# 07 — Inventory, Stock Alerts, Waste/Shelf Count, Purchases & Recipes

**Flutter Packages:** `inventory`, `inventory_intelligence`, `waste_and_shelf`, `purchase`, `recipes`  
**Backend Modules:** [`src/http/inventory.rs`](../../src/http/inventory.rs), [`src/http/operations.rs`](../../src/http/operations.rs), [`src/http/remaining.rs`](../../src/http/remaining.rs), [`src/http/sync.rs`](../../src/http/sync.rs)

---

## Screen Inventory

| Screen | Package | Purpose | Sync Support Status |
|---|---|---|---|
| `InventoryListScreen` / `AddEditInventoryScreen` / `InventoryPickerPage` | `inventory` | Raw material CRUD & manual stock adjustments | `inventory` (`CREATE`, `UPDATE`, `DELETE`) supported in `sync.rs`; `inventory_stock_adjustments` (`CREATE`) is **not** handled in generic sync (use REST) |
| `StockAlertsPage` / `ThresholdConfigDialog` / `ReorderSummaryDialog` | `inventory_intelligence` | Low-stock thresholds, active alert triage, auto-reorder suggestions & PO creation | Read via `snapshot`/`pull` (`stock_thresholds`, `stock_alerts`); write via REST |
| `WasteAndShelfCountPage` | `waste_and_shelf` | Log food waste and physical shelf counts | `inventory_stock_adjustments` (`CREATE`) is **not** handled in generic sync (use REST `/api/v1/inventory/waste` and `/api/v1/inventory/shelf-count`) |
| `PurchaseListScreen` / `AddPurchaseScreen` | `purchase` | Single-line purchases & multi-line vendor purchase bills | `purchases` (`CREATE`/`UPDATE`/`DELETE`) is **not** handled in generic sync (use REST `/api/v1/purchases*`) |
| `RecipesListScreen` / `RecipesBookmarkListScreen` / `RecipesInfoScreen` / `AddEditRecipeScreen` | `recipes` | Culinary recipes & ingredient BOM mapping | `recipes` & `menu_recipes` read via `snapshot`/`pull`; `recipes` (`CREATE`/`UPDATE`/`DELETE`) is **not** handled in generic sync (use REST `/api/v1/recipes*`) |

---

## 1. Inventory, Adjustments, Waste & Shelf Count

| Action | Method & Path | RBAC Permission | Notes |
|---|---|---|---|
| List inventory | `GET /api/v1/inventory?low_stock_only=false` | `inventory:read` \| `inventory:write` | When `low_stock_only=true`, filters to enabled rows with `current_stock <= COALESCE(min_threshold, 5)`. |
| Create / Get / Update / Disable | `POST /api/v1/inventory`, `GET/PUT/PATCH/DELETE /api/v1/inventory/{inventory_id}` | `inventory:read` / `inventory:write` | Manages raw material items (`name`, `purchase_unit`, `cost_per_unit`, `current_stock`). |
| Adjust stock | `POST /api/v1/inventory/adjust` | `inventory:write` | `{ inventory_hash_id, quantity, adjustment_type: "add"\|"remove"\|"set", reason? }` (`kind = "manual"`). |
| Record waste | `POST /api/v1/inventory/waste` | `inventory:write` | Same `StockAdjustmentRequest` contract (`kind = "waste"`), decrements stock `FOR UPDATE` & syncs alerts. |
| Record shelf count | `POST /api/v1/inventory/shelf-count` | `inventory:write` | Same `StockAdjustmentRequest` contract (`kind = "shelfCount"`). |
| Adjustment ledger | `GET /api/v1/inventory/adjustments` | `inventory:read` \| `inventory:write` | Optional `?inventory_hash_id=`, `?kind=`, `?limit=`. |

---

## 2. Inventory Intelligence (`StockAlertsPage`, `ThresholdConfigDialog`)

| Action | Method & Path | RBAC Permission | Notes |
|---|---|---|---|
| Reorder suggestions | `GET /api/v1/inventory/reorder-suggestions` | `inventory:read` \| `inventory:write` | Items where `is_enabled = TRUE` and `current_stock <= COALESCE(min_threshold, 5)`. |
| Create reorder PO | `POST /api/v1/inventory/reorder` | `inventory:write` | `{ inventory_hash_id, quantity, vendor_name?, bill_number? }`. |
| List thresholds | `GET /api/v1/inventory/thresholds` | `inventory:read` \| `inventory:write` | Returns configured `stock_thresholds`. |
| Upsert threshold | `PUT /api/v1/inventory/{inventory_id}/threshold` | `inventory:write` | `{ min_threshold, reorder_quantity, is_auto_reorder_enabled?, preferred_supplier?, preferred_unit_cost? }`; recalculates active alert. |
| List alerts | `GET /api/v1/inventory/alerts?status=active` | `inventory:read` \| `inventory:write` | Optional `?status=active\|acknowledged\|dismissed\|reordered`. |
| Update alert | `PATCH /api/v1/inventory/alerts/{alert_id}` | `inventory:write` | `{ status, remarks? }`. |

---

## 3. Purchases (`PurchaseListScreen`, `AddPurchaseScreen`)

- **Single-line Purchase:** `GET /api/v1/purchases` (`inventory:read`), `POST /api/v1/purchases` (`inventory:write`, `{ inventory_hash_id, quantity, purchase_price, unit_cost?, vendor_name?, bill_number?, purchase_date_time? }`) — recalculates weighted-average `cost_per_unit`.
- **Multi-line Purchase Bills:** `GET /api/v1/purchases/bills`, `POST /api/v1/purchases/bills` (`{ vendor_name, bill_number?, purchase_date, lines: [{ inventory_hash_id, quantity, rate }] }`), `GET /api/v1/purchases/bills/{bill_id}`.

---

## 4. Recipes & BOM (`recipes`)

- `GET /api/v1/recipes`, `GET /api/v1/recipes/{recipe_id}` (`inventory:read` | `inventory:write`) — `{recipe_id}` accepts UUID `hash_id` or numeric `id`.
- `POST /api/v1/recipes`, `PUT/PATCH/DELETE /api/v1/recipes/{recipe_id}` (`inventory:write`).
- `PUT /api/v1/recipes/{recipe_id}/ingredients` (`inventory:write`) — replaces BOM ingredients `[{ inventory_hash_id, quantity_required, unit }]`.
- `PUT /api/v1/menu/items/{item_id}/recipe` (`menu:write`) — links menu item/variation to recipe.

> **Sync Integration Caveat:** While `inventory` generic mutations (`CREATE`, `UPDATE`, `DELETE`) are applied by `sync.rs`, Flutter's offline dispatches for `inventory_stock_adjustments`, `purchases`, and `recipes` currently hit the fallback `_ => Err(ApiError::conflict)` in `apply_generic_mutation_inner`. Use the REST endpoints above for stock adjustments, waste, shelf counts, purchases, and recipes until generic sync arms are added.
