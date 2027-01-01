# 03 — Menu Categories, Subcategories, Items, Variations, Combos & Sold-Out Board

**Flutter Packages:** `menu_category`, `menu_subcategory`, `menu_item`, `sold_out_board`, `combo_engine`  
**Backend Modules:** [`src/http/menu.rs`](../../src/http/menu.rs), [`src/http/menu_extras.rs`](../../src/http/menu_extras.rs), [`src/http/operations.rs`](../../src/http/operations.rs), [`src/http/sync.rs`](../../src/http/sync.rs)

---

## Screen Inventory

| Screen | Package | Primary Purpose | Sync Entity & Operations |
|---|---|---|---|
| `MenuCategoryFullListScreen` / `AddNewMenuCategoryScreen` / `EditMenuCategoryScreen` | `menu_category` | Category CRUD & drag-reorder | `categories` (`CREATE`, `UPDATE`, `DELETE`, `REORDER`) |
| `MenuSubcategoryFullListScreen` / `AddNewMenuSubcategoryScreen` / `MenuSubcategoryUpdateDialog` | `menu_subcategory` | Subcategory CRUD & drag-reorder | `subcategories` (`CREATE`, `UPDATE`, `DELETE`, `REORDER`) |
| `MenuItemListScreen` | `menu_item` | Search/filter dishes, scoped drag-reorder (`Icons.sort`) | `menu_items` (`REORDER`, `DELETE`) |
| `AddEditMenuItemScreen` | `menu_item` | Create/edit dish + variations (minutes/seconds prep time, flexible `food_type`, text `quantity`) | `menu_items` + `menu_item_variations` (`CREATE`, `UPDATE`, `DELETE`) |
| `MenuItemDetailScreen` | `menu_item` | Dish detail, reviews, variation reorder (`!isSimple && variations.length > 1`) | `menu_item_variations` (`REORDER`) |
| `SoldOutBoardPage` | `sold_out_board` | Toggle item/variation availability today & reset all | `menu_items` / `menu_item_variations` (`UPDATE`) |
| `ComboListPage` / `ComboFormDialog` / `ComboReorderPage` | `combo_engine` | Value combo bundle CRUD & drag-reorder | `combos` (`CREATE`, `UPDATE`, `DELETE`, `REORDER`) |

---

## 1. Categories & Subcategories

- `GET /api/v1/menu/categories?search=&limit=500` (`menu:read` | `menu:write` | `sold_out:write`) — 45s Redis cache (`menu` namespace), smart prefix/fuzzy search.
- `POST /api/v1/menu/categories`, `PUT/PATCH/DELETE /api/v1/menu/categories/{category_id}`, `PUT /api/v1/menu/categories/reorder` (`menu:write`).
- `GET /api/v1/menu/subcategories?search=&category_hash_id=&limit=500` (`menu:read` | `menu:write` | `sold_out:write`) — supports smart search, category UUID filter, and 45s Redis cache.
- `POST /api/v1/menu/subcategories`, `PUT/PATCH/DELETE /api/v1/menu/subcategories/{subcategory_id}` (`menu:write`).
- `PUT /api/v1/menu/subcategories/reorder` (`menu:write`) — accepts `{ "subcategory_ids": ["<uuid>"], "category_hash_id": "<uuid>"? }`.

---

## 2. Menu Items & Variations (`menu_item`)

### Direct REST Endpoints
| Action | Method & Path | RBAC Permission | Key Parameters / Fields |
|---|---|---|---|
| List items | `GET /api/v1/menu/items` | `menu:read` \| `menu:write` \| `sold_out:write` | `?category_id=`, `?category_hash_id=`, `?subcategory_hash_id=`, `?uncategorized_only=true`, `?is_available=`, `?search=`, `?page=`, `?limit=1..500`. (`subcategory_hash_id` and `uncategorized_only=true` are mutually exclusive -> `422`.) |
| Create / Update item | `POST /api/v1/menu/items`, `GET/PUT/PATCH/DELETE /api/v1/menu/items/{item_id}` | `menu:write` (`GET`: read) | Drift v3 fields: `duration` (mins), `duration_seconds` (`0..=59`), `is_simple_variation`, `food_type` (1..50 chars), `quantity` (string or number -> `VARCHAR(50)`), `sort_order_index`. |
| Reorder items | `PUT /api/v1/menu/items/reorder` | `menu:write` | `{ "item_ids": ["<uuid>"], "category_hash_id": "<uuid>"?, "subcategory_hash_id": "<uuid>"?, "uncategorized_only": false }`. Must cover all live items in the selected scope. |
| List / Create variation | `GET/POST /api/v1/menu/items/{item_id}/variations` | `menu:read` / `menu:write` | Nullable `name` (simple default), string/number `quantity`, `duration`, `duration_seconds` (`0..=59`). |
| Update / Delete variation | `PUT/PATCH/DELETE /api/v1/menu/variations/{variation_id}` | `menu:write` | Re-syncs parent `is_simple_variation`. |
| Reorder variations | `PUT /api/v1/menu/items/{item_id}/variations/reorder` | `menu:write` | `{ "variation_ids": ["<uuid>"] }` scoped to `{item_id}`. |
| Reviews | `GET/POST /api/v1/menu/items/{item_id}/reviews`, `DELETE /api/v1/menu/reviews/{review_id}` | `POST`: `menu:write` \| `orders:write` \| `customers:write` | `rating` (`1..5`), `review_text`, optional `customer_hash_id`. |
| Link BOM recipe | `PUT /api/v1/menu/items/{item_id}/recipe` | `menu:write` | `{ "recipe_id", "variation_hash_id"?, "instructions", "prep_time_minutes" }`. |

### Example Request (`POST /api/v1/menu/items`)
```json
{
  "name": "Iced Matcha Latte",
  "description": null,
  "food_type": "Vegetarian",
  "duration": 3,
  "duration_seconds": 30,
  "cost_price": 65.00,
  "selling_price": 180.00,
  "quantity": "250",
  "purchase_unit": "ml",
  "is_simple_variation": true
}
```

---

## 3. Sold-Out Board (`sold_out_board`)

- `GET /api/v1/sold-out-board` (`menu:read` | `menu:write` | `sold_out:write`) -> `{ "items": ["<uuid>"], "variations": ["<uuid>"] }` of currently unavailable rows.
- `PATCH /api/v1/menu/items/{item_id}/availability` (`menu:write` | `sold_out:write`, granted to `chef` by default) -> `{ "is_today_available": false }`.
- `PATCH /api/v1/menu/items/{item_id}/variations/{variation_id}/availability` (`menu:write` | `sold_out:write`) -> `{ "is_today_available": false }`.
- `POST /api/v1/sold-out-board/reset-all` (`menu:write` | `sold_out:write`) -> marks all menu items and variations `is_today_available = true`.

---

## 4. Combos (`combo_engine`)

- `GET /api/v1/combos`, `GET /api/v1/combos/{combo_id}` (`menu:read` | `menu:write`).
- `POST /api/v1/combos`, `PUT/PATCH/DELETE /api/v1/combos/{combo_id}`, `PUT /api/v1/combos/reorder` (`menu:write`).

---

## 5. Offline Sync Contract

- `categories`, `subcategories`, `menu_items`, `menu_item_variations`, and `combos` all support `CREATE`, `UPDATE`, `DELETE`, and `REORDER` in `POST /api/v1/sync/batch-mutations` (`menu:write`, or `sold_out:write` for availability-only updates on `menu_items`/`menu_item_variations`).
- `MenuItemLocalDataSourceImpl` also checks `isNew` when creating/updating variations locally and maps to `CREATE` / `UPDATE` mutations; all menu writes invalidate the Redis `"menu"` cache generation.
