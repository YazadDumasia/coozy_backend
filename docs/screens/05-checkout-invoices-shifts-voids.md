# 05 — Checkout, Invoices, POS Shifts & Void/Refund Audit Log

**Flutter Packages:** `checkout`, `invoice_management`, `void_refund_log` (+ Backend-only POS Shifts)  
**Backend Modules:** [`src/http/financial.rs`](../../src/http/financial.rs), [`src/http/remaining.rs`](../../src/http/remaining.rs), [`src/http/shifts.rs`](../../src/http/shifts.rs), [`src/http/pos_config.rs`](../../src/http/pos_config.rs), [`src/http/sync.rs`](../../src/http/sync.rs)

---

## Screen Inventory

| Screen | Package | Primary Purpose | Backend Integration |
|---|---|---|---|
| `CheckoutScreen` (+ discount/tax/charge/payment dialogs) | `checkout` | Preview checkout totals, equal split-bill, settle single/multi-tender invoice | `POST /api/v1/checkout/calculate`, `POST /api/v1/checkout/split-bill/preview`, `POST /api/v1/invoices`, `GET /api/v1/settings/{taxes,discounts,extra-charges,payment-modes,payment-methods}` |
| `InvoiceListScreen` / `TodayInvoicesPage` | `invoice_management` | Cursor-paginated invoice feed & daily KPI summaries | `GET /api/v1/invoices`, `GET /api/v1/invoices/daily-summaries` |
| `InvoiceDetailScreen` / `InvoicePdfPreviewScreen` | `invoice_management` | Full invoice breakdown, tenders, PDF print preview | `GET /api/v1/invoices/{invoice_id}` |
| `EditInvoiceScreen` | `invoice_management` | Post-settlement edit / void audit workflow | `POST /api/v1/void-refund-logs` (Sync `invoices` `UPDATE`/`DELETE` intentionally returns item failure) |
| `VoidRefundLogPage` | `void_refund_log` | Filter & search item voids, order cancels, invoice voids/refunds | `GET /api/v1/void-refund-logs`, `POST /api/v1/void-refund-logs` |
| *Backend POS Shift Drawer* | *Backend API* | Open/close register shifts, record `cash_in`/`cash_out`/`drop`, compute cash variance | `GET/POST /api/v1/shifts*` |

---

## 1. Checkout & Invoicing (`checkout`, `invoice_management`)

### Direct REST Endpoints
| Action | Method & Path | RBAC Permission | Key Request / Response |
|---|---|---|---|
| Calculate preview | `POST /api/v1/checkout/calculate` | `checkout:calculate` \| `invoices:write` | Body: `{ order_hash_id, discount_amount?, tax_percentage?, tip_amount?, tip_percentage?, extra_charge_amount? }` -> `{ subtotal, discount_amount, tax_amount, tip_amount, extra_charge_amount, grand_total, due_amount }`. |
| Split bill preview | `POST /api/v1/checkout/split-bill/preview` | `checkout:calculate` \| `invoices:write` | Body: `{ order_hash_id, split_count (2..100) }` -> `{ grand_total, each_amount, remainder }`. |
| Finalize invoice | `POST /api/v1/invoices` | `invoices:write` | Accepts `X-Idempotency-Key`. Body: `{ order_hash_id, discount_amount?, tax_percentage?, tip_amount?, tip_percentage?, extra_charge_amount?, cash_received?, tenders: [{ payment_method_name, amount, transaction_reference? }] }`. Locks order, recomputes totals, accrues loyalty, closes seated waitlist entry. |
| List invoices feed | `GET /api/v1/invoices` | `invoices:read` \| `invoices:write` | `?limit=1..200`, `?max_day_key=DD-MM-YYYY`, `?cursor_created_at=`, `?cursor_id=`. |
| Daily summaries | `GET /api/v1/invoices/daily-summaries` | `invoices:read` \| `invoices:write` | Required `?day_keys=27-12-2026,26-12-2026` (`DD-MM-YYYY` UTC). |
| Get invoice | `GET /api/v1/invoices/{invoice_id}` | `invoices:read` \| `invoices:write` | Returns full `InvoiceData`. |

---

## 2. Void & Refund Audit Log (`void_refund_log`)

- `GET /api/v1/void-refund-logs?event_type=&search=&from=&to=&limit=50&offset=0` (`invoices:read` | `invoices:write`) — 45s Redis cache (`void_refund_logs` namespace); dates accept `DD-MM-YYYY` or `RFC3339`.
- `POST /api/v1/void-refund-logs` (`invoices:write`) — creates immutable ledger entry and reconciles order cancellation / BOM inventory restoration when cancelling orders.

```json
{
  "event_type": "refund",
  "reference_type": "invoice",
  "invoice_hash_id": "11111111-1111-4111-8111-111111111111",
  "amount_affected": "180.00",
  "reason_code": "QUALITY_ISSUE",
  "reason_label": "Drink spilled"
}
```

---

## 3. POS Cash Drawer Shifts (`/api/v1/shifts*`)

- **Read (`invoices:read` | `invoices:write` | `financial:write` | `settings:read` | `system:admin`):**
  - `GET /api/v1/shifts?status=open&mine_only=true&limit=50`
  - `GET /api/v1/shifts/current`
  - `GET /api/v1/shifts/{shift_id}`
- **Write (`invoices:write` | `financial:write` | `system:admin`):**
  - `POST /api/v1/shifts/open` (`{ opening_cash, notes? }`)
  - `POST /api/v1/shifts/{shift_id}/movements` (`{ movement_type: "cash_in" | "cash_out" | "drop", amount, reason }`)
  - `POST /api/v1/shifts/{shift_id}/close` (`{ closing_cash, notes? }`) — requires shift owner or `system:admin`/`users:manage`; computes `expected_cash` and `variance_amount`.

---

## 4. Offline Sync Contract (`invoices`, `void_refund_logs`)

- **Chunked Invoice Batch (`POST /api/v1/sync/invoices/batch`):**
  - Requires `sync:write` + `invoices:write`.
  - `CREATE`: idempotent via `idempotencyKey`, recomputes totals server-side.
  - `VOID` / `REFUND`: supported via `OfflineInvoiceMutationPayload` (requires `idempotencyKey`).
  - `UPDATE` / `DELETE` (dispatched by `InvoiceManagementRepositoryImpl` on local edit/delete): rejected as per-mutation item failures to protect tamper-proof financial ledgers; `SyncConflictCenter` treats `invoices` failures as non-discardable.
- **`void_refund_logs`:** Synced downward in `GET /api/v1/sync/snapshot` / `pull`; write operations from Flutter go via `POST /api/v1/void-refund-logs` or `invoices` `VOID`/`REFUND` mutations (there is no `void_refund_logs` generic write arm in `sync.rs`).
