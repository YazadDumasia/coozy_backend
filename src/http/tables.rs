use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, put},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;
use validator::Validate;

use super::{
    AppState,
    auth::{AuthContext, authenticate, insert_audit_event, validate_payload},
    success,
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct CreateTableRequest {
    #[validate(length(min = 1, max = 100))]
    table_label: Option<String>,
    #[validate(length(min = 1, max = 50))]
    table_no: String,
    #[validate(length(max = 20))]
    color_value: Option<String>,
    #[validate(range(min = 1, max = 100))]
    nos_of_chairs: i32,
    position: Option<i32>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct UpdateTableRequest {
    #[validate(length(min = 1, max = 100))]
    table_label: Option<String>,
    #[validate(length(min = 1, max = 50))]
    table_no: Option<String>,
    #[validate(length(max = 20))]
    color_value: Option<String>,
    #[validate(range(min = 1, max = 100))]
    nos_of_chairs: Option<i32>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReorderTablesRequest {
    #[validate(length(min = 1, max = 500))]
    table_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize)]
struct TableData {
    hash_id: Uuid,
    table_label: Option<String>,
    table_no: String,
    color_value: Option<String>,
    sort_order_index: i32,
    nos_of_chairs: i32,
    is_active: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/tables", get(list_tables).post(create_table))
        .route(
            "/api/v1/tables/{table_id}",
            put(update_table).delete(delete_table),
        )
        .route("/api/v1/tables/reorder", put(reorder_tables))
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_read(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("tables:read") || auth.has_permission("tables:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_write(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("tables:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn list_tables(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT hash_id, table_label, table_no, color_value, sort_order_index,
               nos_of_chairs, is_active, created_at, updated_at
        FROM table_info
        WHERE cafe_id = $1
        ORDER BY sort_order_index ASC, table_no ASC
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let tables = map_tables(rows, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Tables retrieved successfully.",
        tables,
    ))
}

async fn create_table(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreateTableRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let position = if let Some(position) = request.position {
        position
    } else {
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MAX(sort_order_index), -1)::BIGINT + 1 \
             FROM table_info WHERE cafe_id = $1",
        )
        .bind(auth.cafe_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .clamp(0, i32::MAX as i64) as i32
    };
    let row = sqlx::query(
        r#"
        INSERT INTO table_info
            (cafe_id, table_label, table_no, color_value, sort_order_index,
             nos_of_chairs, created_by, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $7)
        RETURNING hash_id, table_label, table_no, color_value, sort_order_index,
                  nos_of_chairs, is_active, created_at, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.table_label)
    .bind(&request.table_no)
    .bind(&request.color_value)
    .bind(position)
    .bind(request.nos_of_chairs)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| map_table_write_error(meta, error))?;
    let hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "table.created",
        "table",
        Some(hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let table = map_table(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Table created successfully.",
        table,
    ))
}

async fn update_table(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(table_id): Path<Uuid>,
    Json(request): Json<UpdateTableRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM table_info WHERE hash_id = $1 AND cafe_id = $2 FOR UPDATE",
    )
    .bind(table_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let row = sqlx::query(
        r#"
        UPDATE table_info
        SET table_label = COALESCE($1, table_label),
            table_no = COALESCE($2, table_no),
            color_value = COALESCE($3, color_value),
            nos_of_chairs = COALESCE($4, nos_of_chairs),
            is_active = COALESCE($5, is_active),
            updated_by = $6,
            updated_at = NOW()
        WHERE id = $7
        RETURNING hash_id, table_label, table_no, color_value, sort_order_index,
                  nos_of_chairs, is_active, created_at, updated_at
        "#,
    )
    .bind(&request.table_label)
    .bind(&request.table_no)
    .bind(&request.color_value)
    .bind(request.nos_of_chairs)
    .bind(request.is_active)
    .bind(auth.user_id)
    .bind(existing)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| map_table_write_error(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "table.updated",
        "table",
        Some(table_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let table = map_table(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Table updated successfully.",
        table,
    ))
}

async fn delete_table(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(table_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let result = sqlx::query(
        "UPDATE table_info SET is_active = FALSE, updated_by = $1, updated_at = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3",
    )
    .bind(auth.user_id)
    .bind(table_id)
    .bind(auth.cafe_id)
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
        "table.deleted",
        "table",
        Some(table_id),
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
        "Table deleted successfully.",
        Option::<()>::None,
    ))
}

async fn reorder_tables(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ReorderTablesRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut unique = std::collections::HashSet::new();
    if request.table_ids.iter().any(|id| !unique.insert(*id)) {
        return Err(ApiError::validation(
            meta,
            "table_ids must contain unique table identifiers.",
            "table_ids",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let updated = sqlx::query(
        r#"
        WITH requested AS (
            SELECT hash_id, (ordinality - 1)::INTEGER AS sort_order_index
            FROM unnest($1::UUID[]) WITH ORDINALITY AS item(hash_id, ordinality)
        )
        UPDATE table_info AS table_row
        SET sort_order_index = requested.sort_order_index,
            updated_by = $2,
            updated_at = NOW()
        FROM requested
        WHERE table_row.hash_id = requested.hash_id
          AND table_row.cafe_id = $3
        "#,
    )
    .bind(&request.table_ids)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if updated.rows_affected() != request.table_ids.len() as u64 {
        return Err(ApiError::conflict(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "table.reordered",
        "table",
        None,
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
        "Tables reordered successfully.",
        Option::<()>::None,
    ))
}

fn map_tables(
    rows: Vec<sqlx::postgres::PgRow>,
    meta: RequestMeta,
) -> Result<Vec<TableData>, ApiError> {
    rows.iter().map(|row| map_table(row, meta)).collect()
}

fn map_table(row: &sqlx::postgres::PgRow, meta: RequestMeta) -> Result<TableData, ApiError> {
    Ok(TableData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        table_label: row
            .try_get("table_label")
            .map_err(|error| ApiError::internal(meta, error))?,
        table_no: row
            .try_get("table_no")
            .map_err(|error| ApiError::internal(meta, error))?,
        color_value: row
            .try_get("color_value")
            .map_err(|error| ApiError::internal(meta, error))?,
        sort_order_index: row
            .try_get("sort_order_index")
            .map_err(|error| ApiError::internal(meta, error))?,
        nos_of_chairs: row
            .try_get("nos_of_chairs")
            .map_err(|error| ApiError::internal(meta, error))?,
        is_active: row
            .try_get("is_active")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

fn map_table_write_error(meta: RequestMeta, error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|database_error| database_error.code().as_deref() == Some("23505"))
    {
        ApiError::conflict(meta)
    } else {
        ApiError::internal(meta, error)
    }
}
