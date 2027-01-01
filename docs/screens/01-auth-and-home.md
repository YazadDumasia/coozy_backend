# 01 — Authentication, MFA, Home & Notifications

**Flutter Packages:** `auth`, `home_page`  
**Backend Modules:** [`src/http/auth.rs`](../../src/http/auth.rs), [`src/http/mfa.rs`](../../src/http/mfa.rs), [`src/http/notifications.rs`](../../src/http/notifications.rs), [`src/http/financial.rs`](../../src/http/financial.rs), [`src/http/reports/analytics.rs`](../../src/http/reports/analytics.rs)

---

## Screen Inventory

| Screen | Package | Primary Purpose | Backend Mode |
|---|---|---|---|
| `SplashPage` | `auth` | Session validation & silent token refresh | Local secure storage + `POST /api/v1/auth/refresh` |
| `LoginPage` | `auth` | Staff credential + optional MFA challenge login | `POST /api/v1/auth/login` |
| `LoginViaPhoneNumberPage` / `OtpVerificationPage` | `auth` | Local OTP / phone login verification | Local DB auth + reset flow |
| `SignUpPage` | `auth` | Self-service cafe workspace & owner registration | `POST /api/v1/auth/signup` |
| `ForgotPasswordPage` / `ResetPasswordPage` | `auth` | Password reset request & single-use token reset | `POST /api/v1/auth/forgot-password`, `POST /api/v1/auth/reset-password` |
| `ChangePasswordPage` | `auth` | Rotate user password & revoke active sessions | `POST /api/v1/auth/change-password` |
| `HomeScreen` / `HomeTab` / `HomeScreenDrawer` | `home_page` | Dashboard KPIs, quick navigation, notifications, logout | `GET /api/v1/reports/business-overview`, `GET /api/v1/notifications*`, `POST /api/v1/auth/logout` |
| `TodayInvoicesPage` | `home_page` | Current-day invoice feed & daily revenue totals | `GET /api/v1/invoices`, `GET /api/v1/invoices/daily-summaries` |

---

## Screen-to-API Mapping

### 1. `LoginPage` -> `POST /api/v1/auth/login`
- **Auth / RBAC:** Public (rate-limited by IP + identity).
- **Request:** Accepts `username` or `email` (alias), `password`, optional `cafe_hash_id` (if username exists across multiple cafes), optional `device_name`, and `totp_code` or `recovery_code` when MFA is enabled.
```json
{
  "email": "admin@coozy.local",
  "password": "CoozyAdmin#2026!",
  "device_name": "pos-tablet-01"
}
```
- **Response (`200 OK`):** Issues short-lived JWT `access_token` (`expires_in: 900` max) and rotating `refresh_token` (`7d` TTL), plus `user.role.permissions`.
- **Errors:** `401 INVALID_CREDENTIALS`, `401 MFA_REQUIRED` (`field_errors: [{ "field": "totp_code", "reason": "mfa_required" }]`), `429 RATE_LIMITED`.

### 2. `SignUpPage` -> `POST /api/v1/auth/signup`
- **Auth / RBAC:** Public (rate-limited).
- **Behavior:** Atomically creates a new `cafes` workspace, `business_profiles`, default `taxes`/`payment_modes`/`payment_methods`/`expenditure_categories`, an `owner` login account, and returns `{ cafe_hash_id, cafe_name, access_token, refresh_token, expires_in, user }` (`201 Created`).
- **Validation:** `username` `3..100` ASCII (`[A-Za-z0-9._-]`), `password` `12..128` chars.

### 3. `SplashPage` -> `POST /api/v1/auth/refresh`
- **Auth / RBAC:** Public (rate-limited).
- **Behavior:** Single-use refresh token rotation. Reusing an already-consumed refresh token revokes the entire session family and emits a `SECURITY_RED_ALERT` audit + inbox alert to `owner`/`admin`/`superuser`.

### 4. `ForgotPasswordPage` / `ResetPasswordPage` -> Password Recovery
- `POST /api/v1/auth/forgot-password` (`{ "email", "cafe_hash_id"? }`): Constant-time anti-enumeration (`200 OK`).
- `POST /api/v1/auth/reset-password` (`{ "token", "new_password", "confirm_password" }`): Consumes single-use hashed token and revokes active sessions (`200 OK`).

### 5. `ChangePasswordPage` & Security Sessions / MFA (`SettingsScreen`)
- `POST /api/v1/auth/change-password`: Authenticated user (`{ current_password, new_password, confirm_password }`). Revokes refresh sessions and updates Redis user blacklist.
- `POST /api/v1/auth/logout`: Authenticated user (no body). Revokes current session & blacklists `jti`.
- `GET /api/v1/auth/sessions` / `DELETE /api/v1/auth/sessions/{session_id}`: List or revoke user sessions.
- MFA (`src/http/mfa.rs`, any authenticated user):
  - `GET /api/v1/auth/mfa/status` -> `{ is_enabled, enabled_at, recovery_codes_remaining }`
  - `POST /api/v1/auth/mfa/setup` -> `{ secret, otpauth_uri, issuer: "CoozyPOS", period_seconds: 30, digits: 6 }`
  - `POST /api/v1/auth/mfa/enable` (`{ totp_code }`) -> returns 1-time `recovery_codes`
  - `POST /api/v1/auth/mfa/disable` (`{ current_password, totp_code?, recovery_code? }`)
  - `POST /api/v1/auth/mfa/recovery-codes/regenerate` (`{ totp_code }`)

### 6. `HomeScreen` & `TodayInvoicesPage`
- **Dashboard KPIs:** `GET /api/v1/reports/business-overview` (requires `reports:read`).
- **Today Feed:**
  - `GET /api/v1/invoices?limit=20&max_day_key=27-12-2026` (requires `invoices:read` or `invoices:write`).
  - `GET /api/v1/invoices/daily-summaries?day_keys=27-12-2026,26-12-2026` (requires `invoices:read` or `invoices:write`).
- **Notifications Inbox & Real-Time Stream** (requires `notifications:read`):
  - `GET /api/v1/notifications?unread_only=true&limit=50&cursor=<uuid>` -> `{ notifications, unread_count, has_more, next_cursor }`. Includes order alerts and `security_red_alert` items.
  - `GET /api/v1/notifications/stream` -> Server-Sent Events (`text/event-stream`).
  - `PATCH /api/v1/notifications/{notification_id}/read` & `PATCH /api/v1/notifications/read-all`.
- **Offline Sync Note:** `HomeRemoteDataSourceImpl` currently returns a static welcome string locally while `HomeScreen` / `TodayInvoicesPage` read Drift tables synced via [`11 — Settings, Sync, AI MCP & Admin`](./11-settings-sync-ai-and-admin.md).
