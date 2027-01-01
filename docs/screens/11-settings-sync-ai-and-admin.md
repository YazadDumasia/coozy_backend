# 11 — Settings, Offline Sync, AI Assistant (MCP) & Backend Operations

**Flutter Packages:** `settings`, `business_profile`, `synchronise`, `ai_assistant` + Backend Integration/Admin APIs  
**Backend Modules:** [`src/http/pos_config.rs`](../../src/http/pos_config.rs), [`src/http/remaining.rs`](../../src/http/remaining.rs), [`src/http/sync.rs`](../../src/http/sync.rs), [`src/http/mcp.rs`](../../src/http/mcp.rs), [`src/http/api_keys.rs`](../../src/http/api_keys.rs), [`src/http/outbox_admin.rs`](../../src/http/outbox_admin.rs), [`src/http.rs`](../../src/http.rs)

---

## Screen Inventory

| Screen | Package | Purpose | Primary Backend Endpoints |
|---|---|---|---|
| `SettingsScreen` / `CurrencyExchangeScreen` / `DeveloperScreen` | `settings` | User POS preferences, tax/discount/charge/payment config, app flags | `/api/v1/settings/profile`, `/api/v1/settings/{taxes,discounts,extra-charges,payment-modes,payment-methods,app}*` |
| `BusinessProfileScreen` | `business_profile` | Cafe legal identity, GST/FSSAI numbers, invoice branding | `GET` / `PUT /api/v1/settings/business-profile` |
| `SyncDashboardPage` | `synchronise` | Full snapshot, delta pull, offline mutation batches, conflict resolution | `/api/v1/sync/{snapshot,pull,batch-mutations,push,conflicts,orders/batch,invoices/batch,activity-logs/batch}` |
| `AiAssistantPage` / `BackendMcpConfigDialog` | `ai_assistant`, `settings` | Read-only AI operations copilot via remote MCP JSON-RPC | `POST` / `GET` / `DELETE /api/v1/mcp` (Streamable HTTP MCP, 8 tools) |
| Backend Ops (Admin / Integrations) | *(API / Webhook / Monitoring)* | External API keys, HMAC webhooks, POS integrations, outbox replay, health | `/api/v1/admin/*`, `/api/v1/integrations/*`, `/healthz`, `/readyz`, `/metrics`, `/swagger-ui` |

---

## 1. Settings & Business Profile (`settings`, `business_profile`)

### User POS Preferences (`GET` / `PUT /api/v1/settings/profile`)
- `GET` (any authenticated user) returns, and `PUT` (`settings:write`, `{ setting_key, setting_value }`) updates, the 15 supported keys in `user_profiles`:
  - **Strings:** `preferred_language`, `theme_mode`, `primary_currency`, `secondary_currency` (max 50), `bio` (max 1000), `avatar_url` (max 500, `https://` required)
  - **Booleans:** `enable_secondary_currency`, `auto_print_kitchen_slip`, `auto_print_customer_receipt`, `enable_detailed_item_remarks`, `enable_qr_scanner_order_placement`, `enable_checkout_tip`, `enable_multi_tender_payment`, `enable_split_bill`, `navigate_to_menu_on_waitlist_seat`

### Business Profile (`GET` / `PUT /api/v1/settings/business-profile`)
- `GET` requires `settings:read` | `settings:write`; `PUT` requires `settings:write` (`{ setting_key, setting_value }`).
- **Supported 8 keys:** `cafe_name`, `address_line1`, `city`, `state`, `pincode`, `phone`, `gst_number`, `fssai_license`.

### POS Pricing & App Configuration ([`src/http/pos_config.rs`](../../src/http/pos_config.rs))
- **Read access:** `settings:read` | `settings:write` (plus `checkout:calculate` | `invoices:read` | `invoices:write` on `/taxes`, `/discounts`, `/extra-charges`, `/payment-modes`, `/payment-methods`; `public_only=true` filter supported on `GET /api/v1/settings/app`).
- **Write access:** `settings:write` (all `DELETE` routes disable `is_enabled = FALSE` except `/api/v1/settings/app/{setting_key}`, which deletes the key).

| Resource | List / Create | Update / Disable | Query Params |
|---|---|---|---|
| Taxes | `GET` / `POST /api/v1/settings/taxes` | `PUT` / `PATCH` / `DELETE /api/v1/settings/taxes/{tax_id}` | `?include_disabled=true` |
| Discounts | `GET` / `POST /api/v1/settings/discounts` | `PUT` / `PATCH` / `DELETE /api/v1/settings/discounts/{discount_id}` | `?include_disabled=true` |
| Extra charges | `GET` / `POST /api/v1/settings/extra-charges` | `PUT` / `PATCH` / `DELETE /api/v1/settings/extra-charges/{charge_id}` | `?include_disabled=true` |
| Payment modes | `GET` / `POST /api/v1/settings/payment-modes` | `PUT` / `PATCH` / `DELETE /api/v1/settings/payment-modes/{mode_id}` | `?include_disabled=true` |
| Payment methods | `GET` / `POST /api/v1/settings/payment-methods` | `PUT` / `PATCH` / `DELETE /api/v1/settings/payment-methods/{method_id}` | `?include_disabled=true` |
| App settings | `GET` / `PUT /api/v1/settings/app` | `DELETE /api/v1/settings/app/{setting_key}` | `?public_only=true` |

---

## 2. Offline-First Sync Engine (`SyncDashboardPage`, `SyncRemoteDataSourceImpl`)

All sync endpoints require `sync:read` or `sync:write` (or domain write permission checked per entity during mutation apply).

| Endpoint | Purpose | Request / Query Contract |
|---|---|---|
| `GET /api/v1/sync/snapshot` | Full bootstrap export of all **33 entity arrays** + `counts`, `version`, `snapshotVersion`, `truncated`, `server_time` | No query params; filtered per caller RBAC permissions (`user_activity_logs` filtered by actor tier). |
| `GET /api/v1/sync/pull` | Incremental delta + tombstones across **32 `PULL_ENTITY_SPECS`** + visibility-isolated `user_activity_logs` | `DeviceQuery`: `deviceId`/`device_id`, `entityType`/`entity_type`, `entityTypes`/`entity_types`, `cursor`/`since`, `cursorId`/`cursor_id`, `limit` (`1..500`, default `200`). |
| `POST /api/v1/sync/batch-mutations` | Synchronous batch apply (`1..50` mutations, idempotent via `mutation_id` + `batch_id`) | `BatchMutationsRequest { deviceId, batchId, clientTimestamp, mutations }` (`camelCase` or `snake_case`). |
| `POST /api/v1/sync/orders/batch` | Chunked order sync (`ChunkBatchRequest`) | `orders` array (`totalChunks`, `chunkIndex`, `batchSize`, `isLastBatch`, `batchSessionId`). |
| `POST /api/v1/sync/invoices/batch` | Chunked invoice sync (`ChunkBatchRequest`) | `invoices` array (`CREATE`, `UPDATE`, `VOID`, `REFUND`). |
| `POST /api/v1/sync/activity-logs/batch` | Chunked activity log upload (`ChunkBatchRequest`) | `activityLogs` / `user_activity_logs` array. |
| `POST /api/v1/sync/push` | Async queue ingestion + immediate drain | `{ deviceId, mutations: [{ entityType, operation, recordHashId?, payload }] }` (`202 Accepted`). |
| `GET /api/v1/sync/conflicts` | Inspect optimistic version conflicts (`updated_at` stale write) | `?state=&limit=` |
| `POST /api/v1/sync/conflicts/{conflict_id}/resolve` | Resolve queued conflict | `{ "resolution": "client_wins" \| "server_wins" }` |

### Complete `sync.rs` Support Matrix
- **Snapshot (33 arrays):** `table_info`, `categories`, `subcategories`, `menu_items`, `menu_item_variations`, `customers`, `inventory`, `orders`, `order_items`, `invoices`, `invoice_items`, `payment_methods`, `payment_modes`, `waitlist`, `reservations`, `employees`, `attendance`, `leaves`, `expenditure_categories`, `expenditures`, `recipes`, `menu_recipes`, `combos`, `combo_items`, `taxes`, `discounts`, `extra_charges`, `stock_thresholds`, `stock_alerts`, `customer_loyalty`, `business_profiles`, `app_settings`, `user_activity_logs`.
- **Generic Mutation Write Arms (16 entities in `apply_generic_mutation_inner`):**
  - Supports `CREATE`/`UPDATE`/`DELETE` + `REORDER`: `categories`, `subcategories`, `menu_items`, `menu_item_variations`, `table_info`, `combos`
  - Supports `CREATE`/`UPDATE`/`DELETE`: `customers`, `inventory`, `waitlist`, `reservations`, `taxes`, `payment_modes`, `employees`, `expenditures`, `user_activity_logs`
  - Supports `CREATE`/`UPDATE` only: `app_settings`
- **No generic mutation write arm (snapshot/pull + REST only):** `attendance`, `leaves`, `expenditure_categories`, `inventory_stock_adjustments`, `purchases`, `recipes`, `menu_recipes`, `combo_items`, `discounts`, `extra_charges`, `payment_methods`, `stock_thresholds`, `stock_alerts`, `customer_loyalty`, `business_profiles`, `order_items`. (`orders`, `invoices`, and `user_activity_logs` also have dedicated `/sync/*/batch` chunk endpoints.)

---

## 3. AI Assistant MCP Endpoint (`AiAssistantPage`, `McpBackendDataSource`)

- **Transport:** Streamable HTTP (`GET`, `POST`, `DELETE /api/v1/mcp` via `rmcp`). Supports headerless `X-Transaction-ID` mode for standard MCP clients.
- **Auth:** `Authorization: Bearer <JWT>` OR `x-api-key: coozy_<public_id>.<secret>`. Every tool verifies fine-grained RBAC permissions inside an `8s` `REPEATABLE READ READ ONLY` transaction (`McpReadTx`).

| MCP Tool Name | Required Permission(s) | Key Parameters |
|---|---|---|
| `get_global_business_overview` | `reports:read` | `today_start?`, `today_end?`, `yesterday_start?`, `yesterday_end?` |
| `query_global_report` | `reports:read` | `report_name`, `from?`, `to?`, `format?`, `limit?`, `forecast_days?` |
| `search_global_records` | Checked per resolved `scope` | `query`, `scope?`, `limit?` |
| `get_global_inventory_status` | `inventory:read` \| `inventory:write` | `query?`, `only_low_stock?`, `limit?` |
| `get_global_customer_loyalty` | `customers:read` \| `customers:write` | `query?`, `customer_hash_id?`, `limit?` |
| `get_global_orders_and_invoices` | `orders:read` or `invoices:read` (gated per sub-query) | `query?`, `status?`, `only_open_orders?`, `limit?` |
| `get_global_sync_status` | `sync:read` \| `sync:write` | `device_id?`, `entity_types?` |
| `pull_sync_delta` | `sync:read` (plus per-entity RBAC filtering) | `entity_types?`, `since_cursor?`, `cursor_id?`, `device_id?`, `limit?` |

---

## 4. Backend Operations, Integrations, Webhooks & Observability

### API Keys, Webhooks & External POS Integrations ([`src/http/api_keys.rs`](../../src/http/api_keys.rs))
- **API Key Management (`api_keys:manage` / `system:admin` / `owner` / `admin` / `superuser`):**
  - `GET` / `POST /api/v1/admin/api-keys`, `POST /api/v1/admin/api-keys/{key_id}/rotate`, `DELETE /api/v1/admin/api-keys/{key_id}`
- **Webhook Subscriptions (`api_keys:manage` / `system:admin` / `owner` / `admin` / `superuser`):**
  - `GET` / `POST /api/v1/admin/webhooks`, `PATCH` / `DELETE /api/v1/admin/webhooks/{webhook_id}`, `POST .../rotate-secret`, `GET .../deliveries`, `POST .../test` (HMAC-SHA256 signed background delivery).
- **External Integrations (`x-api-key` middleware):**
  - `GET /api/v1/integrations/ping` (`integrations:read`)
  - `GET /api/v1/integrations/menu` (`menu:read`)
  - `GET` / `POST /api/v1/integrations/orders` (`orders:read` / `orders:write`, supports `X-Idempotency-Key`)
  - `GET /api/v1/integrations/inventory` (`inventory:read`)

### Admin Outbox Replay, Audit Logs & Probes ([`src/http/outbox_admin.rs`](../../src/http/outbox_admin.rs), [`src/http/pos_config.rs`](../../src/http/pos_config.rs), [`src/http.rs`](../../src/http.rs))
- **Outbox DLQ Replay (`superuser` / `owner` / `admin` only):**
  - `GET /api/v1/admin/outbox/failed?limit=50`
  - `POST /api/v1/admin/outbox/{event_id}/replay`
  - `POST /api/v1/admin/outbox/replay-failed` (`{ "limit"?: 100 }`)
- **Admin Audit & Failure Inspection (`system:admin` | `users:manage` | `owner` | `admin` | `superuser`):**
  - `GET /api/v1/admin/audit-events?event_type=&resource_type=&from=&to=&limit=`
  - `GET /api/v1/admin/failure-logs?status_code=&failure_class=&from=&to=&limit=`
- **Probes, Metrics & Swagger Docs:**
  - `GET /healthz`, `GET /readyz`, `GET /metrics` (Prometheus text), `GET /api/v1/openapi.json` (authenticated unless docs mode), `GET /swagger-ui` (when `enable_docs = true`).
