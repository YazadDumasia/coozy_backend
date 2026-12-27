use std::collections::HashSet;

use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, patch, put},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;
use validator::Validate;

use super::{
    AppState,
    auth::{self, AuthContext, authenticate, insert_audit_event, validate_payload},
    cache,
    search::{SearchMode, SearchQueryPlan},
    success,
};
use crate::error::{ApiError, RequestMeta};

mod rbac;

const DEFAULT_PAGE_SIZE: i64 = 50;
const MAX_PAGE_SIZE: i64 = 100;
const MAX_USER_ROLES: usize = 8;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserListQuery {
    limit: Option<i64>,
    cursor: Option<Uuid>,
    include_inactive: Option<bool>,
    search: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct UpdateUserRequest {
    #[validate(length(min = 1, max = 100))]
    first_name: Option<String>,
    #[validate(length(min = 1, max = 100))]
    last_name: Option<String>,
    #[validate(length(min = 3, max = 100))]
    username: Option<String>,
    #[validate(email, length(max = 255))]
    email: Option<String>,
    #[validate(length(min = 1, max = 30))]
    phone_number: Option<String>,
    #[validate(length(min = 1, max = 10))]
    iso_code: Option<String>,
    #[validate(length(max = 20))]
    gender: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct UserStatusRequest {
    is_active: bool,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReplaceRolesRequest {
    #[validate(length(min = 1, max = 8))]
    role_ids: Vec<i64>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReplaceUserPermissionsRequest {
    #[validate(length(max = 100))]
    permission_ids: Vec<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct AdminUserData {
    hash_id: Uuid,
    first_name: String,
    last_name: String,
    username: String,
    email: String,
    phone_number: Option<String>,
    iso_code: String,
    gender: Option<String>,
    is_active: bool,
    roles: Vec<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    last_login_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct UserListData {
    users: Vec<AdminUserData>,
    has_more: bool,
    next_cursor: Option<Uuid>,
}

#[derive(Debug, Serialize)]
struct UserStatusData {
    hash_id: Uuid,
    is_active: bool,
}

#[derive(Debug, Serialize)]
struct UserRolesData {
    hash_id: Uuid,
    roles: Vec<String>,
}

#[derive(Debug, Serialize)]
struct PermissionData {
    id: i64,
    name: String,
    description: Option<String>,
}

#[derive(Debug, Serialize)]
struct RolePermissionsData {
    role_id: i64,
    permissions: Vec<PermissionData>,
}

#[derive(Debug, Serialize)]
struct UserPermissionsData {
    hash_id: Uuid,
    permissions: Vec<PermissionData>,
    direct_permissions: Vec<PermissionData>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/admin/users", get(list_users).post(auth::register))
        .route(
            "/api/v1/admin/users/{user_hash_id}",
            patch(update_user).delete(deactivate_user),
        )
        .route(
            "/api/v1/admin/users/{user_hash_id}/status",
            patch(update_user_status),
        )
        .route(
            "/api/v1/admin/users/{user_hash_id}/roles",
            put(replace_user_roles),
        )
        .route(
            "/api/v1/admin/users/{user_hash_id}/permissions",
            get(get_user_permissions).put(replace_user_permissions),
        )
        .merge(rbac::routes())
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

pub(super) fn require_user_management(
    auth: &AuthContext,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if auth.has_permission("users:manage") || auth.has_permission("system:admin") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn page_size(limit: Option<i64>, meta: RequestMeta) -> Result<i64, ApiError> {
    match limit {
        Some(limit) if (1..=MAX_PAGE_SIZE).contains(&limit) => Ok(limit),
        Some(_) => Err(ApiError::validation(
            meta,
            "limit must be between 1 and 100.",
            "limit",
        )),
        None => Ok(DEFAULT_PAGE_SIZE),
    }
}

async fn list_users(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<UserListQuery>,
) -> Result<Response, ApiError> {
    require_user_management(&auth, meta)?;
    let limit = page_size(query.limit, meta)?;
    let plan = SearchQueryPlan::build_with_config(query.search, &state.search, meta)?;
    let cursor = if let Some(cursor_id) = query.cursor {
        Some(
            sqlx::query_as::<_, (DateTime<Utc>, i64)>(
                "SELECT created_at, id FROM user_logins \
                 WHERE hash_id = $1 AND cafe_id = $2",
            )
            .bind(cursor_id)
            .bind(auth.cafe_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| {
                ApiError::validation(meta, "cursor must identify a user in your cafe.", "cursor")
            })?,
        )
    } else {
        None
    };

    const USER_SELECT_PREFIX: &str = r#"
        SELECT u.id, u.hash_id, u.first_name, u.last_name, u.username, u.email,
               u.phone_number, u.iso_code, u.gender, u.is_active, u.created_at,
               u.updated_at, role_data.roles, session_data.last_login_at
        FROM user_logins u
        LEFT JOIN LATERAL (
            SELECT array_agg(DISTINCT r.name ORDER BY r.name) AS roles
            FROM roles r
            WHERE r.id IN (
                SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = u.id
                UNION
                SELECT direct_user.role_id FROM user_logins direct_user
                WHERE direct_user.id = u.id AND direct_user.role_id IS NOT NULL
            )
        ) role_data ON TRUE
        LEFT JOIN LATERAL (
            SELECT MAX(s.created_at) AS last_login_at
            FROM auth_sessions s
            WHERE s.user_id = u.id
        ) session_data ON TRUE
    "#;
    let include_inactive = query.include_inactive.unwrap_or(true);
    let cache_filter = format!(
        "{limit}:{}:{include_inactive}:{}",
        query.cursor.map(|id| id.to_string()).unwrap_or_default(),
        plan.raw_normalized
    );
    let cache_key = cache::versioned_key(&state.redis, auth.cafe_id, "users", &cache_filter).await;
    if let Some(ref key) = cache_key
        && let Some(cached) = cache::get::<UserListData>(&state.redis, key).await
    {
        return Ok(success(
            meta,
            StatusCode::OK,
            "Users retrieved successfully.",
            cached,
        ));
    }
    let cursor_created_at = cursor.map(|(created_at, _)| created_at);
    let cursor_id = cursor.map(|(_, id)| id);
    let rows = match plan.mode {
        SearchMode::Empty => {
            let sql = format!(
                "{USER_SELECT_PREFIX}
                WHERE u.cafe_id = $1
                  AND ($2 OR u.is_active = TRUE)
                  AND ($3::timestamptz IS NULL OR (u.created_at, u.id) < ($3, $4))
                ORDER BY u.created_at DESC, u.id DESC
                LIMIT $5"
            );
            sqlx::query(&sql)
                .bind(auth.cafe_id)
                .bind(include_inactive)
                .bind(cursor_created_at)
                .bind(cursor_id)
                .bind(limit + 1)
                .fetch_all(&state.pool)
                .await
        }
        SearchMode::PrefixOnly => {
            let sql = format!(
                "{USER_SELECT_PREFIX}
                WHERE u.cafe_id = $1
                  AND ($2 OR u.is_active = TRUE)
                  AND (lower(u.first_name) LIKE $3 ESCAPE E'\\'
                       OR lower(u.last_name) LIKE $3 ESCAPE E'\\'
                       OR lower(u.username) LIKE $3 ESCAPE E'\\'
                       OR lower(u.email) LIKE $3 ESCAPE E'\\'
                       OR u.phone_number LIKE $3 ESCAPE E'\\'
                       OR lower(u.iso_code) LIKE $3 ESCAPE E'\\')
                  AND ($4::timestamptz IS NULL OR (u.created_at, u.id) < ($4, $5))
                ORDER BY u.created_at DESC, u.id DESC
                LIMIT $6"
            );
            sqlx::query(&sql)
                .bind(auth.cafe_id)
                .bind(include_inactive)
                .bind(&plan.prefix_pattern)
                .bind(cursor_created_at)
                .bind(cursor_id)
                .bind(limit + 1)
                .fetch_all(&state.pool)
                .await
        }
        SearchMode::Full => {
            let fuzzy = plan.fuzzy_term.as_deref().unwrap_or(&plan.raw_normalized);
            let sql = format!(
                "{USER_SELECT_PREFIX}
                WHERE u.cafe_id = $1
                  AND ($2 OR u.is_active = TRUE)
                  AND (
                      (
                          lower(u.first_name) || ' ' || lower(u.last_name) || ' '
                          || lower(u.username) || ' ' || lower(u.email) || ' '
                          || COALESCE(u.phone_number, '') || ' ' || lower(u.iso_code)
                      ) LIKE $3 ESCAPE E'\\'
                      OR (
                          lower(u.first_name) || ' ' || lower(u.last_name) || ' '
                          || lower(u.username) || ' ' || lower(u.email) || ' '
                          || COALESCE(u.phone_number, '') || ' ' || lower(u.iso_code)
                      ) % $4
                      OR $4 <% (
                          lower(u.first_name) || ' ' || lower(u.last_name) || ' '
                          || lower(u.username) || ' ' || lower(u.email) || ' '
                          || COALESCE(u.phone_number, '') || ' ' || lower(u.iso_code)
                      )
                  )
                  AND ($5::timestamptz IS NULL OR (u.created_at, u.id) < ($5, $6))
                ORDER BY u.created_at DESC, u.id DESC
                LIMIT $7"
            );
            sqlx::query(&sql)
                .bind(auth.cafe_id)
                .bind(include_inactive)
                .bind(&plan.contains_pattern)
                .bind(fuzzy)
                .bind(cursor_created_at)
                .bind(cursor_id)
                .bind(limit + 1)
                .fetch_all(&state.pool)
                .await
        }
    }
    .map_err(|error| ApiError::internal(meta, error))?;
    let has_more = rows.len() > limit as usize;
    let users = rows
        .iter()
        .take(limit as usize)
        .map(|row| {
            Ok(AdminUserData {
                hash_id: row.try_get("hash_id")?,
                first_name: row.try_get("first_name")?,
                last_name: row.try_get("last_name")?,
                username: row.try_get("username")?,
                email: row.try_get("email")?,
                phone_number: row.try_get("phone_number")?,
                iso_code: row.try_get("iso_code")?,
                gender: row.try_get("gender")?,
                is_active: row.try_get("is_active")?,
                roles: row
                    .try_get::<Option<Vec<String>>, _>("roles")?
                    .unwrap_or_default(),
                created_at: row.try_get("created_at")?,
                updated_at: row.try_get("updated_at")?,
                last_login_at: row.try_get("last_login_at")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    let next_cursor = if has_more {
        users.last().map(|user| user.hash_id)
    } else {
        None
    };
    let data = UserListData {
        users,
        has_more,
        next_cursor,
    };
    if let Some(ref key) = cache_key {
        cache::set(&state.redis, key, &data).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Users retrieved successfully.",
        data,
    ))
}

async fn update_user(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(user_hash_id): Path<Uuid>,
    Json(request): Json<UpdateUserRequest>,
) -> Result<Response, ApiError> {
    require_user_management(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.first_name.is_none()
        && request.last_name.is_none()
        && request.username.is_none()
        && request.email.is_none()
        && request.phone_number.is_none()
        && request.iso_code.is_none()
        && request.gender.is_none()
    {
        return Err(ApiError::validation(
            meta,
            "at least one user field must be provided.",
            "user",
        ));
    }

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    auth::acquire_user_access_lock(&mut transaction, meta).await?;
    let target_user_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM user_logins WHERE hash_id = $1 AND cafe_id = $2 FOR UPDATE",
    )
    .bind(user_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    ensure_can_manage_target_user(&mut transaction, &auth, target_user_id, meta).await?;
    let row = sqlx::query(
        r#"
        UPDATE user_logins
        SET first_name = COALESCE($1, first_name),
            last_name = COALESCE($2, last_name),
            username = COALESCE($3, username),
            email = COALESCE($4, email),
            phone_number = COALESCE($5, phone_number),
            iso_code = COALESCE($6, iso_code),
            gender = COALESCE($7, gender),
            updated_at = NOW()
        WHERE hash_id = $8 AND cafe_id = $9
        RETURNING id, hash_id, first_name, last_name, username, email,
                  phone_number, iso_code, gender, is_active, created_at, updated_at
        "#,
    )
    .bind(&request.first_name)
    .bind(&request.last_name)
    .bind(&request.username)
    .bind(&request.email)
    .bind(&request.phone_number)
    .bind(&request.iso_code)
    .bind(&request.gender)
    .bind(user_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| auth::map_write_error(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let user_id: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let roles = sqlx::query_scalar::<_, String>(
        r#"
        SELECT DISTINCT r.name
        FROM roles r
        WHERE r.id IN (
            SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1
            UNION
            SELECT direct_user.role_id FROM user_logins direct_user
            WHERE direct_user.id = $1 AND direct_user.role_id IS NOT NULL
        )
        ORDER BY r.name
        "#,
    )
    .bind(user_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let last_login_at = sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
        "SELECT MAX(created_at) FROM auth_sessions WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "user.updated",
        "user",
        Some(user_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "users").await;
    let data = map_user(&row, roles, last_login_at, meta)?;
    tracing::debug!(user_id, "user profile updated");
    Ok(success(
        meta,
        StatusCode::OK,
        "User updated successfully.",
        data,
    ))
}

async fn update_user_status(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(user_hash_id): Path<Uuid>,
    Json(request): Json<UserStatusRequest>,
) -> Result<Response, ApiError> {
    require_user_management(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    auth::acquire_user_access_lock(&mut transaction, meta).await?;
    let target = sqlx::query(
        "SELECT id, is_active FROM user_logins \
         WHERE hash_id = $1 AND cafe_id = $2 FOR UPDATE",
    )
    .bind(user_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let target_user_id: i64 = target
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let was_active: bool = target
        .try_get("is_active")
        .map_err(|error| ApiError::internal(meta, error))?;
    ensure_can_manage_target_user(&mut transaction, &auth, target_user_id, meta).await?;

    if !request.is_active && target_user_id == auth.user_id {
        return Err(ApiError::conflict(meta));
    }
    if was_active
        && !request.is_active
        && has_permission_for_roles(&mut transaction, target_user_id, "users:manage", meta).await?
    {
        let active_managers = count_active_users_with_permission(
            &mut transaction,
            auth.cafe_id,
            "users:manage",
            meta,
        )
        .await?;
        if active_managers <= 1 {
            return Err(ApiError::conflict(meta));
        }
    }

    sqlx::query("UPDATE user_logins SET is_active = $1, updated_at = NOW() WHERE id = $2")
        .bind(request.is_active)
        .bind(target_user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    if !request.is_active {
        sqlx::query(
            "UPDATE auth_sessions SET revoked_at = COALESCE(revoked_at, NOW()) \
             WHERE user_id = $1 AND revoked_at IS NULL",
        )
        .bind(target_user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        if request.is_active {
            "user.activated"
        } else {
            "user.deactivated"
        },
        "user",
        Some(user_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "users").await;
    if !request.is_active {
        auth::blacklist_user_before(&state, user_hash_id, chrono::Utc::now().timestamp()).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "User status updated successfully.",
        UserStatusData {
            hash_id: user_hash_id,
            is_active: request.is_active,
        },
    ))
}

async fn deactivate_user(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(user_hash_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    update_user_status(
        State(state),
        Extension(meta),
        Extension(auth),
        Path(user_hash_id),
        Json(UserStatusRequest { is_active: false }),
    )
    .await
}

async fn replace_user_roles(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(user_hash_id): Path<Uuid>,
    Json(request): Json<ReplaceRolesRequest>,
) -> Result<Response, ApiError> {
    require_user_management(&auth, meta)?;
    validate_payload(&request, meta)?;
    validate_role_ids(&request.role_ids, meta)?;

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    auth::acquire_user_access_lock(&mut transaction, meta).await?;
    let target = sqlx::query(
        "SELECT id, is_active FROM user_logins \
         WHERE hash_id = $1 AND cafe_id = $2 FOR UPDATE",
    )
    .bind(user_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let target_user_id: i64 = target
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let target_is_active: bool = target
        .try_get("is_active")
        .map_err(|error| ApiError::internal(meta, error))?;
    ensure_can_manage_target_user(&mut transaction, &auth, target_user_id, meta).await?;

    let role_rows = sqlx::query(
        r#"
        SELECT r.id, r.name,
               COALESCE(
                   array_agg(DISTINCT p.name ORDER BY p.name)
                       FILTER (WHERE p.name IS NOT NULL),
                   ARRAY[]::text[]
               ) AS permissions
        FROM roles r
        LEFT JOIN role_permissions rp ON rp.role_id = r.id
        LEFT JOIN permissions p ON p.id = rp.permission_id
        WHERE r.id = ANY($1)
        GROUP BY r.id
        ORDER BY array_position($1::BIGINT[], r.id)
        "#,
    )
    .bind(&request.role_ids)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if role_rows.len() != request.role_ids.len() {
        return Err(ApiError::validation(
            meta,
            "one or more role IDs do not exist.",
            "role_ids",
        ));
    }
    let mut role_names = Vec::with_capacity(role_rows.len());
    let mut grants_user_management = false;
    for role in &role_rows {
        let role_name: String = role
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?;
        let permissions: Vec<String> = role
            .try_get("permissions")
            .map_err(|error| ApiError::internal(meta, error))?;
        if !rbac::can_assign_role(&auth, &role_name)
            || (!auth.has_role("superuser")
                && permissions
                    .iter()
                    .any(|permission| !auth.has_permission(permission)))
        {
            return Err(ApiError::forbidden(meta));
        }
        grants_user_management |= permissions
            .iter()
            .any(|permission| permission == "users:manage");
        role_names.push(role_name);
    }

    let currently_can_manage =
        has_permission_for_roles(&mut transaction, target_user_id, "users:manage", meta).await?;
    let retains_direct_management =
        has_direct_permission(&mut transaction, target_user_id, "users:manage", meta).await?;
    if target_is_active
        && currently_can_manage
        && !grants_user_management
        && !retains_direct_management
    {
        let active_managers = count_active_users_with_permission(
            &mut transaction,
            auth.cafe_id,
            "users:manage",
            meta,
        )
        .await?;
        if active_managers <= 1 {
            return Err(ApiError::conflict(meta));
        }
    }

    sqlx::query("UPDATE user_logins SET role_id = $1, updated_at = NOW() WHERE id = $2")
        .bind(request.role_ids[0])
        .bind(target_user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query("DELETE FROM user_roles WHERE user_id = $1")
        .bind(target_user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "INSERT INTO user_roles (user_id, role_id) \
         SELECT $1, assigned.role_id \
         FROM UNNEST($2::BIGINT[]) AS assigned(role_id)",
    )
    .bind(target_user_id)
    .bind(&request.role_ids)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "user.roles_updated",
        "user",
        Some(user_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "users").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "User roles updated successfully.",
        UserRolesData {
            hash_id: user_hash_id,
            roles: role_names,
        },
    ))
}

async fn get_user_permissions(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(user_hash_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_user_management(&auth, meta)?;
    let user_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM user_logins WHERE hash_id = $1 AND cafe_id = $2",
    )
    .bind(user_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let rows = sqlx::query(
        r#"
        SELECT DISTINCT p.id, p.name, p.description
        FROM permissions p
        WHERE p.id IN (
            SELECT rp.permission_id
            FROM role_permissions rp
            WHERE rp.role_id IN (
                SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1
                UNION
                SELECT u.role_id FROM user_logins u
                WHERE u.id = $1 AND u.role_id IS NOT NULL
            )
            UNION
            SELECT up.permission_id FROM user_permissions up WHERE up.user_id = $1
        )
        ORDER BY p.name
        "#,
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let permissions = map_permissions(&rows, meta)?;
    let direct_rows = sqlx::query(
        "SELECT p.id, p.name, p.description FROM user_permissions up \
         JOIN permissions p ON p.id = up.permission_id \
         WHERE up.user_id = $1 ORDER BY p.name",
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let direct_permissions = map_permissions(&direct_rows, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "User permissions retrieved successfully.",
        UserPermissionsData {
            hash_id: user_hash_id,
            permissions,
            direct_permissions,
        },
    ))
}

async fn replace_user_permissions(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(user_hash_id): Path<Uuid>,
    Json(request): Json<ReplaceUserPermissionsRequest>,
) -> Result<Response, ApiError> {
    require_user_management(&auth, meta)?;
    auth::validate_payload(&request, meta)?;
    rbac::validate_permission_ids(&request.permission_ids, meta)?;

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    auth::acquire_user_access_lock(&mut transaction, meta).await?;
    let target = sqlx::query(
        "SELECT id, is_active FROM user_logins \
         WHERE hash_id = $1 AND cafe_id = $2 FOR UPDATE",
    )
    .bind(user_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let target_user_id: i64 = target
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let target_is_active: bool = target
        .try_get("is_active")
        .map_err(|error| ApiError::internal(meta, error))?;
    ensure_can_manage_target_user(&mut transaction, &auth, target_user_id, meta).await?;

    let permission_rows = sqlx::query(
        "SELECT id, name, description FROM permissions \
         WHERE id = ANY($1) ORDER BY array_position($1::BIGINT[], id)",
    )
    .bind(&request.permission_ids)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if permission_rows.len() != request.permission_ids.len() {
        return Err(ApiError::validation(
            meta,
            "one or more permission IDs do not exist.",
            "permission_ids",
        ));
    }
    let direct_permissions = map_permissions(&permission_rows, meta)?;
    if !auth.has_role("superuser")
        && direct_permissions
            .iter()
            .any(|permission| !auth.has_permission(&permission.name))
    {
        return Err(ApiError::forbidden(meta));
    }

    let currently_can_manage =
        has_permission_for_roles(&mut transaction, target_user_id, "users:manage", meta).await?;
    let role_grants_user_management = sqlx::query_scalar::<_, bool>(
        r#"
        SELECT EXISTS (
            SELECT 1
            FROM (
                SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1
                UNION
                SELECT u.role_id FROM user_logins u
                WHERE u.id = $1 AND u.role_id IS NOT NULL
            ) assigned_roles
            JOIN role_permissions rp ON rp.role_id = assigned_roles.role_id
            JOIN permissions p ON p.id = rp.permission_id
            WHERE p.name = 'users:manage'
        )
        "#,
    )
    .bind(target_user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let direct_grants_user_management = direct_permissions
        .iter()
        .any(|permission| permission.name == "users:manage");
    if target_is_active
        && currently_can_manage
        && !role_grants_user_management
        && !direct_grants_user_management
    {
        let active_managers = count_active_users_with_permission(
            &mut transaction,
            auth.cafe_id,
            "users:manage",
            meta,
        )
        .await?;
        if active_managers <= 1 {
            return Err(ApiError::conflict(meta));
        }
    }

    sqlx::query("DELETE FROM user_permissions WHERE user_id = $1")
        .bind(target_user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "INSERT INTO user_permissions (user_id, permission_id, granted_by_user_id) \
         SELECT $1, assigned.permission_id, $3 \
         FROM UNNEST($2::BIGINT[]) AS assigned(permission_id)",
    )
    .bind(target_user_id)
    .bind(&request.permission_ids)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    auth::insert_audit_event_with_metadata(
        &mut transaction,
        auth::AuditEvent {
            cafe_id: auth.cafe_id,
            actor_user_id: Some(auth.user_id),
            event_type: "user.permissions_updated",
            resource_type: "user",
            resource_id: Some(user_hash_id),
            metadata: serde_json::json!({
                "direct_permissions": direct_permissions
                    .iter()
                    .map(|permission| &permission.name)
                    .collect::<Vec<_>>()
            }),
        },
        meta,
    )
    .await?;

    let effective_rows = sqlx::query(
        r#"
        SELECT DISTINCT p.id, p.name, p.description
        FROM permissions p
        WHERE p.id IN (
            SELECT rp.permission_id
            FROM role_permissions rp
            WHERE rp.role_id IN (
                SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1
                UNION
                SELECT u.role_id FROM user_logins u
                WHERE u.id = $1 AND u.role_id IS NOT NULL
            )
            UNION
            SELECT up.permission_id FROM user_permissions up WHERE up.user_id = $1
        )
        ORDER BY p.name
        "#,
    )
    .bind(target_user_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let permissions = map_permissions(&effective_rows, meta)?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "users").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "User permissions updated successfully.",
        UserPermissionsData {
            hash_id: user_hash_id,
            permissions,
            direct_permissions,
        },
    ))
}

fn validate_role_ids(role_ids: &[i64], meta: RequestMeta) -> Result<(), ApiError> {
    if role_ids.is_empty()
        || role_ids.len() > MAX_USER_ROLES
        || role_ids.iter().any(|id| *id <= 0)
        || role_ids.iter().copied().collect::<HashSet<_>>().len() != role_ids.len()
    {
        return Err(ApiError::validation(
            meta,
            "role_ids must contain between one and eight unique positive IDs.",
            "role_ids",
        ));
    }
    Ok(())
}

fn map_permissions(
    rows: &[sqlx::postgres::PgRow],
    meta: RequestMeta,
) -> Result<Vec<PermissionData>, ApiError> {
    rows.iter()
        .map(|row| {
            Ok(PermissionData {
                id: row
                    .try_get("id")
                    .map_err(|error| ApiError::internal(meta, error))?,
                name: row
                    .try_get("name")
                    .map_err(|error| ApiError::internal(meta, error))?,
                description: row
                    .try_get("description")
                    .map_err(|error| ApiError::internal(meta, error))?,
            })
        })
        .collect()
}

pub(super) async fn has_permission_for_roles(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: i64,
    permission: &str,
    meta: RequestMeta,
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        r#"
        SELECT EXISTS (
            SELECT 1
            FROM (
                SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1
                UNION
                SELECT u.role_id FROM user_logins u
                WHERE u.id = $1 AND u.role_id IS NOT NULL
            ) assigned_roles
            JOIN role_permissions rp ON rp.role_id = assigned_roles.role_id
            JOIN permissions p ON p.id = rp.permission_id
            WHERE p.name = $2
        ) OR EXISTS (
            SELECT 1
            FROM user_permissions up
            JOIN permissions p ON p.id = up.permission_id
            WHERE up.user_id = $1 AND p.name = $2
        )
        "#,
    )
    .bind(user_id)
    .bind(permission)
    .fetch_one(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))
}

async fn has_direct_permission(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: i64,
    permission: &str,
    meta: RequestMeta,
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS ( \
         SELECT 1 FROM user_permissions up \
         JOIN permissions p ON p.id = up.permission_id \
         WHERE up.user_id = $1 AND p.name = $2 \
     )",
    )
    .bind(user_id)
    .bind(permission)
    .fetch_one(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))
}

pub(super) async fn count_active_users_with_permission(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    permission: &str,
    meta: RequestMeta,
) -> Result<i64, ApiError> {
    sqlx::query_scalar(
        r#"
        SELECT COUNT(DISTINCT u.id)
        FROM user_logins u
        WHERE u.cafe_id = $1
          AND u.is_active = TRUE
          AND (
            EXISTS (
              SELECT 1
              FROM (
                  SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = u.id
                  UNION
                  SELECT direct_user.role_id FROM user_logins direct_user
                  WHERE direct_user.id = u.id AND direct_user.role_id IS NOT NULL
              ) assigned_roles
              JOIN role_permissions rp ON rp.role_id = assigned_roles.role_id
              JOIN permissions p ON p.id = rp.permission_id
              WHERE p.name = $2
            )
            OR EXISTS (
              SELECT 1
              FROM user_permissions up
              JOIN permissions p ON p.id = up.permission_id
              WHERE up.user_id = u.id AND p.name = $2
            )
          )
        "#,
    )
    .bind(cafe_id)
    .bind(permission)
    .fetch_one(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))
}

async fn ensure_can_manage_target_user(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    auth: &AuthContext,
    target_user_id: i64,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if auth.has_role("superuser") {
        return Ok(());
    }
    let target_roles = sqlx::query_scalar::<_, String>(
        r#"
        SELECT DISTINCT r.name
        FROM roles r
        WHERE r.id IN (
            SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1
            UNION
            SELECT u.role_id FROM user_logins u
            WHERE u.id = $1 AND u.role_id IS NOT NULL
        )
        "#,
    )
    .bind(target_user_id)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let target_permissions = sqlx::query_scalar::<_, String>(
        r#"
        SELECT DISTINCT p.name
        FROM permissions p
        WHERE p.id IN (
            SELECT rp.permission_id
            FROM role_permissions rp
            WHERE rp.role_id IN (
                SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1
                UNION
                SELECT u.role_id FROM user_logins u
                WHERE u.id = $1 AND u.role_id IS NOT NULL
            )
            UNION
            SELECT up.permission_id FROM user_permissions up WHERE up.user_id = $1
        )
        "#,
    )
    .bind(target_user_id)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    if !can_manage_target_account(auth, target_user_id, &target_roles, &target_permissions) {
        return Err(ApiError::forbidden(meta));
    }
    Ok(())
}

fn can_manage_target_account(
    auth: &AuthContext,
    target_user_id: i64,
    target_roles: &[String],
    target_permissions: &[String],
) -> bool {
    if auth.has_role("superuser") {
        return true;
    }
    let is_self = target_user_id == auth.user_id;
    for role in target_roles {
        let role_allowed = match role.as_str() {
            "superuser" => false,
            "owner" => is_self && auth.has_role("owner"),
            "admin" => auth.has_role("owner") || (is_self && auth.has_role("admin")),
            _ => rbac::can_assign_role(auth, role),
        };
        if !role_allowed {
            return false;
        }
    }
    target_permissions
        .iter()
        .all(|permission| auth.has_permission(permission))
}

fn map_user(
    row: &sqlx::postgres::PgRow,
    roles: Vec<String>,
    last_login_at: Option<DateTime<Utc>>,
    meta: RequestMeta,
) -> Result<AdminUserData, ApiError> {
    Ok(AdminUserData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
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
        phone_number: row
            .try_get("phone_number")
            .map_err(|error| ApiError::internal(meta, error))?,
        iso_code: row
            .try_get("iso_code")
            .map_err(|error| ApiError::internal(meta, error))?,
        gender: row
            .try_get("gender")
            .map_err(|error| ApiError::internal(meta, error))?,
        is_active: row
            .try_get("is_active")
            .map_err(|error| ApiError::internal(meta, error))?,
        roles,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        last_login_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> RequestMeta {
        RequestMeta {
            transaction_id: Uuid::new_v4(),
        }
    }

    #[test]
    fn role_assignments_reject_empty_duplicate_and_nonpositive_ids() {
        assert!(validate_role_ids(&[1, 2], meta()).is_ok());
        assert!(validate_role_ids(&[], meta()).is_err());
        assert!(validate_role_ids(&[1, 1], meta()).is_err());
        assert!(validate_role_ids(&[0], meta()).is_err());
    }

    fn auth_ctx(user_id: i64, role: &str, perms: &[&str]) -> AuthContext {
        AuthContext::for_test(user_id, &[role], perms)
    }

    #[test]
    fn manager_cannot_modify_owner_admin_or_higher_permission_accounts() {
        let manager = auth_ctx(10, "manager", &["users:manage", "orders:read"]);
        assert!(!can_manage_target_account(
            &manager,
            2,
            &["owner".to_owned()],
            &["users:manage".to_owned()],
        ));
        assert!(!can_manage_target_account(
            &manager,
            3,
            &["admin".to_owned()],
            &["users:manage".to_owned()],
        ));
        assert!(!can_manage_target_account(
            &manager,
            4,
            &["staff".to_owned()],
            &["financial:write".to_owned()],
        ));
        assert!(can_manage_target_account(
            &manager,
            5,
            &["staff".to_owned()],
            &["orders:read".to_owned()],
        ));
        let owner = auth_ctx(2, "owner", &["users:manage", "financial:write"]);
        assert!(can_manage_target_account(
            &owner,
            2,
            &["owner".to_owned()],
            &["users:manage".to_owned()],
        ));
        assert!(!can_manage_target_account(
            &owner,
            1,
            &["superuser".to_owned()],
            &["system:admin".to_owned()],
        ));
    }
}
