use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{delete, get, patch, put},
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
struct WaitlistRequest {
    #[validate(length(min = 1, max = 150))]
    guest_name: String,
    #[validate(range(min = 1, max = 100))]
    party_size: i32,
    #[validate(length(max = 30))]
    phone_number: Option<String>,
    seating_preference: Option<String>,
    #[validate(length(max = 4000))]
    notes: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct WaitlistStatusRequest {
    status: String,
}

#[derive(Debug, Serialize)]
struct WaitlistData {
    hash_id: Uuid,
    guest_name: String,
    party_size: i32,
    phone_number: Option<String>,
    seating_preference: String,
    notes: Option<String>,
    status: String,
    assigned_table_hash_id: Option<Uuid>,
    assigned_table_name: Option<String>,
    joined_at: DateTime<Utc>,
    seated_at: Option<DateTime<Utc>>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/waitlist", get(list_waitlist).post(create_waitlist))
        .route("/api/v1/waitlist/{waitlist_id}", put(update_waitlist))
        .route("/api/v1/waitlist/{waitlist_id}/seat", patch(seat_waitlist))
        .route(
            "/api/v1/waitlist/{waitlist_id}/status",
            patch(update_waitlist_status),
        )
        .route("/api/v1/waitlist/history", delete(clear_waitlist_history))
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_read(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("waitlist:write") || auth.has_permission("tables:read") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_write(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("waitlist:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn list_waitlist(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT w.hash_id, w.guest_name, w.party_size, w.phone_number,
               w.seating_preference, w.notes, w.status,
               t.hash_id AS assigned_table_hash_id, w.assigned_table_name,
               w.joined_at, w.seated_at
        FROM walk_in_waitlist w
        LEFT JOIN table_info t ON t.id = w.assigned_table_id
        WHERE w.cafe_id = $1
        ORDER BY w.joined_at ASC
        LIMIT 500
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let entries = rows
        .iter()
        .map(|row| map_waitlist(row, meta))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Waitlist retrieved successfully.",
        entries,
    ))
}

async fn create_waitlist(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<WaitlistRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let preference = request.seating_preference.as_deref().unwrap_or("any");
    validate_preference(preference, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO walk_in_waitlist
            (cafe_id, guest_name, party_size, phone_number, seating_preference,
             notes, status, created_by, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, 'waiting', $7, $7)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.guest_name)
    .bind(request.party_size)
    .bind(&request.phone_number)
    .bind(preference)
    .bind(&request.notes)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "waitlist.created",
        "waitlist",
        Some(hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let entry = fetch_waitlist(&state.pool, auth.cafe_id, hash_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Waitlist entry created successfully.",
        entry,
    ))
}

async fn update_waitlist(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(waitlist_id): Path<Uuid>,
    Json(request): Json<WaitlistRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let preference = request.seating_preference.as_deref().unwrap_or("any");
    validate_preference(preference, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let result = sqlx::query(
        "UPDATE walk_in_waitlist SET guest_name = $1, party_size = $2, \
         phone_number = $3, seating_preference = $4, notes = $5, \
         modification_date = NOW(), updated_by = $6 \
         WHERE hash_id = $7 AND cafe_id = $8",
    )
    .bind(&request.guest_name)
    .bind(request.party_size)
    .bind(&request.phone_number)
    .bind(preference)
    .bind(&request.notes)
    .bind(auth.user_id)
    .bind(waitlist_id)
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
        "waitlist.updated",
        "waitlist",
        Some(waitlist_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let entry = fetch_waitlist(&state.pool, auth.cafe_id, waitlist_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Waitlist entry updated successfully.",
        entry,
    ))
}

#[derive(Debug, Deserialize)]
struct SeatWaitlistRequest {
    table_hash_id: Uuid,
}

async fn seat_waitlist(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(waitlist_id): Path<Uuid>,
    Json(request): Json<SeatWaitlistRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let table = sqlx::query(
        "SELECT id, table_label, table_no FROM table_info \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_active = TRUE FOR UPDATE",
    )
    .bind(request.table_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::conflict(meta))?;
    let table_id: i64 = table
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let table_name = table
        .try_get::<Option<String>, _>("table_label")
        .ok()
        .flatten()
        .or_else(|| {
            table
                .try_get::<Option<String>, _>("table_no")
                .ok()
                .flatten()
        })
        .unwrap_or_else(|| "Table".to_owned());
    let result = sqlx::query(
        "UPDATE walk_in_waitlist SET status = 'seated', assigned_table_id = $1, \
         assigned_table_name = $2, seated_at = NOW(), modification_date = NOW(), \
         updated_by = $3 WHERE hash_id = $4 AND cafe_id = $5",
    )
    .bind(table_id)
    .bind(table_name)
    .bind(auth.user_id)
    .bind(waitlist_id)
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
        "waitlist.seated",
        "waitlist",
        Some(waitlist_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let entry = fetch_waitlist(&state.pool, auth.cafe_id, waitlist_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Waitlist guest seated successfully.",
        entry,
    ))
}

async fn update_waitlist_status(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(waitlist_id): Path<Uuid>,
    Json(request): Json<WaitlistStatusRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_waitlist_status(&request.status, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let result = sqlx::query(
        "UPDATE walk_in_waitlist SET status = $1, modification_date = NOW(), updated_by = $2 \
         WHERE hash_id = $3 AND cafe_id = $4",
    )
    .bind(&request.status)
    .bind(auth.user_id)
    .bind(waitlist_id)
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
        "waitlist.status_updated",
        "waitlist",
        Some(waitlist_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let entry = fetch_waitlist(&state.pool, auth.cafe_id, waitlist_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Waitlist status updated successfully.",
        entry,
    ))
}

async fn clear_waitlist_history(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "DELETE FROM walk_in_waitlist WHERE cafe_id = $1 \
         AND status IN ('completed', 'cancelled', 'no_show')",
    )
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "waitlist.history_cleared",
        "waitlist",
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
        "Waitlist history cleared successfully.",
        Option::<()>::None,
    ))
}

async fn fetch_waitlist(
    pool: &sqlx::PgPool,
    cafe_id: i64,
    waitlist_id: Uuid,
    meta: RequestMeta,
) -> Result<WaitlistData, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT w.hash_id, w.guest_name, w.party_size, w.phone_number,
               w.seating_preference, w.notes, w.status,
               t.hash_id AS assigned_table_hash_id, w.assigned_table_name,
               w.joined_at, w.seated_at
        FROM walk_in_waitlist w
        LEFT JOIN table_info t ON t.id = w.assigned_table_id
        WHERE w.hash_id = $1 AND w.cafe_id = $2
        "#,
    )
    .bind(waitlist_id)
    .bind(cafe_id)
    .fetch_one(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    map_waitlist(&row, meta)
}

fn map_waitlist(row: &sqlx::postgres::PgRow, meta: RequestMeta) -> Result<WaitlistData, ApiError> {
    Ok(WaitlistData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        guest_name: row
            .try_get("guest_name")
            .map_err(|error| ApiError::internal(meta, error))?,
        party_size: row
            .try_get("party_size")
            .map_err(|error| ApiError::internal(meta, error))?,
        phone_number: row
            .try_get("phone_number")
            .map_err(|error| ApiError::internal(meta, error))?,
        seating_preference: row
            .try_get("seating_preference")
            .map_err(|error| ApiError::internal(meta, error))?,
        notes: row
            .try_get("notes")
            .map_err(|error| ApiError::internal(meta, error))?,
        status: row
            .try_get("status")
            .map_err(|error| ApiError::internal(meta, error))?,
        assigned_table_hash_id: row
            .try_get("assigned_table_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        assigned_table_name: row
            .try_get("assigned_table_name")
            .map_err(|error| ApiError::internal(meta, error))?,
        joined_at: row
            .try_get("joined_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        seated_at: row
            .try_get("seated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

fn validate_preference(preference: &str, meta: RequestMeta) -> Result<(), ApiError> {
    if matches!(
        preference,
        "any" | "indoor" | "outdoor" | "window" | "quiet"
    ) {
        Ok(())
    } else {
        Err(ApiError::validation(
            meta,
            "seating_preference is not supported.",
            "seating_preference",
        ))
    }
}

fn validate_waitlist_status(status: &str, meta: RequestMeta) -> Result<(), ApiError> {
    if matches!(
        status,
        "waiting" | "notified" | "seated" | "completed" | "cancelled" | "no_show"
    ) {
        Ok(())
    } else {
        Err(ApiError::validation(
            meta,
            "status is not a valid waitlist state.",
            "status",
        ))
    }
}
