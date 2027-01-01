# 10 — RBAC Management & Team Activity Logs

**Flutter Packages:** `rbac_management`, `activity_tracking`  
**Backend Modules:** [`src/http/admin_users.rs`](../../src/http/admin_users.rs), [`src/http/admin_users/rbac.rs`](../../src/http/admin_users/rbac.rs), [`src/http/activity_logs.rs`](../../src/http/activity_logs.rs), [`src/database/seeders.rs`](../../src/database/seeders.rs)

---

## Screen Inventory

| Screen | Package | Purpose | Primary Backend Endpoints |
|---|---|---|---|
| `RbacManagementPage` | `rbac_management` | User login CRUD, role assignment, direct permission overrides, custom roles | `/api/v1/admin/users*`, `/api/v1/admin/roles*`, `/api/v1/admin/permissions` |
| `ActivityTimelinePage` | `activity_tracking` | Staff action timeline, attribution filters, delete/purge, sync mirror | `/api/v1/activity-logs*`, `/api/v1/sync/activity-logs/batch`, `user_activity_logs` sync |

---

## 1. Users, Roles & Permissions (`RbacManagementPage`)

### Hierarchy & Privilege Escalation Controls
- Caller must hold `users:manage` (`system:admin` / `owner` / `admin` / `superuser` bypasses via seeded role grants).
- **Target hierarchy guard:** Non-superusers cannot manage `superuser` or higher-tier accounts (`owner` > `admin` > `manager` > operational roles) and cannot grant roles or permissions they do not already hold.
- **Role/Permission schema mutations:** `POST / PATCH / DELETE /api/v1/admin/roles*`, `PUT /api/v1/admin/roles/{role_id}/permissions`, and `POST /api/v1/admin/permissions` strictly require the `superuser` role (`403 FORBIDDEN` otherwise).

### User Administration (`/api/v1/admin/users`)
| Action | Method & Path | Payload / Query | Notes |
|---|---|---|---|
| List users | `GET /api/v1/admin/users` | `?limit=50&cursor=<uuid>&include_inactive=true&search=<q>` | Cursor-paginated (`MAX_PAGE_SIZE = 100`). Returns `{ users, has_more, next_cursor }`. |
| Create user login | `POST /api/v1/admin/users` | `RegisterRequest` | Dispatches `auth::register` (`first_name`, `last_name`, `username`, `email`, `password`, `role_id` / `role_name`, etc.). |
| Update user profile | `PATCH /api/v1/admin/users/{user_hash_id}` | `UpdateUserRequest` | `{ first_name?, last_name?, username?, email?, phone_number?, iso_code?, gender? }`. |
| Deactivate user | `DELETE /api/v1/admin/users/{user_hash_id}` | — | Soft-deactivates login (`is_active = FALSE`). |
| Toggle active status | `PATCH /api/v1/admin/users/{user_hash_id}/status` | `{ "is_active": true }` | Enforces last-active-admin safeguard. |
| Replace user roles | `PUT /api/v1/admin/users/{user_hash_id}/roles` | `{ "role_ids": [4] }` | `1..=8` role IDs. |
| Get user permissions | `GET /api/v1/admin/users/{user_hash_id}/permissions` | — | Returns effective `permissions` + `direct_permissions`. |
| Replace direct permissions | `PUT /api/v1/admin/users/{user_hash_id}/permissions` | `{ "permission_ids": [1, 2] }` | Replaces direct per-user grants. |

### Roles & Permissions Catalogue (`/api/v1/admin/roles`, `/api/v1/admin/permissions`)
| Action | Method & Path | Guard |
|---|---|---|
| List assignable roles | `GET /api/v1/admin/roles` | `require_user_management` + filtered by caller tier & held permissions |
| Create / update / delete role | `POST /api/v1/admin/roles`, `PATCH` / `DELETE /api/v1/admin/roles/{role_id}` | `require_superuser` |
| Get role permissions | `GET /api/v1/admin/roles/{role_id}/permissions` | `require_user_management` + hierarchy check |
| Replace role permissions | `PUT /api/v1/admin/roles/{role_id}/permissions` | `require_superuser` (`permission_ids` max `100`) |
| List permissions | `GET /api/v1/admin/permissions` | `require_user_management` |
| Create permission | `POST /api/v1/admin/permissions` | `require_superuser` |

### Seeded Roles & Permissions ([`src/database/seeders.rs`](../../src/database/seeders.rs))
- **8 Seeded Roles:** `superuser`, `admin`, `owner`, `manager`, `waiter`, `cashier`, `chef`, `staff`.
- **33 Seeded Permissions:**
  `system:admin`, `users:manage`, `staff:manage`, `activity:read`, `activity:delete`, `menu:read`, `menu:write`, `sold_out:write`, `tables:read`, `tables:write`, `reservations:write`, `orders:read`, `orders:write`, `kitchen:read`, `kitchen:write`, `customers:read`, `customers:write`, `waitlist:write`, `checkout:calculate`, `invoices:read`, `invoices:write`, `inventory:read`, `inventory:write`, `reports:read`, `expenditure:write`, `settings:read`, `settings:write`, `integrations:read`, `notifications:read`, `ai:use`, `sync:read`, `sync:write`, `api_keys:manage`.

---

## 2. Activity Logs (`ActivityTimelinePage`)

[`ActivityRemoteDataSourceImpl`](../../../coozy_the_cafe/lib/packages/activity_tracking/data/datasources/activity_remote_data_source.dart) uses **direct HTTP** endpoints alongside offline batch sync:

### Tier Visibility & Purge Rules
- **Tier 1 (`ViewerVisibility::All`):** `owner`, `superuser`, `admin` — see all cafe activity including Tier 1 actors/targets.
- **Tier 2 (`ViewerVisibility::BelowOwner`):** `manager`, or users with `users:manage` or `activity:read` — see only rows where `actor_tier > 1` and `(target_tier IS NULL OR target_tier > 1)`.
- **Tier 3 (Waiter/Cashier/Chef/Staff without grant):** `403 FORBIDDEN`.
- **Delete / Purge (`can_delete_activity_logs`):** Restricted strictly to `owner`, `superuser`, or explicit `activity:delete` permission (`admin` and `manager` do not receive `activity:delete` by default).
- **Redaction:** `before_after` diffs redact sensitive field names matching `password`, `token`, `secret`, `api_key`, `apikey`, `pin`, `recovery_code`, or `private_key`.

| Action | Method & Path | Query / Request | Notes |
|---|---|---|---|
| Query timeline | `GET /api/v1/activity-logs` | `?user_hash_id=&username=&direction=&from_date=&to_date=&op_type=&module=&q=&limit=&offset=` | `direction`: `actor` \| `target` \| `all`; `op_type` normalized (`create`, `update`, `delete`, `void_refund`, `rbac`, `auth`). Returns `{ items, has_more, limit, offset, summary: { total_count } }`. |
| Ingest client logs | `POST /api/v1/activity-logs` | `{ "items": [IngestActivityLogItem] }` or single `IngestActivityLogItem` | Idempotent upsert (`201 Created`, `{ recorded_count }`). |
| Delete single entry | `DELETE /api/v1/activity-logs/{hash_id}` | — | Requires `owner`/`superuser`/`activity:delete`. |
| Purge range | `DELETE /api/v1/activity-logs` or `POST /api/v1/activity-logs/purge` | `{ before_day_key?, from_day_key?, to_day_key?, confirm_all? }` | Returns `{ deleted_count }`. |

### Sync Integration for Activity Logs
- **Chunk batch upload:** `POST /api/v1/sync/activity-logs/batch` (`ChunkBatchRequest` with `activityLogs` / `user_activity_logs` array).
- **Generic mutations:** `user_activity_logs` supports `CREATE` | `UPDATE` and `DELETE` (delete checks `can_delete_activity_logs`).
- **Incremental pull cursor isolation:** `GET /api/v1/sync/pull` uses separate cursor keys (`user_activity_logs` for Tier 1 vs `user_activity_logs_below_owner` for Tier 2) so owner events never leak or stall non-owner pull cursors.
