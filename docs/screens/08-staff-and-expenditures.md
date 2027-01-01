# 08 — Staff Management, Attendance, Leaves & Expenditures

**Flutter Packages:** `staff_management`, `expenditure`  
**Backend Modules:** [`src/http/operations.rs`](../../src/http/operations.rs), [`src/http/remaining.rs`](../../src/http/remaining.rs), [`src/http/sync.rs`](../../src/http/sync.rs)

---

## Screen Inventory

| Screen | Package | Purpose | Sync Support Status |
|---|---|---|---|
| `StaffManagementScreen` / `EmployeeSubScreen` | `staff_management` | Employee roster create/edit/delete | `employees` (`CREATE`, `UPDATE`, `DELETE`) supported in `sync.rs` |
| `AttendanceSubScreen` | `staff_management` | Daily clock-in / clock-out & attendance logs | `attendance` synced downward via `snapshot`/`pull` only (clock in/out via REST) |
| `LeaveSubScreen` | `staff_management` | Leave requests & approval status updates | `leaves` synced downward via `snapshot`/`pull` only (create/approve via REST) |
| `StaffReportSubScreen` | `staff_management` | Attendance summary & salary analytics | Uses `GET /api/v1/reports/staff-attendance` and `GET /api/v1/reports/drill-down/staff-shift` |
| `CashFlowScreen` | `expenditure` | Operational income/expense ledger | `expenditures` (`CREATE`, `UPDATE`, `DELETE`) supported in `sync.rs` |
| `CategorySelectionScreen` / `AddCustomCategoryDialog` | `expenditure` | Custom expenditure category CRUD | `expenditure_categories` synced downward via `snapshot`/`pull` only — generic sync `CREATE`/`DELETE` is **not** handled in `sync.rs` (use REST) |

---

## 1. Staff Roster (`EmployeeSubScreen`)

All employee, attendance, and leave endpoints require `staff:manage`.

| Action | Method & Path | Request Schema | Notes |
|---|---|---|---|
| List employees | `GET /api/v1/staff/employees` | — | Returns cafe staff list. |
| Create employee | `POST /api/v1/staff/employees` | `EmployeeRequest` | `201 Created` `{ "hash_id" }`. Note: `POST` is mounted in `remaining.rs`; `GET`/`PUT`/`PATCH`/`DELETE` in `operations.rs`. |
| Get employee | `GET /api/v1/staff/employees/{employee_id}` | — | Single employee record. |
| Update employee | `PUT` / `PATCH /api/v1/staff/employees/{employee_id}` | `EmployeeUpdateRequest` | Adds optional `leaving_date` (`YYYY-MM-DD`). |
| Delete employee | `DELETE /api/v1/staff/employees/{employee_id}` | — | Soft-deletes (`is_deleted = TRUE`). |

**`POST /api/v1/staff/employees` Payload:**
```json
{
  "name": "Rohan Sharma",
  "phone_number": "9876543210",
  "iso_code": "+91",
  "position": "Head Barista",
  "joining_date": "2026-01-15",
  "email": "rohan@coozy.local",
  "salary": "28000.00"
}
```

---

## 2. Attendance & Leaves (`AttendanceSubScreen`, `LeaveSubScreen`)

| Action | Method & Path | Request / Query | Notes |
|---|---|---|---|
| List attendance | `GET /api/v1/attendance` | `?employee_hash_id=<uuid>&limit=<i64>` | Daily attendance records with work duration. |
| Check in | `POST /api/v1/attendance/check-in` | `{ "employee_hash_id": "<uuid>" }` | Marks employee checked in. |
| Check out | `POST /api/v1/attendance/check-out` | `{ "employee_hash_id": "<uuid>" }` | Records `check_out` and returns duration fields. |
| List leaves | `GET /api/v1/staff/leaves` | — | Cafe leave requests. |
| Create leave | `POST /api/v1/staff/leaves` | `LeaveRequest` | `{ employee_hash_id, start_date, end_date, reason? }` (`201 Created`). |
| Approve / reject leave | `PATCH /api/v1/staff/leaves/{leave_id}/status` | `{ "status": 1 }` | `leave_id` is numeric `i64`. Mounted in `remaining.rs`. |

---

## 3. Expenditures & Categories (`CashFlowScreen`, `CategorySelectionScreen`, `AddCustomCategoryDialog`)

All expenditure endpoints accept **either** `staff:manage` or `expenditure:write`.

| Action | Method & Path | Payload | Notes |
|---|---|---|---|
| List categories | `GET /api/v1/expenditures/categories` | — | Includes seeded + custom categories. |
| Create category | `POST /api/v1/expenditures/categories` | `ExpenditureCategoryRequest` | `{ name, type_name, icon_code_point?, icon_font_family?, color_hex?, is_enabled? }` (`201 Created` `{ "hash_id" }`). |
| Update / disable category | `PUT` / `PATCH` / `DELETE /api/v1/expenditures/categories/{category_id}` | `ExpenditureCategoryRequest` | `DELETE` disables (`is_enabled = FALSE`). |
| List expenditures | `GET /api/v1/expenditures` | — | Expense & other-income vouchers. |
| Create expenditure | `POST /api/v1/expenditures` | `ExpenditureRequest` | `{ type_name, category_hash_id?, category_name, amount, party_name?, date, payment_method?, notes? }` (`201 Created` `{ "hash_id" }`). |
| Get / update / delete expenditure | `GET` / `PUT` / `PATCH` / `DELETE /api/v1/expenditures/{expenditure_id}` | `ExpenditureRequest` | `DELETE` soft-deletes (`is_deleted = TRUE`). |

---

## 4. Offline Sync Contract

- **`employees` (`CREATE`, `UPDATE`, `DELETE`)** and **`expenditures` (`CREATE`, `UPDATE`, `DELETE`)** are supported by `apply_generic_mutation_inner` in `sync.rs` (requiring `staff:manage` for `employees`, and `staff:manage` or `expenditure:write` for `expenditures`).
- **`expenditure_categories` Caveat:** Flutter (`expenditure_local_data_source.dart`) dispatches `SyncEntityType.expenditureCategories` (`create`, `delete`), which currently has no write arm in `apply_generic_mutation_inner`; use `POST/PUT/PATCH/DELETE /api/v1/expenditures/categories*` for category writes.
- **`attendance` & `leaves`:** Included in `snapshot` and `pull` only (all writes go through `/api/v1/attendance/*` and `/api/v1/staff/leaves*`).
