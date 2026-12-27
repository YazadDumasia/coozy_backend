use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;
use validator::Validate;

use super::{
    AppState,
    auth::{AuthContext, authenticate, insert_audit_event, validate_payload},
    success,
    validation::{trim_non_empty, validate_non_negative_decimal, validate_positive_decimal},
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize)]
struct ListShiftsQuery {
    status: Option<String>,
    mine_only: Option<bool>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct OpenShiftRequest {
    opening_cash: Decimal,
    #[validate(length(max = 500))]
    notes: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct CashDrawerMovementRequest {
    #[validate(length(min = 1, max = 20))]
    movement_type: String,
    amount: Decimal,
    #[validate(length(min = 1, max = 500))]
    reason: String,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct CloseShiftRequest {
    closing_cash: Decimal,
    #[validate(length(max = 500))]
    notes: Option<String>,
}

#[derive(Debug, Serialize)]
struct CashMovementData {
    hash_id: Uuid,
    movement_type: String,
    amount: Decimal,
    reason: String,
    created_by_hash_id: Option<Uuid>,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct ShiftData {
    hash_id: Uuid,
    opened_by_hash_id: Uuid,
    opened_by_username: String,
    closed_by_hash_id: Option<Uuid>,
    status: String,
    opening_cash: Decimal,
    cash_sales: Decimal,
    cash_refunds: Decimal,
    cash_in_total: Decimal,
    cash_out_total: Decimal,
    expected_cash: Decimal,
    closing_cash: Option<Decimal>,
    variance_amount: Option<Decimal>,
    notes: Option<String>,
    opened_at: DateTime<Utc>,
    closed_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
    movements: Vec<CashMovementData>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShiftReconciliation {
    expected_cash: Decimal,
    variance_amount: Option<Decimal>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/shifts", get(list_shifts))
        .route("/api/v1/shifts/current", get(get_current_shift))
        .route("/api/v1/shifts/open", post(open_shift))
        .route("/api/v1/shifts/{shift_id}", get(get_shift))
        .route(
            "/api/v1/shifts/{shift_id}/movements",
            post(record_cash_movement),
        )
        .route("/api/v1/shifts/{shift_id}/close", post(close_shift))
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_shift_read(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("invoices:read")
        || auth.has_permission("invoices:write")
        || auth.has_permission("financial:write")
        || auth.has_permission("settings:read")
        || auth.has_permission("system:admin")
    {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_shift_write(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("invoices:write")
        || auth.has_permission("financial:write")
        || auth.has_permission("system:admin")
    {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn can_manage_shift(auth: &AuthContext, opened_by_id: i64) -> bool {
    opened_by_id == auth.user_id
        || auth.has_permission("system:admin")
        || auth.has_permission("users:manage")
}

fn compute_shift_reconciliation(
    opening_cash: Decimal,
    cash_sales: Decimal,
    cash_refunds: Decimal,
    cash_in_total: Decimal,
    cash_out_total: Decimal,
    closing_cash: Option<Decimal>,
) -> ShiftReconciliation {
    let raw_expected = opening_cash + cash_sales - cash_refunds + cash_in_total - cash_out_total;
    let expected_cash = raw_expected.max(Decimal::ZERO).round_dp(2);
    let variance_amount = closing_cash.map(|actual| (actual - expected_cash).round_dp(2));
    ShiftReconciliation {
        expected_cash,
        variance_amount,
    }
}

async fn compute_cash_flows_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    opened_by: i64,
    opened_at: DateTime<Utc>,
    end_at: DateTime<Utc>,
    meta: RequestMeta,
) -> Result<(Decimal, Decimal), ApiError> {
    let row = sqlx::query(
        r#"
        SELECT
            COALESCE(SUM(pt.amount) FILTER (
                WHERE pt.payment_status = 'success'
                  AND LOWER(COALESCE(pt.payment_method_name, '')) LIKE '%cash%'
            ), 0)::NUMERIC(12,2) AS cash_sales,
            COALESCE(SUM(pt.amount) FILTER (
                WHERE pt.payment_status = 'refunded'
                  AND (
                      LOWER(COALESCE(pt.payment_method_name, '')) LIKE '%cash%'
                      OR LOWER(COALESCE(i.payment_method_name, '')) LIKE '%cash%'
                  )
            ), 0)::NUMERIC(12,2) AS cash_refunds
        FROM payment_transactions pt
        JOIN invoices i ON i.id = pt.invoice_id
        WHERE pt.cafe_id = $1
          AND i.created_by = $2
          AND pt.created_at >= $3
          AND pt.created_at <= $4
        "#,
    )
    .bind(cafe_id)
    .bind(opened_by)
    .bind(opened_at)
    .bind(end_at)
    .fetch_one(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let cash_sales: Decimal = row
        .try_get("cash_sales")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cash_refunds: Decimal = row
        .try_get("cash_refunds")
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok((cash_sales, cash_refunds))
}

async fn fetch_shift_movements(
    pool: &sqlx::PgPool,
    cafe_id: i64,
    shift_id: i64,
    meta: RequestMeta,
) -> Result<Vec<CashMovementData>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT m.hash_id, m.movement_type, m.amount, m.reason,
               ul.hash_id AS created_by_hash_id, m.created_at
        FROM cash_drawer_movements m
        LEFT JOIN user_logins ul ON ul.id = m.created_by
        WHERE m.cafe_id = $1 AND m.shift_id = $2
        ORDER BY m.created_at DESC, m.id DESC
        "#,
    )
    .bind(cafe_id)
    .bind(shift_id)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mut movements = Vec::with_capacity(rows.len());
    for row in rows {
        movements.push(CashMovementData {
            hash_id: row
                .try_get("hash_id")
                .map_err(|error| ApiError::internal(meta, error))?,
            movement_type: row
                .try_get("movement_type")
                .map_err(|error| ApiError::internal(meta, error))?,
            amount: row
                .try_get("amount")
                .map_err(|error| ApiError::internal(meta, error))?,
            reason: row
                .try_get("reason")
                .map_err(|error| ApiError::internal(meta, error))?,
            created_by_hash_id: row
                .try_get("created_by_hash_id")
                .map_err(|error| ApiError::internal(meta, error))?,
            created_at: row
                .try_get("created_at")
                .map_err(|error| ApiError::internal(meta, error))?,
        });
    }
    Ok(movements)
}

async fn build_shift_data(
    pool: &sqlx::PgPool,
    cafe_id: i64,
    row: &sqlx::postgres::PgRow,
    include_movements: bool,
    meta: RequestMeta,
) -> Result<ShiftData, ApiError> {
    let shift_id: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let opened_by: i64 = row
        .try_get("opened_by")
        .map_err(|error| ApiError::internal(meta, error))?;
    let status: String = row
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    let opening_cash: Decimal = row
        .try_get("opening_cash")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cash_in_total: Decimal = row
        .try_get("cash_in_total")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cash_out_total: Decimal = row
        .try_get("cash_out_total")
        .map_err(|error| ApiError::internal(meta, error))?;
    let opened_at: DateTime<Utc> = row
        .try_get("opened_at")
        .map_err(|error| ApiError::internal(meta, error))?;
    let closed_at: Option<DateTime<Utc>> = row
        .try_get("closed_at")
        .map_err(|error| ApiError::internal(meta, error))?;
    let closing_cash: Option<Decimal> = row
        .try_get("closing_cash")
        .map_err(|error| ApiError::internal(meta, error))?;

    let mut tx = pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let end_at = closed_at.unwrap_or_else(Utc::now);
    let (cash_sales, cash_refunds) =
        compute_cash_flows_tx(&mut tx, cafe_id, opened_by, opened_at, end_at, meta).await?;
    tx.commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    let reconciled = compute_shift_reconciliation(
        opening_cash,
        cash_sales,
        cash_refunds,
        cash_in_total,
        cash_out_total,
        closing_cash,
    );
    let persisted_expected: Decimal = row
        .try_get("expected_cash")
        .map_err(|error| ApiError::internal(meta, error))?;
    let persisted_variance: Option<Decimal> = row
        .try_get("variance_amount")
        .map_err(|error| ApiError::internal(meta, error))?;
    let (expected_cash, variance_amount) = if status == "closed" {
        (persisted_expected, persisted_variance)
    } else {
        (reconciled.expected_cash, None)
    };
    let movements = if include_movements {
        fetch_shift_movements(pool, cafe_id, shift_id, meta).await?
    } else {
        Vec::new()
    };

    Ok(ShiftData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        opened_by_hash_id: row
            .try_get("opened_by_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        opened_by_username: row
            .try_get("opened_by_username")
            .map_err(|error| ApiError::internal(meta, error))?,
        closed_by_hash_id: row
            .try_get("closed_by_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        status,
        opening_cash,
        cash_sales,
        cash_refunds,
        cash_in_total,
        cash_out_total,
        expected_cash,
        closing_cash,
        variance_amount,
        notes: row
            .try_get("notes")
            .map_err(|error| ApiError::internal(meta, error))?,
        opened_at,
        closed_at,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        movements,
    })
}

async fn list_shifts(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<ListShiftsQuery>,
) -> Result<Response, ApiError> {
    require_shift_read(&auth, meta)?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    if let Some(ref status) = query.status
        && !matches!(status.trim(), "open" | "closed")
    {
        return Err(ApiError::validation(
            meta,
            "status must be 'open' or 'closed'.",
            "status",
        ));
    }
    let mine_only = query.mine_only.unwrap_or(false)
        || (!auth.has_permission("system:admin") && !auth.has_permission("users:manage"));
    let rows = sqlx::query(
        r#"
        SELECT s.id, s.hash_id, s.opened_by,
               ou.hash_id AS opened_by_hash_id, ou.username AS opened_by_username,
               cu.hash_id AS closed_by_hash_id,
               s.status, s.opening_cash, s.expected_cash, s.closing_cash, s.variance_amount,
               s.cash_in_total, s.cash_out_total, s.notes, s.opened_at, s.closed_at, s.updated_at
        FROM pos_shifts s
        JOIN user_logins ou ON ou.id = s.opened_by
        LEFT JOIN user_logins cu ON cu.id = s.closed_by
        WHERE s.cafe_id = $1
          AND ($2::text IS NULL OR s.status = $2)
          AND ($3 = FALSE OR s.opened_by = $4)
        ORDER BY s.opened_at DESC, s.id DESC
        LIMIT $5
        "#,
    )
    .bind(auth.cafe_id)
    .bind(
        query
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    )
    .bind(mine_only)
    .bind(auth.user_id)
    .bind(limit)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mut shifts = Vec::with_capacity(rows.len());
    for row in &rows {
        shifts.push(build_shift_data(&state.pool, auth.cafe_id, row, false, meta).await?);
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Shifts retrieved successfully.",
        shifts,
    ))
}

async fn get_current_shift(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_shift_read(&auth, meta)?;
    let row = sqlx::query(
        r#"
        SELECT s.id, s.hash_id, s.opened_by,
               ou.hash_id AS opened_by_hash_id, ou.username AS opened_by_username,
               cu.hash_id AS closed_by_hash_id,
               s.status, s.opening_cash, s.expected_cash, s.closing_cash, s.variance_amount,
               s.cash_in_total, s.cash_out_total, s.notes, s.opened_at, s.closed_at, s.updated_at
        FROM pos_shifts s
        JOIN user_logins ou ON ou.id = s.opened_by
        LEFT JOIN user_logins cu ON cu.id = s.closed_by
        WHERE s.cafe_id = $1 AND s.opened_by = $2 AND s.status = 'open'
        LIMIT 1
        "#,
    )
    .bind(auth.cafe_id)
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let shift = build_shift_data(&state.pool, auth.cafe_id, &row, true, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Current shift retrieved successfully.",
        shift,
    ))
}

async fn get_shift(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(shift_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_shift_read(&auth, meta)?;
    let row = sqlx::query(
        r#"
        SELECT s.id, s.hash_id, s.opened_by,
               ou.hash_id AS opened_by_hash_id, ou.username AS opened_by_username,
               cu.hash_id AS closed_by_hash_id,
               s.status, s.opening_cash, s.expected_cash, s.closing_cash, s.variance_amount,
               s.cash_in_total, s.cash_out_total, s.notes, s.opened_at, s.closed_at, s.updated_at
        FROM pos_shifts s
        JOIN user_logins ou ON ou.id = s.opened_by
        LEFT JOIN user_logins cu ON cu.id = s.closed_by
        WHERE s.cafe_id = $1 AND s.hash_id = $2
        "#,
    )
    .bind(auth.cafe_id)
    .bind(shift_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let opened_by: i64 = row
        .try_get("opened_by")
        .map_err(|error| ApiError::internal(meta, error))?;
    if !can_manage_shift(&auth, opened_by) {
        return Err(ApiError::forbidden(meta));
    }
    let shift = build_shift_data(&state.pool, auth.cafe_id, &row, true, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Shift retrieved successfully.",
        shift,
    ))
}

async fn open_shift(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<OpenShiftRequest>,
) -> Result<Response, ApiError> {
    require_shift_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    validate_non_negative_decimal(meta, "opening_cash", request.opening_cash)?;
    let opening_cash = request.opening_cash.round_dp(2);
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let shift_hash_id = sqlx::query_scalar::<_, Uuid>(
        r#"
        INSERT INTO pos_shifts
            (cafe_id, opened_by, status, opening_cash, expected_cash, notes)
        VALUES ($1, $2, 'open', $3, $3, $4)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(auth.user_id)
    .bind(opening_cash)
    .bind(request.notes.as_deref().map(str::trim))
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| {
        if error
            .as_database_error()
            .is_some_and(|db| db.code().as_deref() == Some("23505"))
        {
            ApiError::conflict(meta)
        } else {
            ApiError::internal(meta, error)
        }
    })?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "shift.opened",
        "pos_shift",
        Some(shift_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        SELECT s.id, s.hash_id, s.opened_by,
               ou.hash_id AS opened_by_hash_id, ou.username AS opened_by_username,
               cu.hash_id AS closed_by_hash_id,
               s.status, s.opening_cash, s.expected_cash, s.closing_cash, s.variance_amount,
               s.cash_in_total, s.cash_out_total, s.notes, s.opened_at, s.closed_at, s.updated_at
        FROM pos_shifts s
        JOIN user_logins ou ON ou.id = s.opened_by
        LEFT JOIN user_logins cu ON cu.id = s.closed_by
        WHERE s.cafe_id = $1 AND s.hash_id = $2
        "#,
    )
    .bind(auth.cafe_id)
    .bind(shift_hash_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let shift = build_shift_data(&state.pool, auth.cafe_id, &row, true, meta).await?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "POS shift opened successfully.",
        shift,
    ))
}

async fn record_cash_movement(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(shift_id): Path<Uuid>,
    Json(request): Json<CashDrawerMovementRequest>,
) -> Result<Response, ApiError> {
    require_shift_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let movement_type = match request.movement_type.trim() {
        "cash_in" => "cash_in",
        "cash_out" => "cash_out",
        "drop" => "drop",
        _ => {
            return Err(ApiError::validation(
                meta,
                "movement_type must be cash_in, cash_out, or drop.",
                "movement_type",
            ));
        }
    };
    validate_positive_decimal(meta, "amount", request.amount)?;
    let amount = request.amount.round_dp(2);
    let reason = trim_non_empty(meta, "reason", &request.reason, 500)?;

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let shift = sqlx::query(
        r#"
        SELECT id, opened_by, status, opening_cash, cash_in_total, cash_out_total, opened_at
        FROM pos_shifts
        WHERE hash_id = $1 AND cafe_id = $2
        FOR UPDATE
        "#,
    )
    .bind(shift_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;

    let internal_id: i64 = shift
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let opened_by: i64 = shift
        .try_get("opened_by")
        .map_err(|error| ApiError::internal(meta, error))?;
    if !can_manage_shift(&auth, opened_by) {
        return Err(ApiError::forbidden(meta));
    }
    let status: String = shift
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    if status != "open" {
        return Err(ApiError::conflict(meta));
    }
    let opening_cash: Decimal = shift
        .try_get("opening_cash")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cash_in_total: Decimal = shift
        .try_get("cash_in_total")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cash_out_total: Decimal = shift
        .try_get("cash_out_total")
        .map_err(|error| ApiError::internal(meta, error))?;
    let opened_at: DateTime<Utc> = shift
        .try_get("opened_at")
        .map_err(|error| ApiError::internal(meta, error))?;

    let (cash_sales, cash_refunds) = compute_cash_flows_tx(
        &mut transaction,
        auth.cafe_id,
        opened_by,
        opened_at,
        Utc::now(),
        meta,
    )
    .await?;

    let (next_in, next_out) = if movement_type == "cash_in" {
        (cash_in_total + amount, cash_out_total)
    } else {
        let current = compute_shift_reconciliation(
            opening_cash,
            cash_sales,
            cash_refunds,
            cash_in_total,
            cash_out_total,
            None,
        );
        if amount > current.expected_cash {
            return Err(ApiError::conflict(meta));
        }
        (cash_in_total, cash_out_total + amount)
    };
    let next = compute_shift_reconciliation(
        opening_cash,
        cash_sales,
        cash_refunds,
        next_in,
        next_out,
        None,
    );

    let movement_hash_id = sqlx::query_scalar::<_, Uuid>(
        r#"
        INSERT INTO cash_drawer_movements
            (cafe_id, shift_id, movement_type, amount, reason, created_by)
        VALUES ($1, $2, $3, $4, $5, $6)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(internal_id)
    .bind(movement_type)
    .bind(amount)
    .bind(&reason)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    sqlx::query(
        r#"
        UPDATE pos_shifts
        SET cash_in_total = $1,
            cash_out_total = $2,
            expected_cash = $3,
            updated_at = NOW()
        WHERE id = $4
        "#,
    )
    .bind(next_in)
    .bind(next_out)
    .bind(next.expected_cash)
    .bind(internal_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "shift.cash_movement",
        "cash_drawer_movement",
        Some(movement_hash_id),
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
        "Cash drawer movement recorded successfully.",
        serde_json::json!({
            "hash_id": movement_hash_id,
            "shift_hash_id": shift_id,
            "movement_type": movement_type,
            "amount": amount,
            "expected_cash": next.expected_cash,
        }),
    ))
}

async fn close_shift(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(shift_id): Path<Uuid>,
    Json(request): Json<CloseShiftRequest>,
) -> Result<Response, ApiError> {
    require_shift_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    validate_non_negative_decimal(meta, "closing_cash", request.closing_cash)?;
    let closing_cash = request.closing_cash.round_dp(2);

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let shift = sqlx::query(
        r#"
        SELECT id, opened_by, status, opening_cash, cash_in_total, cash_out_total, opened_at
        FROM pos_shifts
        WHERE hash_id = $1 AND cafe_id = $2
        FOR UPDATE
        "#,
    )
    .bind(shift_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;

    let internal_id: i64 = shift
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let opened_by: i64 = shift
        .try_get("opened_by")
        .map_err(|error| ApiError::internal(meta, error))?;
    if !can_manage_shift(&auth, opened_by) {
        return Err(ApiError::forbidden(meta));
    }
    let status: String = shift
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    if status != "open" {
        return Err(ApiError::conflict(meta));
    }
    let opening_cash: Decimal = shift
        .try_get("opening_cash")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cash_in_total: Decimal = shift
        .try_get("cash_in_total")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cash_out_total: Decimal = shift
        .try_get("cash_out_total")
        .map_err(|error| ApiError::internal(meta, error))?;
    let opened_at: DateTime<Utc> = shift
        .try_get("opened_at")
        .map_err(|error| ApiError::internal(meta, error))?;
    let closed_at = Utc::now();

    let (cash_sales, cash_refunds) = compute_cash_flows_tx(
        &mut transaction,
        auth.cafe_id,
        opened_by,
        opened_at,
        closed_at,
        meta,
    )
    .await?;
    let reconciliation = compute_shift_reconciliation(
        opening_cash,
        cash_sales,
        cash_refunds,
        cash_in_total,
        cash_out_total,
        Some(closing_cash),
    );

    sqlx::query(
        r#"
        UPDATE pos_shifts
        SET status = 'closed',
            closed_by = $1,
            expected_cash = $2,
            closing_cash = $3,
            variance_amount = $4,
            notes = COALESCE($5, notes),
            closed_at = $6,
            updated_at = NOW()
        WHERE id = $7
        "#,
    )
    .bind(auth.user_id)
    .bind(reconciliation.expected_cash)
    .bind(closing_cash)
    .bind(reconciliation.variance_amount)
    .bind(request.notes.as_deref().map(str::trim))
    .bind(closed_at)
    .bind(internal_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "shift.closed",
        "pos_shift",
        Some(shift_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    let row = sqlx::query(
        r#"
        SELECT s.id, s.hash_id, s.opened_by,
               ou.hash_id AS opened_by_hash_id, ou.username AS opened_by_username,
               cu.hash_id AS closed_by_hash_id,
               s.status, s.opening_cash, s.expected_cash, s.closing_cash, s.variance_amount,
               s.cash_in_total, s.cash_out_total, s.notes, s.opened_at, s.closed_at, s.updated_at
        FROM pos_shifts s
        JOIN user_logins ou ON ou.id = s.opened_by
        LEFT JOIN user_logins cu ON cu.id = s.closed_by
        WHERE s.cafe_id = $1 AND s.hash_id = $2
        "#,
    )
    .bind(auth.cafe_id)
    .bind(shift_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let data = build_shift_data(&state.pool, auth.cafe_id, &row, true, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "POS shift closed successfully.",
        data,
    ))
}

#[cfg(test)]
mod tests {
    use super::compute_shift_reconciliation;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    #[test]
    fn shift_reconciliation_calculates_expected_and_variance() {
        let r = compute_shift_reconciliation(
            Decimal::from_str("500.00").unwrap(),
            Decimal::from_str("1200.50").unwrap(),
            Decimal::from_str("100.00").unwrap(),
            Decimal::from_str("200.00").unwrap(),
            Decimal::from_str("300.00").unwrap(),
            Some(Decimal::from_str("1495.50").unwrap()),
        );
        assert_eq!(r.expected_cash, Decimal::from_str("1500.50").unwrap());
        assert_eq!(r.variance_amount, Some(Decimal::from_str("-5.00").unwrap()));

        let clamped = compute_shift_reconciliation(
            Decimal::ZERO,
            Decimal::ZERO,
            Decimal::from(50),
            Decimal::ZERO,
            Decimal::ZERO,
            None,
        );
        assert_eq!(clamped.expected_cash, Decimal::ZERO);
        assert_eq!(clamped.variance_amount, None);
    }
}
