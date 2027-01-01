# 02 — Tables, Walk-In Waitlist & Reservations

**Flutter Packages:** `table_management`, `walk_in_waitlist`, `reservation`  
**Backend Modules:** [`src/http/tables.rs`](../../src/http/tables.rs), [`src/http/waitlist.rs`](../../src/http/waitlist.rs), [`src/http/customers.rs`](../../src/http/customers.rs), [`src/http/sync.rs`](../../src/http/sync.rs)

---

## Screen Inventory

| Screen | Package | Primary Purpose | Sync Entity |
|---|---|---|---|
| `TableScreen` | `table_management` | Floor table grid, create/edit/delete, drag-and-drop reorder | `table_info` (`CREATE`, `UPDATE`, `DELETE`, `REORDER`) |
| `TablePickerScreen` | `table_management` | Select table for order/reservation/waitlist | `table_info` (read) |
| `NewTableInfoDialog` / `TableUpdateDialog` | `table_management` | Create or edit table number, label, color, chairs | `table_info` |
| `TableQrDialog` / `TableQrScannerScreen` | `table_management` | Generate/scan table QR identifier | Local/QR payload |
| `WalkInWaitlistPage` / `SeatGuestTableDialog` | `walk_in_waitlist` | 6-state walk-in guest queue & quick table seating | `walk_in_waitlist` -> normalized to `waitlist` |
| `MainReservationScreen` / `AddEditReservationScreen` / `ReservationDetailScreen` | `reservation` | View, create, edit, confirm, seat, cancel reservations | `reservations` (`CREATE`, `UPDATE`, `DELETE`) |

---

## 1. Table Management (`table_management`)

### Direct REST Endpoints
| Action | Method & Path | RBAC Permission | Notes |
|---|---|---|---|
| List tables | `GET /api/v1/tables?active=true` | `tables:read` or `tables:write` | Optional `?active=true\|false` filters `is_active`. Ordered by `sort_order_index ASC, table_no ASC`. Returns `TableData` fields (does not compute live occupancy status on this route; floor occupancy is derived client-side or via orders/waitlist). |
| Create table | `POST /api/v1/tables` | `tables:write` | Auto-normalizes `sort_order_index` if `position` omitted. |
| Update table | `PUT /api/v1/tables/{table_id}` | `tables:write` | Partial `COALESCE` update (`table_label`, `table_no`, `color_value`, `nos_of_chairs`, `position`, `is_active`). |
| Disable table | `DELETE /api/v1/tables/{table_id}` | `tables:write` | Sets `is_active = false` and compacts `sort_order_index`. |
| Reorder tables | `PUT /api/v1/tables/reorder` | `tables:write` | `{ "table_ids": ["<uuid>", ...] }` (`1..500`, unique). |

### Example Request (`POST /api/v1/tables`)
```json
{
  "table_no": "T1",
  "table_label": "Window Booth",
  "color_value": "#4CAF50",
  "nos_of_chairs": 4
}
```

### Offline Sync Contract (`table_info`)
- `TableLocalDataSourceImpl` dispatches `entityType: "table_info"` with `CREATE`, `UPDATE`, `DELETE`, `REORDER`.
- `REORDER` payload accepted by `sync.rs`: `{ "items": [{ "hashId": "<uuid>", "sortOrderIndex": 0 }, ...] }`.

---

## 2. Walk-In Waitlist (`walk_in_waitlist`)

### Direct REST Endpoints
| Action | Method & Path | RBAC Permission | Notes |
|---|---|---|---|
| List waitlist | `GET /api/v1/waitlist` | `waitlist:write` or `tables:read` | Ordered by `joined_at ASC` (limit 500). |
| Add party | `POST /api/v1/waitlist` | `waitlist:write` | `seating_preference`: `any`, `indoor`, `outdoor`, `window`, `quiet`. |
| Edit party | `PUT /api/v1/waitlist/{waitlist_id}` | `waitlist:write` | Updates guest details/preferences. |
| Seat party | `PATCH /api/v1/waitlist/{waitlist_id}/seat` | `waitlist:write` | `{ "table_hash_id": "<uuid>" }` -> sets `status = "seated"` & `seated_at`. |
| Change status | `PATCH /api/v1/waitlist/{waitlist_id}/status` | `waitlist:write` | `status`: `waiting`, `notified`, `seated`, `completed`, `cancelled`, `no_show`. |
| Clear history | `DELETE /api/v1/waitlist/history` | `waitlist:write` | Deletes `completed`, `cancelled`, and `no_show` records. |

### Offline Sync Contract (`walk_in_waitlist` / `waitlist`)
- Flutter dispatches `SyncEntityType.walkInWaitlist.key` (`"walk_in_waitlist"`).
- `sync.rs` normalizes `"walk_in_waitlist"` / `"walkInWaitlist"` -> `"waitlist"` and accepts `CREATE`, `UPDATE`, `DELETE` (`waitlist:write`).

---

## 3. Reservations (`reservation`)

### Direct REST Endpoints
| Action | Method & Path | RBAC Permission | Notes |
|---|---|---|---|
| List reservations | `GET /api/v1/reservations` | `tables:read`, `tables:write`, or `reservations:write` | Returns `ReservationData` with `status_name`. |
| Create reservation | `POST /api/v1/reservations` | `tables:write` or `reservations:write` (Waiter default) | Enforces double-booking guard on `(table_id, reservation_date_time)`. |
| Update reservation | `PUT/PATCH /api/v1/reservations/{reservation_id}` | `tables:write` or `reservations:write` | Re-runs double-booking conflict check. |
| Update status | `PATCH /api/v1/reservations/{reservation_id}/status` | `tables:write` or `reservations:write` | `status`: `0=Pending`, `1=Confirmed`, `2=Seated`, `3=Completed`, `4=Cancelled`. |
| Cancel reservation | `DELETE /api/v1/reservations/{reservation_id}` | `tables:write` or `reservations:write` | Cancels/deletes reservation. |

### Offline Sync Contract (`reservations`)
- `ReservationLocalDataSourceImpl` dispatches `entityType: "reservations"` with `CREATE`, `UPDATE`, `DELETE`.
- `sync.rs` checks `tables:write` OR `reservations:write`.
