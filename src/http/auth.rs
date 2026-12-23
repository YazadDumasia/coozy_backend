use std::collections::HashSet;

use axum::{
    Json, Router,
    body::Body,
    extract::{Extension, Path, State},
    http::{Request, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use validator::{Validate, ValidationErrors};

use super::rate_limit;
use super::{AppState, success};
use crate::{
    error::{ApiError, FieldError, RequestMeta},
    security::{generate_refresh_token, hash_password, hash_refresh_token, verify_password},
};

const REFRESH_TOKEN_TTL_DAYS: i64 = 7;
const USER_ACCESS_LOCK_KEY: i64 = 0x434f_4f5a_5955_5345;

#[derive(Clone)]
pub(super) struct AuthContext {
    pub(super) user_id: i64,
    pub(super) cafe_id: i64,
    pub(super) user_hash_id: Uuid,
    pub(super) session_hash_id: Uuid,
    roles: HashSet<String>,
    permissions: HashSet<String>,
}

impl AuthContext {
    pub(super) fn has_permission(&self, permission: &str) -> bool {
        self.permissions.contains(permission)
    }

    pub(super) fn has_role(&self, role: &str) -> bool {
        self.roles.contains(role)
    }

    #[cfg(test)]
    pub(super) fn for_test(user_id: i64, roles: &[&str], permissions: &[&str]) -> Self {
        Self {
            user_id,
            cafe_id: 1,
            user_hash_id: Uuid::new_v4(),
            session_hash_id: Uuid::new_v4(),
            roles: roles.iter().map(|s| (*s).to_owned()).collect(),
            permissions: permissions.iter().map(|s| (*s).to_owned()).collect(),
        }
    }
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct LoginRequest {
    #[validate(length(min = 1, max = 100))]
    username: String,
    #[validate(length(min = 1, max = 128))]
    password: String,
    cafe_hash_id: Option<Uuid>,
    #[validate(length(max = 200))]
    device_name: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub(super) struct RegisterRequest {
    #[validate(length(min = 1, max = 100))]
    first_name: String,
    #[validate(length(min = 1, max = 100))]
    last_name: String,
    #[validate(length(min = 3, max = 100))]
    username: String,
    #[validate(email, length(max = 255))]
    email: String,
    #[validate(length(max = 30))]
    phone_number: Option<String>,
    #[validate(length(min = 1, max = 10))]
    #[serde(default = "default_iso_code")]
    iso_code: String,
    #[validate(length(max = 20))]
    gender: Option<String>,
    #[validate(length(min = 12, max = 128))]
    password: String,
    role_id: i64,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct RefreshRequest {
    #[validate(length(min = 1, max = 64))]
    refresh_token: String,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ChangePasswordRequest {
    #[validate(length(min = 1, max = 128))]
    current_password: String,
    #[validate(length(min = 12, max = 128))]
    new_password: String,
    #[validate(length(min = 12, max = 128))]
    confirm_password: String,
}

#[derive(Debug, Serialize)]
struct UserData {
    hash_id: Uuid,
    first_name: String,
    last_name: String,
    username: String,
    email: String,
    role: RoleData,
}

#[derive(Debug, Serialize)]
struct RoleData {
    id: i64,
    name: String,
    permissions: Vec<String>,
}

#[derive(Debug, Serialize)]
struct LoginData {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    user: UserData,
}

#[derive(Debug, Serialize)]
struct RefreshData {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
}

#[derive(Debug, Serialize)]
struct RegisteredUserData {
    hash_id: Uuid,
    username: String,
    email: String,
    role_id: i64,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct SessionData {
    hash_id: Uuid,
    device_name: Option<String>,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    revoked_at: Option<DateTime<Utc>>,
    current: bool,
}

pub fn routes(state: AppState) -> Router<AppState> {
    let public = Router::new()
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/refresh", post(refresh));

    let protected = Router::new()
        .route("/api/v1/auth/register", post(register))
        .route("/api/v1/auth/change-password", post(change_password))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/auth/sessions", get(list_sessions))
        .route("/api/v1/auth/sessions/{session_id}", delete(revoke_session))
        .route_layer(middleware::from_fn_with_state(state, authenticate));

    public.merge(protected)
}

async fn login(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Json(request): Json<LoginRequest>,
) -> Result<Response, ApiError> {
    validate_payload(&request, meta)?;
    let redis = state
        .rate_limit_connection()
        .await
        .map_err(|error| ApiError::dependency_unavailable(meta, error))?;
    let login_key = format!(
        "{}:{}",
        request
            .cafe_hash_id
            .map_or_else(|| "any".to_owned(), |id| id.to_string()),
        request.username.trim().to_lowercase()
    );
    let decision = rate_limit::consume(
        &redis,
        "login_user",
        &login_key,
        state.rate_limit.login_per_minute,
    )
    .await
    .map_err(|error| ApiError::dependency_unavailable(meta, error))?;
    if !decision.allowed {
        return Err(ApiError::rate_limited(meta));
    }
    let rows = sqlx::query(
        r#"
        SELECT u.id AS user_id, u.hash_id AS user_hash_id, u.cafe_id,
               c.hash_id AS cafe_hash_id, u.first_name, u.last_name,
               u.username, u.email, u.password_hash, u.is_active,
               c.is_active AS cafe_is_active, u.role_id, r.name AS role_name
        FROM user_logins u
        JOIN cafes c ON c.id = u.cafe_id
        LEFT JOIN roles r ON r.id = u.role_id
        WHERE u.username = $1 AND ($2::uuid IS NULL OR c.hash_id = $2)
        ORDER BY u.id
        LIMIT 2
        "#,
    )
    .bind(&request.username)
    .bind(request.cafe_hash_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    if rows.len() != 1 {
        hash_password(&request.password).map_err(|error| ApiError::internal(meta, error))?;
        return Err(ApiError::invalid_credentials(meta));
    }
    let row = &rows[0];
    let password_hash: String = row
        .try_get("password_hash")
        .map_err(|error| ApiError::internal(meta, error))?;
    let password_valid = verify_password(&request.password, &password_hash)
        .map_err(|error| ApiError::internal(meta, error))?;
    let is_active: bool = row
        .try_get("is_active")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cafe_is_active: bool = row
        .try_get("cafe_is_active")
        .map_err(|error| ApiError::internal(meta, error))?;
    let role_id: Option<i64> = row
        .try_get("role_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    if !password_valid || !is_active || !cafe_is_active || role_id.is_none() {
        return Err(ApiError::invalid_credentials(meta));
    }

    let user_id: i64 = row
        .try_get("user_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cafe_id: i64 = row
        .try_get("cafe_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let user_hash_id: Uuid = row
        .try_get("user_hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cafe_hash_id: Uuid = row
        .try_get("cafe_hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let role_id = role_id.ok_or_else(|| ApiError::invalid_credentials(meta))?;
    let role_name: String = row
        .try_get("role_name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let permissions = load_permissions(&state, user_id, meta).await?;

    let refresh_token = generate_refresh_token();
    let token_family = Uuid::new_v4();
    let expires_at = Utc::now() + Duration::days(REFRESH_TOKEN_TTL_DAYS);
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let session_hash_id = sqlx::query_scalar::<_, Uuid>(
        r#"
        INSERT INTO auth_sessions
            (user_id, token_family, refresh_token_hash, device_name, expires_at)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING hash_id
        "#,
    )
    .bind(user_id)
    .bind(token_family)
    .bind(hash_refresh_token(&refresh_token).as_slice())
    .bind(&request.device_name)
    .bind(expires_at)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        cafe_id,
        Some(user_id),
        "auth.login",
        "auth_session",
        Some(session_hash_id),
        meta,
    )
    .await?;
    let (access_token, expires_in) = state
        .token_service()
        .issue_access_token(user_hash_id, cafe_hash_id, session_hash_id)
        .map_err(|error| ApiError::internal(meta, error))?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    let user = UserData {
        hash_id: user_hash_id,
        first_name: row
            .try_get("first_name")
            .map_err(|error| ApiError::internal(meta, error))?,
        last_name: row
            .try_get("last_name")
            .map_err(|error| ApiError::internal(meta, error))?,
        username: row
            .try_get("username")
            .map_err(|error| ApiError::internal(meta, error))?,
        email: row
            .try_get("email")
            .map_err(|error| ApiError::internal(meta, error))?,
        role: RoleData {
            id: role_id,
            name: title_case_role(&role_name),
            permissions,
        },
    };

    Ok(success(
        meta,
        StatusCode::OK,
        "Authentication successful.",
        LoginData {
            access_token,
            refresh_token,
            expires_in,
            user,
        },
    ))
}

async fn refresh(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Json(request): Json<RefreshRequest>,
) -> Result<Response, ApiError> {
    validate_payload(&request, meta)?;
    let refresh_uuid =
        Uuid::parse_str(&request.refresh_token).map_err(|_| ApiError::invalid_credentials(meta))?;
    if refresh_uuid.to_string() != request.refresh_token {
        return Err(ApiError::invalid_credentials(meta));
    }
    let refresh_hash = hash_refresh_token(&request.refresh_token);
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        SELECT s.id AS session_row_id, s.token_family, s.user_id,
               s.device_name, s.expires_at,
               s.revoked_at, u.hash_id AS user_hash_id, u.cafe_id,
               c.hash_id AS cafe_hash_id, u.is_active, c.is_active AS cafe_is_active
        FROM auth_sessions s
        JOIN user_logins u ON u.id = s.user_id
        JOIN cafes c ON c.id = u.cafe_id
        WHERE s.refresh_token_hash = $1
        FOR UPDATE OF s
        "#,
    )
    .bind(refresh_hash.as_slice())
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::invalid_credentials(meta))?;

    let session_row_id: i64 = row
        .try_get("session_row_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let token_family: Uuid = row
        .try_get("token_family")
        .map_err(|error| ApiError::internal(meta, error))?;
    let user_id: i64 = row
        .try_get("user_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let revoked_at: Option<DateTime<Utc>> = row
        .try_get("revoked_at")
        .map_err(|error| ApiError::internal(meta, error))?;
    let expires_at: DateTime<Utc> = row
        .try_get("expires_at")
        .map_err(|error| ApiError::internal(meta, error))?;
    let is_active: bool = row
        .try_get("is_active")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cafe_is_active: bool = row
        .try_get("cafe_is_active")
        .map_err(|error| ApiError::internal(meta, error))?;

    if revoked_at.is_some() {
        revoke_token_family(&mut transaction, user_id, token_family, meta).await?;
        transaction
            .commit()
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        return Err(ApiError::invalid_credentials(meta));
    }
    if expires_at <= Utc::now() || !is_active || !cafe_is_active {
        sqlx::query("UPDATE auth_sessions SET revoked_at = NOW() WHERE id = $1")
            .bind(session_row_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        transaction
            .commit()
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        return Err(ApiError::invalid_credentials(meta));
    }

    let user_hash_id: Uuid = row
        .try_get("user_hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cafe_hash_id: Uuid = row
        .try_get("cafe_hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cafe_id: i64 = row
        .try_get("cafe_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let device_name: Option<String> = row
        .try_get("device_name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let next_refresh_token = generate_refresh_token();
    let next_expires_at = Utc::now() + Duration::days(REFRESH_TOKEN_TTL_DAYS);
    let new_session_id = sqlx::query_scalar::<_, i64>(
        r#"
        INSERT INTO auth_sessions
            (user_id, token_family, refresh_token_hash, device_name, expires_at)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING id
        "#,
    )
    .bind(user_id)
    .bind(token_family)
    .bind(hash_refresh_token(&next_refresh_token).as_slice())
    .bind(device_name)
    .bind(next_expires_at)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query("UPDATE auth_sessions SET revoked_at = NOW(), replaced_by = $1 WHERE id = $2")
        .bind(new_session_id)
        .bind(session_row_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let new_session_hash_id =
        sqlx::query_scalar::<_, Uuid>("SELECT hash_id FROM auth_sessions WHERE id = $1")
            .bind(new_session_id)
            .fetch_one(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        cafe_id,
        Some(user_id),
        "auth.refresh",
        "auth_session",
        Some(new_session_hash_id),
        meta,
    )
    .await?;
    let (access_token, expires_in) = state
        .token_service()
        .issue_access_token(user_hash_id, cafe_hash_id, new_session_hash_id)
        .map_err(|error| ApiError::internal(meta, error))?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    Ok(success(
        meta,
        StatusCode::OK,
        "Access and refresh tokens rotated successfully.",
        RefreshData {
            access_token,
            refresh_token: next_refresh_token,
            expires_in,
        },
    ))
}

pub(super) async fn register(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<RegisterRequest>,
) -> Result<Response, ApiError> {
    validate_payload(&request, meta)?;
    if !auth.has_permission("system:admin") && !auth.has_permission("users:manage") {
        return Err(ApiError::forbidden(meta));
    }
    if request.role_id <= 0 {
        return Err(ApiError::validation(
            meta,
            "role_id must be a positive role identifier.",
            "role_id",
        ));
    }
    if request.password == request.username || request.password == request.email {
        return Err(ApiError::validation(
            meta,
            "Password must not match the username or email.",
            "password",
        ));
    }

    let encoded_password =
        hash_password(&request.password).map_err(|error| ApiError::internal(meta, error))?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    acquire_user_access_lock(&mut transaction, meta).await?;
    let role_name = sqlx::query_scalar::<_, String>("SELECT name FROM roles WHERE id = $1")
        .bind(request.role_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::validation(meta, "role_id does not exist.", "role_id"))?;
    if matches!(role_name.as_str(), "superuser" | "owner") && !auth.has_role("superuser") {
        return Err(ApiError::forbidden(meta));
    }
    if role_name == "admin" && !auth.has_role("superuser") && !auth.has_role("owner") {
        return Err(ApiError::forbidden(meta));
    }
    let role_permissions = sqlx::query_scalar::<_, String>(
        "SELECT p.name FROM role_permissions rp \
         JOIN permissions p ON p.id = rp.permission_id \
         WHERE rp.role_id = $1",
    )
    .bind(request.role_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if !auth.has_role("superuser")
        && role_permissions
            .iter()
            .any(|permission| !auth.has_permission(permission))
    {
        return Err(ApiError::forbidden(meta));
    }

    let row = sqlx::query(
        r#"
        INSERT INTO user_logins
            (cafe_id, first_name, last_name, username, email, phone_number,
             iso_code, gender, password_hash, role_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
        RETURNING id, hash_id, username, email, role_id, created_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.first_name)
    .bind(&request.last_name)
    .bind(&request.username)
    .bind(&request.email)
    .bind(&request.phone_number)
    .bind(&request.iso_code)
    .bind(&request.gender)
    .bind(encoded_password)
    .bind(request.role_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| map_write_error(meta, error))?;
    let user_id: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2)")
        .bind(user_id)
        .bind(request.role_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "user.register",
        "user",
        Some(
            row.try_get("hash_id")
                .map_err(|error| ApiError::internal(meta, error))?,
        ),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    let data = RegisteredUserData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        username: row
            .try_get("username")
            .map_err(|error| ApiError::internal(meta, error))?,
        email: row
            .try_get("email")
            .map_err(|error| ApiError::internal(meta, error))?,
        role_id: row
            .try_get("role_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    };
    Ok(success(
        meta,
        StatusCode::CREATED,
        "User registered successfully.",
        data,
    ))
}

async fn change_password(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ChangePasswordRequest>,
) -> Result<Response, ApiError> {
    validate_payload(&request, meta)?;
    if request.new_password != request.confirm_password {
        return Err(ApiError::validation(
            meta,
            "New password and confirmation do not match.",
            "confirm_password",
        ));
    }
    if request.new_password == request.current_password {
        return Err(ApiError::validation(
            meta,
            "New password must differ from the current password.",
            "new_password",
        ));
    }

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let password_hash = sqlx::query_scalar::<_, String>(
        "SELECT password_hash FROM user_logins WHERE id = $1 AND cafe_id = $2 FOR UPDATE",
    )
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::unauthenticated(meta))?;
    if !verify_password(&request.current_password, &password_hash)
        .map_err(|error| ApiError::internal(meta, error))?
    {
        return Err(ApiError::invalid_current_password(meta));
    }
    if verify_password(&request.new_password, &password_hash)
        .map_err(|error| ApiError::internal(meta, error))?
    {
        return Err(ApiError::validation(
            meta,
            "New password must not reuse a previous password.",
            "new_password",
        ));
    }
    let new_hash =
        hash_password(&request.new_password).map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "UPDATE user_logins SET password_hash = $1, updated_at = NOW() WHERE id = $2 AND cafe_id = $3",
    )
    .bind(new_hash)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "UPDATE auth_sessions SET revoked_at = NOW() WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "auth.password_changed",
        "user",
        Some(auth.user_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    Ok(success(
        meta,
        StatusCode::OK,
        "Password updated successfully. Please re-login with your new password.",
        Option::<()>::None,
    ))
}

async fn logout(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "UPDATE auth_sessions SET revoked_at = NOW() WHERE hash_id = $1 AND user_id = $2 AND revoked_at IS NULL",
    )
    .bind(auth.session_hash_id)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "auth.logout",
        "auth_session",
        Some(auth.session_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    Ok(success(
        meta,
        StatusCode::OK,
        "Session revoked successfully.",
        Option::<()>::None,
    ))
}

async fn list_sessions(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT hash_id, device_name, created_at, expires_at, revoked_at
        FROM auth_sessions
        WHERE user_id = $1
        ORDER BY created_at DESC
        LIMIT 100
        "#,
    )
    .bind(auth.user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let sessions = rows
        .iter()
        .map(|row| {
            Ok(SessionData {
                hash_id: row.try_get("hash_id")?,
                device_name: row.try_get("device_name")?,
                created_at: row.try_get("created_at")?,
                expires_at: row.try_get("expires_at")?,
                revoked_at: row.try_get("revoked_at")?,
                current: row.try_get::<Uuid, _>("hash_id")? == auth.session_hash_id,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Active sessions retrieved successfully.",
        sessions,
    ))
}

async fn revoke_session(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(session_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let result = sqlx::query(
        r#"
        UPDATE auth_sessions
        SET revoked_at = COALESCE(revoked_at, NOW())
        WHERE hash_id = $1 AND user_id = $2
        "#,
    )
    .bind(session_id)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if result.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "auth.session_revoked",
        "auth_session",
        Some(session_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Session revoked successfully.",
        Option::<()>::None,
    ))
}

pub(super) async fn authenticate(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let Some(meta) = request.extensions().get::<RequestMeta>().copied() else {
        return ApiError::internal(
            RequestMeta {
                transaction_id: Uuid::new_v4(),
            },
            "transaction middleware did not install request metadata",
        )
        .into_response();
    };
    let Some(token) = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return ApiError::unauthenticated(meta).into_response();
    };
    let claims = match state.token_service().verify_access_token(token) {
        Ok(claims) => claims,
        Err(_) => return ApiError::unauthenticated(meta).into_response(),
    };

    let mut redis_connection = match state.redis.get_multiplexed_async_connection().await {
        Ok(connection) => connection,
        Err(error) => return ApiError::dependency_unavailable(meta, error).into_response(),
    };
    for key in [
        format!("blacklist:user:{}", claims.sub),
        format!("blacklist:session:{}", claims.session_id),
    ] {
        let exists = match redis::cmd("EXISTS")
            .arg(key)
            .query_async::<i64>(&mut redis_connection)
            .await
        {
            Ok(exists) => exists != 0,
            Err(error) => return ApiError::dependency_unavailable(meta, error).into_response(),
        };
        if exists {
            return ApiError::unauthenticated(meta).into_response();
        }
    }

    let identity = match sqlx::query(
        r#"
        SELECT u.id AS user_id, u.cafe_id, u.hash_id AS user_hash_id,
               c.hash_id AS cafe_hash_id
        FROM auth_sessions s
        JOIN user_logins u ON u.id = s.user_id
        JOIN cafes c ON c.id = u.cafe_id
        WHERE s.hash_id = $1
          AND u.hash_id = $2
          AND c.hash_id = $3
          AND s.revoked_at IS NULL
          AND s.expires_at > NOW()
          AND u.is_active = TRUE
          AND c.is_active = TRUE
        "#,
    )
    .bind(claims.session_id)
    .bind(claims.sub)
    .bind(claims.cafe_id)
    .fetch_optional(&state.pool)
    .await
    {
        Ok(Some(identity)) => identity,
        Ok(None) => return ApiError::unauthenticated(meta).into_response(),
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    let user_id: i64 = match identity.try_get("user_id") {
        Ok(user_id) => user_id,
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    let cafe_id: i64 = match identity.try_get("cafe_id") {
        Ok(cafe_id) => cafe_id,
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    let roles = match load_roles(&state, user_id, meta).await {
        Ok(roles) => roles,
        Err(error) => return error.into_response(),
    };
    let permissions = match load_permissions(&state, user_id, meta).await {
        Ok(permissions) => permissions.into_iter().collect(),
        Err(error) => return error.into_response(),
    };

    let auth = AuthContext {
        user_id,
        cafe_id,
        user_hash_id: claims.sub,
        session_hash_id: claims.session_id,
        roles,
        permissions,
    };
    let redis = match state.rate_limit_connection().await {
        Ok(redis) => redis,
        Err(error) => {
            tracing::error!(
                transaction_id = %meta.transaction_id,
                error_type = std::any::type_name_of_val(&error),
                "Redis rate limiter connection is unavailable for authenticated user"
            );
            return ApiError::service_unavailable(meta).into_response();
        }
    };
    let decision = match rate_limit::consume(
        &redis,
        "user",
        &format!("{cafe_id}:{user_id}"),
        state.rate_limit.per_user_per_minute,
    )
    .await
    {
        Ok(decision) => decision,
        Err(error) => {
            tracing::error!(
                transaction_id = %meta.transaction_id,
                error_type = std::any::type_name_of_val(&error),
                "Redis rate limiter is unavailable for authenticated user"
            );
            return ApiError::service_unavailable(meta).into_response();
        }
    };
    if !decision.allowed {
        let mut response = ApiError::rate_limited(meta).into_response();
        rate_limit::set_headers(
            response.headers_mut(),
            state.rate_limit.per_user_per_minute,
            decision,
        );
        return response;
    }

    request.extensions_mut().insert(auth);
    let mut response = next.run(request).await;
    response.extensions_mut().insert(super::RequestActor {
        cafe_id,
        user_id: Some(user_id),
    });
    rate_limit::set_headers(
        response.headers_mut(),
        state.rate_limit.per_user_per_minute,
        decision,
    );
    response
}

async fn load_permissions(
    state: &AppState,
    user_id: i64,
    meta: RequestMeta,
) -> Result<Vec<String>, ApiError> {
    sqlx::query_scalar::<_, String>(
        r#"
        SELECT permission_name
        FROM (
            SELECT p.name AS permission_name
            FROM role_permissions rp
            JOIN permissions p ON p.id = rp.permission_id
            WHERE rp.role_id IN (
                SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1
                UNION
                SELECT u.role_id FROM user_logins u WHERE u.id = $1 AND u.role_id IS NOT NULL
            )
            UNION
            SELECT p.name AS permission_name
            FROM user_permissions up
            JOIN permissions p ON p.id = up.permission_id
            WHERE up.user_id = $1
        ) effective_permissions
        ORDER BY permission_name
        "#,
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))
}

async fn load_roles(
    state: &AppState,
    user_id: i64,
    meta: RequestMeta,
) -> Result<HashSet<String>, ApiError> {
    let roles = sqlx::query_scalar::<_, String>(
        r#"
        SELECT DISTINCT r.name
        FROM roles r
        WHERE r.id IN (
            SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1
            UNION
            SELECT u.role_id FROM user_logins u WHERE u.id = $1 AND u.role_id IS NOT NULL
        )
        "#,
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(roles.into_iter().collect())
}

pub(super) fn validate_payload<T: Validate>(value: &T, meta: RequestMeta) -> Result<(), ApiError> {
    value
        .validate()
        .map_err(|errors| validation_error(meta, errors))
}

fn validation_error(meta: RequestMeta, errors: ValidationErrors) -> ApiError {
    let fields = errors
        .field_errors()
        .iter()
        .flat_map(|(field, errors)| {
            errors.iter().map(move |error| FieldError {
                field: field.to_string(),
                reason: error.code.to_string(),
            })
        })
        .collect();
    ApiError::validation_fields(meta, fields)
}

pub(super) async fn insert_audit_event(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    actor_user_id: Option<i64>,
    event_type: &str,
    resource_type: &str,
    resource_id: Option<Uuid>,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    insert_audit_event_with_metadata(
        transaction,
        AuditEvent {
            cafe_id,
            actor_user_id,
            event_type,
            resource_type,
            resource_id,
            metadata: json!({}),
        },
        meta,
    )
    .await
}

pub(super) struct AuditEvent<'a> {
    pub(super) cafe_id: i64,
    pub(super) actor_user_id: Option<i64>,
    pub(super) event_type: &'a str,
    pub(super) resource_type: &'a str,
    pub(super) resource_id: Option<Uuid>,
    pub(super) metadata: serde_json::Value,
}

pub(super) async fn insert_audit_event_with_metadata(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    event: AuditEvent<'_>,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        INSERT INTO audit_events
            (cafe_id, actor_user_id, event_type, resource_type, resource_id, metadata, transaction_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        "#,
    )
    .bind(event.cafe_id)
    .bind(event.actor_user_id)
    .bind(event.event_type)
    .bind(event.resource_type)
    .bind(event.resource_id)
    .bind(event.metadata)
    .bind(meta.transaction_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

pub(super) async fn acquire_user_access_lock(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(USER_ACCESS_LOCK_KEY)
        .execute(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

async fn revoke_token_family(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: i64,
    token_family: Uuid,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE auth_sessions SET revoked_at = COALESCE(revoked_at, NOW()) WHERE user_id = $1 AND token_family = $2",
    )
    .bind(user_id)
    .bind(token_family)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

pub(super) fn map_write_error(meta: RequestMeta, error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|database_error| database_error.code().as_deref() == Some("23505"))
    {
        ApiError::conflict(meta)
    } else {
        ApiError::internal(meta, error)
    }
}

fn title_case_role(role: &str) -> String {
    let mut characters = role.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().collect::<String>() + characters.as_str(),
        None => String::new(),
    }
}

fn default_iso_code() -> String {
    "+91".to_owned()
}
