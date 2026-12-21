use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::StatusCode,
    response::Response,
    routing::{get, patch},
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use validator::Validate;

use super::super::{
    AppState, auth,
    auth::{AuditEvent, AuthContext, insert_audit_event_with_metadata, validate_payload},
    success,
};
use super::{PermissionData, RolePermissionsData, map_permissions, require_user_management};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct CreateRoleRequest {
    #[validate(length(min = 1, max = 50))]
    name: String,
    #[validate(length(max = 1000))]
    description: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct UpdateRoleRequest {
    #[validate(length(min = 1, max = 50))]
    name: Option<String>,
    #[validate(length(max = 1000))]
    description: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct CreatePermissionRequest {
    #[validate(length(min = 3, max = 100))]
    name: String,
    #[validate(length(max = 1000))]
    description: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReplacePermissionsRequest {
    #[validate(length(max = 100))]
    permission_ids: Vec<i64>,
}

#[derive(Debug, Serialize)]
struct RoleOption {
    id: i64,
    name: String,
    description: Option<String>,
    permissions: Vec<String>,
}

#[derive(Debug, Serialize)]
struct RoleData {
    id: i64,
    name: String,
    description: Option<String>,
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/admin/roles",
            get(list_assignable_roles).post(create_role),
        )
        .route(
            "/api/v1/admin/roles/{role_id}",
            patch(update_role).delete(delete_role),
        )
        .route(
            "/api/v1/admin/roles/{role_id}/permissions",
            get(get_role_permissions).put(replace_role_permissions),
        )
        .route(
            "/api/v1/admin/permissions",
            get(list_permissions).post(create_permission),
        )
}

async fn list_assignable_roles(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_user_management(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT r.id, r.name, r.description,
               COALESCE(
                   array_agg(DISTINCT p.name ORDER BY p.name)
                       FILTER (WHERE p.name IS NOT NULL),
                   ARRAY[]::text[]
               ) AS permissions
        FROM roles r
        LEFT JOIN role_permissions rp ON rp.role_id = r.id
        LEFT JOIN permissions p ON p.id = rp.permission_id
        WHERE ($1 OR r.name NOT IN ('superuser', 'owner'))
          AND ($2 OR r.name <> 'admin')
        GROUP BY r.id
        ORDER BY r.name
        "#,
    )
    .bind(auth.has_role("superuser"))
    .bind(auth.has_role("owner") || auth.has_role("superuser"))
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let roles = rows
        .iter()
        .map(|row| {
            Ok(RoleOption {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                description: row.try_get("description")?,
                permissions: row.try_get("permissions")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    let roles = roles
        .into_iter()
        .filter(|role| {
            can_assign_role(&auth, &role.name)
                && role
                    .permissions
                    .iter()
                    .all(|permission| auth.has_permission(permission))
        })
        .collect::<Vec<_>>();
    Ok(success(
        meta,
        StatusCode::OK,
        "Assignable roles retrieved successfully.",
        roles,
    ))
}

async fn list_permissions(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_user_management(&auth, meta)?;
    let rows = sqlx::query("SELECT id, name, description FROM permissions ORDER BY name")
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let permissions = map_permissions(&rows, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Permissions retrieved successfully.",
        permissions,
    ))
}

async fn get_role_permissions(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(role_id): Path<i64>,
) -> Result<Response, ApiError> {
    require_user_management(&auth, meta)?;
    let role_name = sqlx::query_scalar::<_, String>("SELECT name FROM roles WHERE id = $1")
        .bind(role_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::not_found(meta))?;
    if !can_assign_role(&auth, &role_name) {
        return Err(ApiError::forbidden(meta));
    }
    let rows = sqlx::query(
        "SELECT p.id, p.name, p.description FROM role_permissions rp \
         JOIN permissions p ON p.id = rp.permission_id \
         WHERE rp.role_id = $1 ORDER BY p.name",
    )
    .bind(role_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let permissions = map_permissions(&rows, meta)?;
    if !auth.has_role("superuser")
        && permissions
            .iter()
            .any(|permission| !auth.has_permission(&permission.name))
    {
        return Err(ApiError::forbidden(meta));
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Role permissions retrieved successfully.",
        RolePermissionsData {
            role_id,
            permissions,
        },
    ))
}

async fn create_role(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreateRoleRequest>,
) -> Result<Response, ApiError> {
    require_superuser(&auth, meta)?;
    validate_payload(&request, meta)?;
    validate_role_name(&request.name, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        "INSERT INTO roles (name, description) VALUES ($1, $2) \
         RETURNING id, name, description",
    )
    .bind(&request.name)
    .bind(&request.description)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| auth::map_write_error(meta, error))?;
    let role = RoleData {
        id: row
            .try_get("id")
            .map_err(|error| ApiError::internal(meta, error))?,
        name: row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?,
        description: row
            .try_get("description")
            .map_err(|error| ApiError::internal(meta, error))?,
    };
    insert_audit_event_with_metadata(
        &mut transaction,
        AuditEvent {
            cafe_id: auth.cafe_id,
            actor_user_id: Some(auth.user_id),
            event_type: "rbac.role_created",
            resource_type: "role",
            resource_id: None,
            metadata: serde_json::json!({"role_id": role.id, "name": role.name}),
        },
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Role created successfully.",
        role,
    ))
}

async fn update_role(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(role_id): Path<i64>,
    Json(request): Json<UpdateRoleRequest>,
) -> Result<Response, ApiError> {
    require_superuser(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.name.is_none() && request.description.is_none() {
        return Err(ApiError::validation(
            meta,
            "at least one role field must be provided.",
            "role",
        ));
    }
    if let Some(name) = request.name.as_deref() {
        validate_role_name(name, meta)?;
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let current_name =
        sqlx::query_scalar::<_, String>("SELECT name FROM roles WHERE id = $1 FOR UPDATE")
            .bind(role_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| ApiError::not_found(meta))?;
    if is_system_role(&current_name) {
        return Err(ApiError::conflict(meta));
    }
    let row = sqlx::query(
        "UPDATE roles SET name = COALESCE($1, name), \
         description = COALESCE($2, description), updated_at = NOW() \
         WHERE id = $3 RETURNING id, name, description",
    )
    .bind(&request.name)
    .bind(&request.description)
    .bind(role_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| auth::map_write_error(meta, error))?;
    let role = RoleData {
        id: row
            .try_get("id")
            .map_err(|error| ApiError::internal(meta, error))?,
        name: row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?,
        description: row
            .try_get("description")
            .map_err(|error| ApiError::internal(meta, error))?,
    };
    insert_audit_event_with_metadata(
        &mut transaction,
        AuditEvent {
            cafe_id: auth.cafe_id,
            actor_user_id: Some(auth.user_id),
            event_type: "rbac.role_updated",
            resource_type: "role",
            resource_id: None,
            metadata: serde_json::json!({"role_id": role.id, "name": role.name}),
        },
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
        "Role updated successfully.",
        role,
    ))
}

async fn delete_role(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(role_id): Path<i64>,
) -> Result<Response, ApiError> {
    require_superuser(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    auth::acquire_user_access_lock(&mut transaction, meta).await?;
    let role_name =
        sqlx::query_scalar::<_, String>("SELECT name FROM roles WHERE id = $1 FOR UPDATE")
            .bind(role_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| ApiError::not_found(meta))?;
    if is_system_role(&role_name) {
        return Err(ApiError::conflict(meta));
    }
    let is_assigned = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM user_roles WHERE role_id = $1) \
         OR EXISTS (SELECT 1 FROM user_logins WHERE role_id = $1)",
    )
    .bind(role_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if is_assigned {
        return Err(ApiError::conflict(meta));
    }
    sqlx::query("DELETE FROM roles WHERE id = $1")
        .bind(role_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event_with_metadata(
        &mut transaction,
        AuditEvent {
            cafe_id: auth.cafe_id,
            actor_user_id: Some(auth.user_id),
            event_type: "rbac.role_deleted",
            resource_type: "role",
            resource_id: None,
            metadata: serde_json::json!({"role_id": role_id, "name": role_name}),
        },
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
        "Role deleted successfully.",
        serde_json::json!({"role_id": role_id}),
    ))
}

async fn replace_role_permissions(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(role_id): Path<i64>,
    Json(request): Json<ReplacePermissionsRequest>,
) -> Result<Response, ApiError> {
    require_superuser(&auth, meta)?;
    validate_payload(&request, meta)?;
    validate_permission_ids(&request.permission_ids, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    auth::acquire_user_access_lock(&mut transaction, meta).await?;
    let role_name =
        sqlx::query_scalar::<_, String>("SELECT name FROM roles WHERE id = $1 FOR UPDATE")
            .bind(role_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| ApiError::not_found(meta))?;
    if role_name == "superuser" {
        return Err(ApiError::conflict(meta));
    }
    let permission_rows = sqlx::query(
        "SELECT id, name, description FROM permissions \
         WHERE id = ANY($1) ORDER BY name",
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
    if is_system_role(&role_name) && permission_rows.is_empty() {
        return Err(ApiError::validation(
            meta,
            "built-in roles must retain at least one permission.",
            "permission_ids",
        ));
    }
    let permissions = map_permissions(&permission_rows, meta)?;
    let currently_grants_user_management = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS ( \
             SELECT 1 FROM role_permissions rp \
             JOIN permissions p ON p.id = rp.permission_id \
             WHERE rp.role_id = $1 AND p.name = 'users:manage' \
         )",
    )
    .bind(role_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let will_grant_user_management = permissions
        .iter()
        .any(|permission| permission.name == "users:manage");
    if currently_grants_user_management && !will_grant_user_management {
        let would_orphan_manager = sqlx::query_scalar::<_, bool>(
            r#"
            SELECT EXISTS (
                SELECT 1
                FROM user_logins u
                WHERE u.is_active = TRUE
                  AND EXISTS (
                      SELECT 1
                      FROM (
                          SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = u.id
                          UNION
                          SELECT direct_user.role_id FROM user_logins direct_user
                          WHERE direct_user.id = u.id AND direct_user.role_id IS NOT NULL
                      ) assigned_roles
                      WHERE assigned_roles.role_id = $1
                  )
                      AND NOT EXISTS (
                          SELECT 1
                          FROM user_permissions up
                          JOIN permissions p ON p.id = up.permission_id
                          WHERE up.user_id = u.id AND p.name = 'users:manage'
                      )
                  AND NOT EXISTS (
                      SELECT 1
                      FROM (
                          SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = u.id
                          UNION
                          SELECT direct_user.role_id FROM user_logins direct_user
                          WHERE direct_user.id = u.id AND direct_user.role_id IS NOT NULL
                      ) other_roles
                      JOIN role_permissions rp ON rp.role_id = other_roles.role_id
                      JOIN permissions p ON p.id = rp.permission_id
                      WHERE other_roles.role_id <> $1 AND p.name = 'users:manage'
                  )
            )
            "#,
        )
        .bind(role_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        if would_orphan_manager {
            return Err(ApiError::conflict(meta));
        }
    }
    sqlx::query("DELETE FROM role_permissions WHERE role_id = $1")
        .bind(role_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission_id) \
         SELECT $1, assigned.permission_id \
         FROM UNNEST($2::BIGINT[]) AS assigned(permission_id)",
    )
    .bind(role_id)
    .bind(&request.permission_ids)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query("UPDATE roles SET updated_at = NOW() WHERE id = $1")
        .bind(role_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event_with_metadata(
        &mut transaction,
        AuditEvent {
            cafe_id: auth.cafe_id,
            actor_user_id: Some(auth.user_id),
            event_type: "rbac.role_permissions_replaced",
            resource_type: "role",
            resource_id: None,
            metadata: serde_json::json!({
                "role_id": role_id,
                "permissions": permissions.iter().map(|permission| &permission.name).collect::<Vec<_>>()
            }),
        },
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
        "Role permissions updated successfully.",
        RolePermissionsData {
            role_id,
            permissions,
        },
    ))
}

async fn create_permission(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreatePermissionRequest>,
) -> Result<Response, ApiError> {
    require_superuser(&auth, meta)?;
    validate_payload(&request, meta)?;
    validate_permission_name(&request.name, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    auth::acquire_user_access_lock(&mut transaction, meta).await?;
    let row = sqlx::query(
        "INSERT INTO permissions (name, description) VALUES ($1, $2) \
         RETURNING id, name, description",
    )
    .bind(&request.name)
    .bind(&request.description)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| auth::map_write_error(meta, error))?;
    let permission = PermissionData {
        id: row
            .try_get("id")
            .map_err(|error| ApiError::internal(meta, error))?,
        name: row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?,
        description: row
            .try_get("description")
            .map_err(|error| ApiError::internal(meta, error))?,
    };
    sqlx::query(
        r#"
        INSERT INTO role_permissions (role_id, permission_id)
        SELECT r.id, $1
        FROM roles r
        WHERE r.name IN ('superuser', 'admin', 'owner')
           OR (r.name = 'manager' AND $2 <> 'api_keys:manage')
        ON CONFLICT (role_id, permission_id) DO NOTHING
        "#,
    )
    .bind(permission.id)
    .bind(&permission.name)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event_with_metadata(
        &mut transaction,
        AuditEvent {
            cafe_id: auth.cafe_id,
            actor_user_id: Some(auth.user_id),
            event_type: "rbac.permission_created",
            resource_type: "permission",
            resource_id: None,
            metadata: serde_json::json!({"permission_id": permission.id, "name": permission.name}),
        },
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Permission created successfully.",
        permission,
    ))
}

fn require_superuser(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_role("superuser") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn is_system_role(role_name: &str) -> bool {
    matches!(
        role_name,
        "superuser" | "admin" | "owner" | "manager" | "waiter" | "cashier" | "chef" | "staff"
    )
}

fn validate_role_name(name: &str, meta: RequestMeta) -> Result<(), ApiError> {
    let valid = !name.is_empty()
        && !is_system_role(name)
        && name.bytes().enumerate().all(|(index, byte)| match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'_' => index > 0 || byte.is_ascii_lowercase(),
            _ => false,
        });
    if valid {
        Ok(())
    } else {
        Err(ApiError::validation(
            meta,
            "role name must be a lowercase identifier and cannot use a reserved role name.",
            "name",
        ))
    }
}

fn validate_permission_name(name: &str, meta: RequestMeta) -> Result<(), ApiError> {
    let valid_identifier = |value: &str| {
        let mut bytes = value.bytes();
        bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
            && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    };
    let valid = name.split_once(':').is_some_and(|(resource, action)| {
        !action.contains(':') && valid_identifier(resource) && valid_identifier(action)
    });
    if valid {
        Ok(())
    } else {
        Err(ApiError::validation(
            meta,
            "permission name must use the resource:action format.",
            "name",
        ))
    }
}

pub(super) fn validate_permission_ids(
    permission_ids: &[i64],
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if permission_ids.len() > 100
        || permission_ids.iter().any(|id| *id <= 0)
        || permission_ids
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != permission_ids.len()
    {
        return Err(ApiError::validation(
            meta,
            "permission_ids must contain up to 100 unique positive IDs.",
            "permission_ids",
        ));
    }
    Ok(())
}

pub(super) fn can_assign_role(auth: &AuthContext, role_name: &str) -> bool {
    match role_name {
        "superuser" | "owner" => auth.has_role("superuser"),
        "admin" => auth.has_role("superuser") || auth.has_role("owner"),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn meta() -> RequestMeta {
        RequestMeta {
            transaction_id: Uuid::new_v4(),
        }
    }

    #[test]
    fn role_names_are_safe_and_cannot_replace_builtin_roles() {
        assert!(validate_role_name("shift_lead", meta()).is_ok());
        assert!(validate_role_name("manager", meta()).is_err());
        assert!(validate_role_name("1manager", meta()).is_err());
        assert!(validate_role_name("Shift Lead", meta()).is_err());
    }

    #[test]
    fn permission_names_follow_resource_action_format() {
        assert!(validate_permission_name("orders:read", meta()).is_ok());
        assert!(validate_permission_name("custom_scope:manage_v2", meta()).is_ok());
        assert!(validate_permission_name("orders", meta()).is_err());
        assert!(validate_permission_name("orders::read", meta()).is_err());
        assert!(validate_permission_name("Orders:read", meta()).is_err());
    }

    #[test]
    fn permission_replacements_allow_empty_but_reject_invalid_ids() {
        assert!(validate_permission_ids(&[], meta()).is_ok());
        assert!(validate_permission_ids(&[1, 2], meta()).is_ok());
        assert!(validate_permission_ids(&[1, 1], meta()).is_err());
        assert!(validate_permission_ids(&[-1], meta()).is_err());
    }
}
