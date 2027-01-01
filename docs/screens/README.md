# Coozy The Cafe — Screen-by-Screen Backend API & Sync Guide

This directory maps every Flutter module and screen in [`coozy_the_cafe`](../../../coozy_the_cafe/lib/packages) to its corresponding `coozy_backend` HTTP/WebSocket/SSE/MCP endpoints, offline sync contracts, RBAC requirements, and real request/response payloads.

> **Authoritative Contracts:** Machine-readable schemas live in [`../openapi.json`](../openapi.json) (served at `/swagger-ui` and `GET /api/v1/openapi.json` when `enable_docs = true`) and runnable examples live in [`../coozy_backend.postman_collection.json`](../coozy_backend.postman_collection.json).

---

## Global Transport & Envelope Rules

### Required Headers
| Header | Where Required | Notes |
|---|---|---|
| `X-Transaction-ID` | All endpoints except `/healthz`, `/readyz`, `/swagger-ui*`, and optional on `/api/v1/mcp` | Must be a UUIDv4; echoed in every response header and body. |
| `Authorization` | All protected routes | `Bearer <JWT>` (15m TTL). `/api/v1/mcp` also accepts `x-api-key`. |
| `X-Idempotency-Key` | Optional on `POST /api/v1/orders`, `POST /api/v1/integrations/orders`, `POST /api/v1/invoices` | UUIDv4 key stored with SHA-256 request hash to prevent duplicate writes. |
| `x-api-key` | `/api/v1/integrations/*` and optionally `/api/v1/mcp` | Scoped integration key (`coozy_<public_id>.<secret>`). |

### Standard Success Envelope (`2xx`)
```json
{
  "success": true,
  "transaction_id": "123e4567-e89b-42d3-a456-426614174000",
  "timestamp": "2027-01-01T12:00:00Z",
  "message": "Resource retrieved successfully.",
  "data": {}
}
```

### Standard Error Envelope (`4xx` / `5xx`)
Defined in [`src/error.rs`](../../src/error.rs):
```json
{
  "success": false,
  "transaction_id": "123e4567-e89b-42d3-a456-426614174000",
  "timestamp": "2027-01-01T12:00:00Z",
  "error": {
    "code": "VALIDATION_FAILED",
    "message": "Request validation failed.",
    "field_errors": [
      { "field": "name", "reason": "length validation failed" }
    ]
  }
}
```

---

## Screen & Module Index (All 34 Flutter Packages + Backend Ops)

| Guide | Flutter Package(s) | Screens Covered | Primary Backend Integration |
|---|---|---|---|
| [01 — Auth & Home](./01-auth-and-home.md) | `auth`, `home_page` | `LoginPage`, `SignUpPage`, `SplashPage`, `ForgotPasswordPage`, `ResetPasswordPage`, `OtpVerificationPage`, `ChangePasswordPage`, `LoginViaPhoneNumberPage`, `HomeScreen`, `HomeTab`, `HomeScreenDrawer`, `TodayInvoicesPage` | REST `/api/v1/auth/*`, `/api/v1/auth/mfa/*`, `/api/v1/invoices/daily-summaries`, `/api/v1/notifications/*` (incl. `/stream` SSE), `/api/v1/reports/business-overview` |
| [02 — Tables, Waitlist & Reservations](./02-tables-waitlist-reservations.md) | `table_management`, `walk_in_waitlist`, `reservation` | `TableScreen`, `TablePickerScreen`, `NewTableInfoDialog`, `TableUpdateDialog`, `TableQrDialog`, `TableQrScannerScreen`, `WalkInWaitlistPage`, `SeatGuestTableDialog`, `MainReservationScreen`, `AddEditReservationScreen`, `ReservationDetailScreen` | REST `/api/v1/tables*`, `/api/v1/waitlist*`, `/api/v1/reservations*` + Sync (`table_info`, `waitlist`, `reservations`) |
| [03 — Menu, Combos & Sold-Out](./03-menu-combos-sold-out.md) | `menu_category`, `menu_subcategory`, `menu_item`, `sold_out_board`, `combo_engine` | `MenuCategoryFullListScreen`, `AddNewMenuCategoryScreen`, `EditMenuCategoryScreen`, `MenuSubcategoryFullListScreen`, `AddNewMenuSubcategoryScreen`, `MenuSubcategoryUpdateDialog`, `MenuItemListScreen`, `MenuItemDetailScreen`, `AddEditMenuItemScreen`, `SoldOutBoardPage`, `ComboListPage`, `ComboFormDialog`, `ComboReorderPage` | REST `/api/v1/menu/*`, `/api/v1/sold-out-board*`, `/api/v1/combos*` + Sync (`categories`, `subcategories`, `menu_items`, `menu_item_variations`, `combos`) |
| [04 — Orders & Kitchen (KDS)](./04-orders-and-kitchen.md) | `waiter_order_placement`, `order_management`, `kitchen_management` | `WaiterOrderPlacementScreen`, `MenuItemPickerScreen`, `MenuItemSearchScreen`, `OrderListScreen`, `OrderInfoScreen`, `DeleteOrderDialog`, `KitchenPage` | REST `/api/v1/orders*`, `/api/v1/kitchen/*`, `/api/v1/search/suggestions`, WS `/api/v1/ws/kitchen` (`POST /ticket`) + Sync (`/api/v1/sync/orders/batch`) |
| [05 — Checkout, Invoices, Shifts & Voids](./05-checkout-invoices-shifts-voids.md) | `checkout`, `invoice_management`, `void_refund_log` | `CheckoutScreen`, `InvoiceListScreen`, `InvoiceDetailScreen`, `InvoicePdfPreviewScreen`, `EditInvoiceScreen`, `VoidRefundLogPage`, + Backend POS Shifts | REST `/api/v1/checkout/*`, `/api/v1/invoices*`, `/api/v1/void-refund-logs`, `/api/v1/shifts*` + Sync (`/api/v1/sync/invoices/batch`) |
| [06 — Customers & Loyalty](./06-customers-and-loyalty.md) | `customer` | `CustomerListScreen` | REST `/api/v1/customers*`, `/api/v1/loyalty/leaderboard`, `/api/v1/search/suggestions` + Sync (`customers`) |
| [07 — Inventory, Purchases, Waste & Recipes](./07-inventory-purchases-waste-recipes.md) | `inventory`, `inventory_intelligence`, `waste_and_shelf`, `purchase`, `recipes` | `InventoryListScreen`, `AddEditInventoryScreen`, `InventoryPickerPage`, `StockAlertsPage`, `ThresholdConfigDialog`, `ReorderSummaryDialog`, `WasteAndShelfCountPage`, `PurchaseListScreen`, `AddPurchaseScreen`, `RecipesListScreen`, `RecipesBookmarkListScreen`, `RecipesInfoScreen`, `AddEditRecipeScreen` | REST `/api/v1/inventory*`, `/api/v1/purchases*`, `/api/v1/recipes*` + Sync (`inventory` generic; see sync matrix notes) |
| [08 — Staff & Expenditures](./08-staff-and-expenditures.md) | `staff_management`, `expenditure` | `StaffManagementScreen`, `EmployeeSubScreen`, `AttendanceSubScreen`, `LeaveSubScreen`, `StaffReportSubScreen`, `CashFlowScreen`, `CategorySelectionScreen`, `AddCustomCategoryDialog` | REST `/api/v1/staff/*`, `/api/v1/attendance*`, `/api/v1/expenditures*` + Sync (`employees`, `expenditures`) |
| [09 — BI Reports & Drill-Downs](./09-reports-and-drilldowns.md) | `reports` | `ReportsMainPage`, `ReportDetailPage` (22 BI dimensions + 9 bounded ledger drill-downs) | REST `/api/v1/reports/{report_name}`, `/api/v1/reports/drill-down/{drill_down_name}` |
| [10 — RBAC & Activity Logs](./10-rbac-and-activity-logs.md) | `rbac_management`, `activity_tracking` | `RbacManagementPage`, `ActivityTimelinePage` | REST `/api/v1/admin/{users,roles,permissions}*`, `/api/v1/activity-logs*` + Sync (`/api/v1/sync/activity-logs/batch`, `user_activity_logs`) |
| [11 — Settings, Sync, AI MCP & Admin](./11-settings-sync-ai-and-admin.md) | `settings`, `business_profile`, `synchronise`, `ai_assistant` | `SettingsScreen`, `BusinessProfileScreen`, `CurrencyExchangeScreen`, `DeveloperScreen`, `BackendMcpConfigDialog`, `SyncDashboardPage`, `AiAssistantPage`, + Backend Admin Ops | REST `/api/v1/settings/*`, `/api/v1/sync/*`, MCP `/api/v1/mcp` (8 tools), `/api/v1/admin/{api-keys,webhooks,outbox,audit-events,failure-logs}`, `/api/v1/integrations/*` |

> **Infrastructure-Only Flutter Packages (No UI Screens):** `core` (shared network/config/router), `database` (local Drift SQLite + DAOs + SyncQueue), and `shared` (`ErrorPage`, `LoadingPage`, `NoInternetPage`, `UnauthorizedPage`, widgets).
