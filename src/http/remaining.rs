use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, patch, post},
};
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;
use sqlx::Row;
use uuid::Uuid;
use validator::Validate;

use super::{
    AppState,
    auth::{AuthContext, authenticate, insert_audit_event, validate_payload},
    cache,
    reports::parse_date_bound,
    search::{self, SearchMode, SearchQueryPlan},
    success,
};
use crate::{
    config::SearchConfig,
    error::{ApiError, RequestMeta},
};

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct EmployeeRequest {
    #[validate(length(min = 1, max = 150))]
    name: String,
    #[validate(length(min = 4, max = 30))]
    phone_number: String,
    #[validate(length(max = 10))]
    iso_code: Option<String>,
    #[validate(length(max = 100))]
    position: Option<String>,
    joining_date: Option<NaiveDate>,
    #[validate(email, length(max = 255))]
    email: Option<String>,
    salary: Option<Decimal>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct LeaveStatusRequest {
    #[validate(range(min = 0, max = 2))]
    status: i16,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct PurchaseRequest {
    inventory_hash_id: Uuid,
    quantity: Decimal,
    purchase_price: Decimal,
    unit_cost: Option<Decimal>,
    vendor_name: Option<String>,
    bill_number: Option<String>,
    purchase_date_time: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct VoidRefundRequest {
    event_type: String,
    reference_type: String,
    reference_id: Option<i64>,
    order_hash_id: Option<Uuid>,
    invoice_hash_id: Option<Uuid>,
    #[validate(length(max = 100))]
    table_name: Option<String>,
    #[validate(length(max = 255))]
    item_name: Option<String>,
    quantity: Option<i32>,
    amount_affected: Option<Decimal>,
    #[validate(length(min = 1, max = 80))]
    reason_code: String,
    #[validate(length(min = 1, max = 200))]
    reason_label: String,
    #[validate(length(max = 4000))]
    custom_notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileRequest {
    setting_key: Option<String>,
    setting_value: Option<serde_json::Value>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/staff/employees", post(create_employee))
        .route(
            "/api/v1/staff/leaves/{leave_id}/status",
            patch(update_leave_status),
        )
        .route(
            "/api/v1/purchases",
            get(list_purchases).post(create_purchase),
        )
        .route(
            "/api/v1/void-refund-logs",
            get(list_void_refunds).post(create_void_refund),
        )
        .route("/api/v1/orders/reorder", post(reorder_orders))
        .route(
            "/api/v1/settings/profile",
            get(get_profile).put(update_profile),
        )
        .route(
            "/api/v1/settings/business-profile",
            get(get_business_profile).put(update_business_profile),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_staff(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("staff:manage") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_write(auth: &AuthContext, permission: &str, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission(permission) {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn create_employee(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<EmployeeRequest>,
) -> Result<Response, ApiError> {
    require_staff(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request
        .salary
        .is_some_and(|salary| salary.is_sign_negative())
    {
        return Err(ApiError::validation(
            meta,
            "salary must be zero or greater.",
            "salary",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO employees
            (cafe_id, name, phone_number, iso_code, position, joining_date,
             email, salary, created_by, updated_by)
        VALUES ($1, $2, $3, COALESCE($4, '+91'), $5, $6, $7, $8, $9, $9)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.name)
    .bind(&request.phone_number)
    .bind(&request.iso_code)
    .bind(&request.position)
    .bind(request.joining_date)
    .bind(&request.email)
    .bind(request.salary)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| map_unique_conflict(meta, error))?;
    let hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "employee.created",
        "employee",
        Some(hash_id),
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
        "Employee created successfully.",
        serde_json::json!({"hash_id": hash_id}),
    ))
}

async fn update_leave_status(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(leave_id): Path<i64>,
    Json(request): Json<LeaveStatusRequest>,
) -> Result<Response, ApiError> {
    require_staff(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let result = sqlx::query(
        "UPDATE leaves SET current_status = $1, updated_by = $2, updated_at = NOW() \
         WHERE id = $3 AND cafe_id = $4 AND is_deleted = FALSE",
    )
    .bind(request.status)
    .bind(auth.user_id)
    .bind(leave_id)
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
        "leave.status_updated",
        "leave",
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
        "Leave status updated successfully.",
        Option::<()>::None,
    ))
}

async fn list_purchases(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_write(&auth, "inventory:read", meta)?;
    let rows = sqlx::query(
        r#"
        SELECT hash_id, name, purchase_unit, purchase_qty, purchase_price,
               COALESCE(
                   unit_cost,
                   CASE
                       WHEN purchase_qty > 0 THEN ROUND(purchase_price / purchase_qty, 2)
                       ELSE 0
                   END
               ) AS unit_cost,
               vendor_name, bill_number, purchase_date_time, created_at
        FROM purchase
        WHERE cafe_id = $1
        ORDER BY purchase_date_time DESC
        LIMIT 500
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let purchases = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "name": row.try_get::<Option<String>, _>("name")?,
                "purchase_unit": row.try_get::<Option<String>, _>("purchase_unit")?,
                "purchase_qty": row.try_get::<Decimal, _>("purchase_qty")?,
                "purchase_price": row.try_get::<Decimal, _>("purchase_price")?,
                "unit_cost": row.try_get::<Decimal, _>("unit_cost")?,
                "vendor_name": row.try_get::<Option<String>, _>("vendor_name")?,
                "bill_number": row.try_get::<Option<String>, _>("bill_number")?,
                "purchase_date_time": row.try_get::<DateTime<Utc>, _>("purchase_date_time")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Purchases retrieved successfully.",
        purchases,
    ))
}

async fn create_purchase(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<PurchaseRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, "inventory:write", meta)?;
    validate_payload(&request, meta)?;
    if request.quantity <= Decimal::ZERO
        || request.purchase_price.is_sign_negative()
        || request
            .unit_cost
            .is_some_and(|cost| cost.is_sign_negative())
    {
        return Err(ApiError::validation(
            meta,
            "quantity, purchase_price, and unit_cost must be valid positive values.",
            "quantity",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let inventory = sqlx::query(
        "SELECT id, name, purchase_unit, current_stock, cost_per_unit FROM inventory \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_enabled = TRUE FOR UPDATE",
    )
    .bind(request.inventory_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let inventory_id: i64 = inventory
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let name: String = inventory
        .try_get("name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let unit: String = inventory
        .try_get("purchase_unit")
        .map_err(|error| ApiError::internal(meta, error))?;
    let previous_stock: Decimal = inventory
        .try_get("current_stock")
        .map_err(|error| ApiError::internal(meta, error))?;
    let previous_cost_per_unit: Decimal = inventory
        .try_get("cost_per_unit")
        .map_err(|error| ApiError::internal(meta, error))?;
    let (total_purchase_cost, purchase_unit_cost, new_cost_per_unit) =
        super::inventory::compute_purchase_costs(
            request.quantity,
            request.purchase_price,
            request.unit_cost,
            previous_stock,
            previous_cost_per_unit,
        );
    let new_stock = previous_stock + request.quantity;
    sqlx::query(
        "UPDATE inventory SET current_stock = $1, cost_per_unit = $2, updated_by = $3, updated_at = NOW() WHERE id = $4",
    )
    .bind(new_stock)
    .bind(new_cost_per_unit)
    .bind(auth.user_id)
    .bind(inventory_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        r#"
        UPDATE stock_alerts sa
        SET status = 'reordered',
            resolved_date = NOW(),
            current_stock = $1
        WHERE sa.cafe_id = $2
          AND sa.inventory_id = $3
          AND sa.status = 'active'
          AND $1 > COALESCE(
              (SELECT st.min_threshold FROM stock_thresholds st
               WHERE st.cafe_id = $2 AND st.inventory_id = $3),
              sa.min_threshold
          )
        "#,
    )
    .bind(new_stock)
    .bind(auth.cafe_id)
    .bind(inventory_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        r#"
        INSERT INTO inventory_stock_adjustments
            (cafe_id, inventory_id, inventory_name, adjustment_type,
             adjusted_qty, previous_stock, new_stock, reason, kind, created_by)
        VALUES ($1, $2, $3, 'add', $4, $5, $6, $7, 'purchase', $8)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(inventory_id)
    .bind(&name)
    .bind(request.quantity)
    .bind(previous_stock)
    .bind(new_stock)
    .bind("Purchase received")
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO purchase
            (cafe_id, inventory_id, name, purchase_unit, purchase_qty,
             purchase_price, unit_cost, vendor_name, bill_number, purchase_date_time,
             created_by, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, COALESCE($10, NOW()), $11, $11)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(inventory_id)
    .bind(name)
    .bind(unit)
    .bind(request.quantity)
    .bind(total_purchase_cost)
    .bind(purchase_unit_cost)
    .bind(&request.vendor_name)
    .bind(&request.bill_number)
    .bind(request.purchase_date_time)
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
        "purchase.created",
        "purchase",
        Some(hash_id),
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
        "Purchase recorded successfully.",
        serde_json::json!({"hash_id": hash_id}),
    ))
}

#[derive(Debug, Default, Deserialize)]
struct VoidRefundListQuery {
    event_type: Option<String>,
    search: Option<String>,
    from: Option<String>,
    to: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

struct VoidRefundFilters {
    event_type: Option<String>,
    plan: SearchQueryPlan,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    limit: i64,
    offset: i64,
}

fn parse_void_refund_filters(
    query: VoidRefundListQuery,
    config: &SearchConfig,
    meta: RequestMeta,
) -> Result<VoidRefundFilters, ApiError> {
    let event_type = match query
        .event_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value)
            if matches!(
                value,
                "item_void" | "order_cancel" | "invoice_void" | "refund" | "invoice_edit"
            ) =>
        {
            Some(value.to_owned())
        }
        Some(_) => {
            return Err(ApiError::validation(
                meta,
                "event_type is not supported.",
                "event_type",
            ));
        }
        None => None,
    };
    let from = match query.from.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(raw) => Some(parse_date_bound(raw, false, meta, "from")?),
        None => None,
    };
    let to = match query.to.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(raw) => Some(parse_date_bound(raw, true, meta, "to")?),
        None => None,
    };
    if let (Some(from_dt), Some(to_dt)) = (from, to)
        && from_dt > to_dt
    {
        return Err(ApiError::validation(
            meta,
            "`from` date must be on or before `to` date.",
            "from",
        ));
    }
    let plan = SearchQueryPlan::build_with_config(query.search, config, meta)?;
    let limit = search::parse_limit(query.limit, config.max_limit, config.max_limit, meta)?;
    let offset = search::parse_offset(query.offset, meta)?;
    Ok(VoidRefundFilters {
        event_type,
        plan,
        from,
        to,
        limit,
        offset,
    })
}

fn map_void_refund_row(row: &sqlx::postgres::PgRow) -> Result<serde_json::Value, sqlx::Error> {
    Ok(serde_json::json!({
        "hash_id": row.try_get::<Uuid, _>("hash_id")?,
        "event_type": row.try_get::<String, _>("event_type")?,
        "reference_type": row.try_get::<String, _>("reference_type")?,
        "reference_id": row.try_get::<Option<i64>, _>("reference_id")?,
        "table_name": row.try_get::<Option<String>, _>("table_name")?,
        "item_name": row.try_get::<Option<String>, _>("item_name")?,
        "quantity": row.try_get::<i32, _>("quantity")?,
        "amount_affected": row.try_get::<Decimal, _>("amount_affected")?,
        "reason_code": row.try_get::<String, _>("reason_code")?,
        "reason_label": row.try_get::<String, _>("reason_label")?,
        "custom_notes": row.try_get::<Option<String>, _>("custom_notes")?,
        "performed_by": row.try_get::<Option<String>, _>("performed_by")?,
        "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?
    }))
}

async fn list_void_refunds(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<VoidRefundListQuery>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("invoices:read") && !auth.has_permission("invoices:write") {
        return Err(ApiError::forbidden(meta));
    }
    let filters = parse_void_refund_filters(query, &state.search, meta)?;
    let cache_filter = format!(
        "{}:{}:{}:{}:{}:{}",
        filters.event_type.as_deref().unwrap_or(""),
        filters.plan.raw_normalized,
        filters.from.map(|d| d.timestamp()).unwrap_or_default(),
        filters.to.map(|d| d.timestamp()).unwrap_or_default(),
        filters.limit,
        filters.offset,
    );
    let cache_key = cache::versioned_key(
        &state.redis,
        auth.cafe_id,
        "void_refund_logs",
        &cache_filter,
    )
    .await;
    if let Some(ref key) = cache_key
        && let Some(cached) = cache::get::<Vec<serde_json::Value>>(&state.redis, key).await
    {
        return Ok(success(
            meta,
            StatusCode::OK,
            "Void and refund logs retrieved successfully.",
            cached,
        ));
    }
    let rows = match filters.plan.mode {
        SearchMode::Empty => {
            sqlx::query(
                r#"
                SELECT hash_id, event_type, reference_type, reference_id,
                       table_name, item_name, quantity, amount_affected,
                       reason_code, reason_label, custom_notes, performed_by, created_at
                FROM void_refund_logs
                WHERE cafe_id = $1
                  AND ($2::text IS NULL OR event_type = $2)
                  AND ($3::timestamptz IS NULL OR created_at >= $3)
                  AND ($4::timestamptz IS NULL OR created_at <= $4)
                ORDER BY created_at DESC, id DESC
                LIMIT $5 OFFSET $6
                "#,
            )
            .bind(auth.cafe_id)
            .bind(filters.event_type.as_deref())
            .bind(filters.from)
            .bind(filters.to)
            .bind(filters.limit)
            .bind(filters.offset)
            .fetch_all(&state.pool)
            .await
        }
        SearchMode::PrefixOnly => {
            sqlx::query(
                r#"
                SELECT hash_id, event_type, reference_type, reference_id,
                       table_name, item_name, quantity, amount_affected,
                       reason_code, reason_label, custom_notes, performed_by, created_at
                FROM void_refund_logs
                WHERE cafe_id = $1
                  AND ($2::text IS NULL OR event_type = $2)
                  AND ($3::timestamptz IS NULL OR created_at >= $3)
                  AND ($4::timestamptz IS NULL OR created_at <= $4)
                  AND (
                      lower(reason_label) LIKE $5 ESCAPE E'\\'
                      OR lower(COALESCE(item_name, '')) LIKE $5 ESCAPE E'\\'
                      OR lower(COALESCE(table_name, '')) LIKE $5 ESCAPE E'\\'
                      OR lower(COALESCE(custom_notes, '')) LIKE $5 ESCAPE E'\\'
                  )
                ORDER BY created_at DESC, id DESC
                LIMIT $6 OFFSET $7
                "#,
            )
            .bind(auth.cafe_id)
            .bind(filters.event_type.as_deref())
            .bind(filters.from)
            .bind(filters.to)
            .bind(&filters.plan.prefix_pattern)
            .bind(filters.limit)
            .bind(filters.offset)
            .fetch_all(&state.pool)
            .await
        }
        SearchMode::Full => {
            let fuzzy = filters
                .plan
                .fuzzy_term
                .as_deref()
                .unwrap_or(&filters.plan.raw_normalized);
            sqlx::query(
                r#"
                SELECT hash_id, event_type, reference_type, reference_id,
                       table_name, item_name, quantity, amount_affected,
                       reason_code, reason_label, custom_notes, performed_by, created_at
                FROM void_refund_logs
                WHERE cafe_id = $1
                  AND ($2::text IS NULL OR event_type = $2)
                  AND ($3::timestamptz IS NULL OR created_at >= $3)
                  AND ($4::timestamptz IS NULL OR created_at <= $4)
                  AND (
                      (
                          lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                          || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                      ) LIKE $5 ESCAPE E'\\'
                      OR (
                          $6 <> ''
                          AND to_tsvector(
                              'simple',
                              COALESCE(reason_label, '') || ' ' || COALESCE(item_name, '') || ' '
                              || COALESCE(table_name, '') || ' ' || COALESCE(custom_notes, '')
                          ) @@ to_tsquery('simple', $6)
                      )
                      OR (
                          lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                          || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                      ) % $7
                      OR $7 <% (
                          lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                          || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                      )
                  )
                ORDER BY
                    CASE
                        WHEN lower(reason_label) = $7 OR lower(COALESCE(item_name, '')) = $7 THEN 4
                        WHEN lower(reason_label) LIKE $8 ESCAPE E'\\'
                             OR lower(COALESCE(item_name, '')) LIKE $8 ESCAPE E'\\' THEN 3
                        WHEN (
                            lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                            || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                        ) LIKE $5 ESCAPE E'\\' THEN 2
                        ELSE 1
                    END DESC,
                    GREATEST(
                        similarity(lower(reason_label), $7)::float8,
                        COALESCE(similarity(lower(item_name), $7)::float8, 0.0::float8),
                        word_similarity(
                            $7,
                            lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
                            || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
                        )::float8
                    ) DESC,
                    created_at DESC,
                    id DESC
                LIMIT $9 OFFSET $10
                "#,
            )
            .bind(auth.cafe_id)
            .bind(filters.event_type.as_deref())
            .bind(filters.from)
            .bind(filters.to)
            .bind(&filters.plan.contains_pattern)
            .bind(&filters.plan.tsquery)
            .bind(fuzzy)
            .bind(&filters.plan.prefix_pattern)
            .bind(filters.limit)
            .bind(filters.offset)
            .fetch_all(&state.pool)
            .await
        }
    }
    .map_err(|error| ApiError::internal(meta, error))?;
    let logs = rows
        .iter()
        .map(map_void_refund_row)
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(ref key) = cache_key {
        cache::set(&state.redis, key, &logs).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Void and refund logs retrieved successfully.",
        logs,
    ))
}

async fn create_void_refund(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<VoidRefundRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, "invoices:write", meta)?;
    validate_payload(&request, meta)?;
    if !matches!(
        request.event_type.as_str(),
        "item_void" | "order_cancel" | "invoice_void" | "refund" | "invoice_edit"
    ) {
        return Err(ApiError::validation(
            meta,
            "event_type is not supported.",
            "event_type",
        ));
    }
    if request
        .quantity
        .is_some_and(|qty| !(1..=10_000).contains(&qty))
    {
        return Err(ApiError::validation(
            meta,
            "quantity must be between 1 and 10000.",
            "quantity",
        ));
    }
    if request
        .amount_affected
        .is_some_and(|amount| amount < Decimal::ZERO)
    {
        return Err(ApiError::validation(
            meta,
            "amount_affected must be zero or greater.",
            "amount_affected",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let order_id = resolve_uuid_to_id(
        &mut transaction,
        auth.cafe_id,
        "orders",
        request.order_hash_id,
        meta,
    )
    .await?;
    let invoice_id = resolve_uuid_to_id(
        &mut transaction,
        auth.cafe_id,
        "invoices",
        request.invoice_hash_id,
        meta,
    )
    .await?;
    if request
        .reference_id
        .is_some_and(|ref_id| Some(ref_id) != order_id && Some(ref_id) != invoice_id)
    {
        return Err(ApiError::validation(
            meta,
            "reference_id must match the referenced order or invoice.",
            "reference_id",
        ));
    }
    if matches!(request.event_type.as_str(), "refund" | "invoice_void") && invoice_id.is_none() {
        return Err(ApiError::validation(
            meta,
            "invoice_hash_id is required for this event.",
            "invoice_hash_id",
        ));
    }
    if request.event_type == "order_cancel" && order_id.is_none() {
        return Err(ApiError::validation(
            meta,
            "order_hash_id is required for order_cancel events.",
            "order_hash_id",
        ));
    }
    let mut restored_menu_stock = false;
    let mut resolved_amount_affected = request.amount_affected.unwrap_or(Decimal::ZERO);
    if matches!(request.event_type.as_str(), "invoice_void" | "refund")
        && let Some(invoice_id) = invoice_id
    {
        let inv_deleted: bool = sqlx::query_scalar(
            "SELECT is_deleted FROM invoices WHERE id = $1 AND cafe_id = $2 FOR UPDATE",
        )
        .bind(invoice_id)
        .bind(auth.cafe_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::not_found(meta))?;
        if inv_deleted {
            return Err(ApiError::conflict(meta));
        }
        let net_paid: Decimal = sqlx::query_scalar(
            r#"
            SELECT COALESCE(SUM(
                CASE
                    WHEN payment_status = 'success' THEN amount
                    WHEN payment_status = 'refunded' THEN -amount
                    ELSE 0
                END
            ), 0)
            FROM payment_transactions
            WHERE cafe_id = $1 AND invoice_id = $2
            "#,
        )
        .bind(auth.cafe_id)
        .bind(invoice_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        if request.event_type == "refund" {
            let refund_amount = match request.amount_affected {
                Some(amount) if amount > Decimal::ZERO && amount <= net_paid => amount.round_dp(2),
                Some(_) => {
                    return Err(ApiError::validation(
                        meta,
                        "amount_affected must be greater than 0 and at most remaining net paid amount.",
                        "amount_affected",
                    ));
                }
                None if net_paid > Decimal::ZERO => net_paid.round_dp(2),
                None => return Err(ApiError::conflict(meta)),
            };
            resolved_amount_affected = refund_amount;
            sqlx::query(
                r#"
                INSERT INTO payment_transactions
                    (cafe_id, invoice_id, payment_method_name, amount,
                     transaction_reference, payment_status)
                VALUES ($1, $2, 'refund', $3, $4, 'refunded')
                "#,
            )
            .bind(auth.cafe_id)
            .bind(invoice_id)
            .bind(refund_amount)
            .bind(&request.reason_code)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            sqlx::query(
                "UPDATE invoices SET record_amount_paid = GREATEST(record_amount_paid - $1, 0), \
                 updated_by = $2, updated_at = NOW() WHERE id = $3 AND cafe_id = $4",
            )
            .bind(refund_amount)
            .bind(auth.user_id)
            .bind(invoice_id)
            .bind(auth.cafe_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        } else {
            resolved_amount_affected = net_paid.max(resolved_amount_affected);
            sqlx::query(
                "UPDATE invoices SET is_deleted = TRUE, record_amount_paid = 0, \
                 updated_by = $1, updated_at = NOW() \
                 WHERE id = $2 AND cafe_id = $3 AND is_deleted = FALSE",
            )
            .bind(auth.user_id)
            .bind(invoice_id)
            .bind(auth.cafe_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if net_paid > Decimal::ZERO {
                sqlx::query(
                    r#"
                    INSERT INTO payment_transactions
                        (cafe_id, invoice_id, payment_method_name, amount,
                         transaction_reference, payment_status)
                    VALUES ($1, $2, 'invoice_void', $3, $4, 'refunded')
                    "#,
                )
                .bind(auth.cafe_id)
                .bind(invoice_id)
                .bind(net_paid)
                .bind(&request.reason_code)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?;
            }
        }
    }
    if request.event_type == "order_cancel"
        && let Some(oid) = order_id
    {
        let order_status: String = sqlx::query_scalar(
            "SELECT status FROM orders WHERE id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
        )
        .bind(oid)
        .bind(auth.cafe_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::not_found(meta))?;
        if order_status == "cancelled" {
            return Err(ApiError::conflict(meta));
        }
        super::orders::restore_order_items_stock(&mut transaction, auth.cafe_id, oid, false, meta)
            .await?;
        sqlx::query(
            "UPDATE order_items SET status = 'cancelled', updated_by = $1, updated_at = NOW() \
             WHERE cafe_id = $2 AND order_id = $3 AND status <> 'cancelled'",
        )
        .bind(auth.user_id)
        .bind(auth.cafe_id)
        .bind(oid)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        sqlx::query(
            "UPDATE orders SET status = 'cancelled', is_canceled = TRUE, \
             updated_by = $1, updated_at = NOW() WHERE cafe_id = $2 AND id = $3",
        )
        .bind(auth.user_id)
        .bind(auth.cafe_id)
        .bind(oid)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        if let Some(order_hash_id) = request.order_hash_id {
            super::workers::enqueue_outbox_event(
                &mut transaction,
                auth.cafe_id,
                "order.cancelled",
                order_hash_id,
                serde_json::json!({
                    "order_hash_id": order_hash_id,
                    "reason_code": request.reason_code,
                    "source": "void_refund_log",
                }),
                meta,
            )
            .await?;
        }
        restored_menu_stock = true;
    }
    let actor_identity = auth.user_hash_id.to_string();
    let row = sqlx::query(
        r#"
        INSERT INTO void_refund_logs
            (cafe_id, event_type, reference_type, reference_id, order_id,
             invoice_id, table_name, item_name, quantity, amount_affected,
             reason_code, reason_label, custom_notes, performed_by, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.event_type)
    .bind(&request.reference_type)
    .bind(request.reference_id)
    .bind(order_id)
    .bind(invoice_id)
    .bind(&request.table_name)
    .bind(&request.item_name)
    .bind(request.quantity.unwrap_or(1))
    .bind(resolved_amount_affected)
    .bind(&request.reason_code)
    .bind(&request.reason_label)
    .bind(&request.custom_notes)
    .bind(&actor_identity)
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
        "financial.void_or_refund",
        "void_refund",
        Some(hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    if restored_menu_stock {
        state.trigger_outbox_relay();
        cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    }
    cache::invalidate(&state.redis, auth.cafe_id, "void_refund_logs").await;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Void or refund event recorded successfully.",
        serde_json::json!({"hash_id": hash_id}),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReorderOrdersRequest {
    order_ids: Vec<Uuid>,
}

async fn reorder_orders(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ReorderOrdersRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, "orders:write", meta)?;
    if request.order_ids.is_empty() || request.order_ids.len() > 500 {
        return Err(ApiError::validation(
            meta,
            "order_ids must contain 1 to 500 entries.",
            "order_ids",
        ));
    }
    let mut unique = std::collections::HashSet::new();
    if request.order_ids.iter().any(|id| !unique.insert(*id)) {
        return Err(ApiError::validation(
            meta,
            "order_ids must be unique.",
            "order_ids",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    for (position, order_id) in request.order_ids.iter().enumerate() {
        let result = sqlx::query(
            "UPDATE orders SET sort_order_index = $1, updated_by = $2, updated_at = NOW() \
             WHERE hash_id = $3 AND cafe_id = $4 AND is_deleted = FALSE",
        )
        .bind(position as i32)
        .bind(auth.user_id)
        .bind(order_id)
        .bind(auth.cafe_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        if result.rows_affected() == 0 {
            return Err(ApiError::conflict(meta));
        }
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "orders.reordered",
        "order",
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
        "Orders reordered successfully.",
        Option::<()>::None,
    ))
}

async fn get_profile(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT avatar_url, bio, preferred_language, theme_mode,
               primary_currency, secondary_currency,
               enable_secondary_currency, auto_print_kitchen_slip,
               auto_print_customer_receipt, enable_detailed_item_remarks,
               enable_qr_scanner_order_placement, enable_checkout_tip,
               enable_multi_tender_payment, enable_split_bill,
               navigate_to_menu_on_waitlist_seat
        FROM user_profiles
        WHERE user_id = $1
        "#,
    )
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let profile = match row {
        Some(row) => serde_json::json!({
            "avatar_url": row.try_get::<Option<String>, _>("avatar_url").map_err(|error| ApiError::internal(meta, error))?,
            "bio": row.try_get::<Option<String>, _>("bio").map_err(|error| ApiError::internal(meta, error))?,
            "preferred_language": row.try_get::<String, _>("preferred_language").map_err(|error| ApiError::internal(meta, error))?,
            "theme_mode": row.try_get::<String, _>("theme_mode").map_err(|error| ApiError::internal(meta, error))?,
            "primary_currency": row.try_get::<String, _>("primary_currency").map_err(|error| ApiError::internal(meta, error))?,
            "secondary_currency": row.try_get::<String, _>("secondary_currency").map_err(|error| ApiError::internal(meta, error))?,
            "enable_secondary_currency": row.try_get::<bool, _>("enable_secondary_currency").map_err(|error| ApiError::internal(meta, error))?,
            "auto_print_kitchen_slip": row.try_get::<bool, _>("auto_print_kitchen_slip").map_err(|error| ApiError::internal(meta, error))?,
            "auto_print_customer_receipt": row.try_get::<bool, _>("auto_print_customer_receipt").map_err(|error| ApiError::internal(meta, error))?,
            "enable_detailed_item_remarks": row.try_get::<bool, _>("enable_detailed_item_remarks").map_err(|error| ApiError::internal(meta, error))?,
            "enable_qr_scanner_order_placement": row.try_get::<bool, _>("enable_qr_scanner_order_placement").map_err(|error| ApiError::internal(meta, error))?,
            "enable_checkout_tip": row.try_get::<bool, _>("enable_checkout_tip").map_err(|error| ApiError::internal(meta, error))?,
            "enable_multi_tender_payment": row.try_get::<bool, _>("enable_multi_tender_payment").map_err(|error| ApiError::internal(meta, error))?,
            "enable_split_bill": row.try_get::<bool, _>("enable_split_bill").map_err(|error| ApiError::internal(meta, error))?,
            "navigate_to_menu_on_waitlist_seat": row.try_get::<bool, _>("navigate_to_menu_on_waitlist_seat").map_err(|error| ApiError::internal(meta, error))?
        }),
        None => serde_json::json!({
            "avatar_url": Option::<String>::None,
            "bio": Option::<String>::None,
            "preferred_language": "en",
            "theme_mode": "system",
            "primary_currency": "₹",
            "secondary_currency": "€",
            "enable_secondary_currency": false,
            "auto_print_kitchen_slip": false,
            "auto_print_customer_receipt": false,
            "enable_detailed_item_remarks": true,
            "enable_qr_scanner_order_placement": false,
            "enable_checkout_tip": true,
            "enable_multi_tender_payment": true,
            "enable_split_bill": true,
            "navigate_to_menu_on_waitlist_seat": true
        }),
    };
    Ok(success(
        meta,
        StatusCode::OK,
        "Profile retrieved successfully.",
        profile,
    ))
}

async fn update_profile(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ProfileRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, "settings:write", meta)?;
    let key = request
        .setting_key
        .ok_or_else(|| ApiError::validation(meta, "setting_key is required.", "setting_key"))?;
    let value = request
        .setting_value
        .ok_or_else(|| ApiError::validation(meta, "setting_value is required.", "setting_value"))?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "INSERT INTO user_profiles (user_id) VALUES ($1) \
         ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let statement = match key.as_str() {
        "preferred_language" => Some(("preferred_language", value.as_str().map(str::to_owned))),
        "theme_mode" => Some(("theme_mode", value.as_str().map(str::to_owned))),
        "primary_currency" => Some(("primary_currency", value.as_str().map(str::to_owned))),
        "secondary_currency" => Some(("secondary_currency", value.as_str().map(str::to_owned))),
        "bio" => Some(("bio", value.as_str().map(str::to_owned))),
        "avatar_url" => Some(("avatar_url", value.as_str().map(str::to_owned))),
        _ => None,
    };
    if let Some((column, Some(text))) = statement {
        let max_len = match column {
            "bio" => 1000,
            "avatar_url" => 500,
            _ => 50,
        };
        if text.len() > max_len {
            return Err(ApiError::validation(
                meta,
                "setting_value exceeds maximum allowed length.",
                "setting_value",
            ));
        }
        if column == "avatar_url"
            && (!text.starts_with("https://") || text.chars().any(char::is_control))
        {
            return Err(ApiError::validation(
                meta,
                "avatar_url must use the https:// scheme.",
                "setting_value",
            ));
        }
        let sql = format!(
            "UPDATE user_profiles SET {column} = $1, updated_at = NOW() WHERE user_id = $2"
        );
        sqlx::query(&sql)
            .bind(text)
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
    } else {
        let supported_boolean = [
            "enable_secondary_currency",
            "auto_print_kitchen_slip",
            "auto_print_customer_receipt",
            "enable_detailed_item_remarks",
            "enable_qr_scanner_order_placement",
            "enable_checkout_tip",
            "enable_multi_tender_payment",
            "enable_split_bill",
            "navigate_to_menu_on_waitlist_seat",
        ];
        if supported_boolean.contains(&key.as_str()) {
            let enabled = value.as_bool().ok_or_else(|| {
                ApiError::validation(meta, "setting_value must be boolean.", "setting_value")
            })?;
            let sql = format!(
                "UPDATE user_profiles SET {key} = $1, updated_at = NOW() WHERE user_id = $2"
            );
            sqlx::query(&sql)
                .bind(enabled)
                .bind(auth.user_id)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?;
        } else {
            return Err(ApiError::validation(
                meta,
                "setting_key is not supported.",
                "setting_key",
            ));
        }
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "profile.updated",
        "user_profile",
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
        "Profile updated successfully.",
        Option::<()>::None,
    ))
}

async fn get_business_profile(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("settings:read") && !auth.has_permission("settings:write") {
        return Err(ApiError::forbidden(meta));
    }
    let row = sqlx::query(
        r#"
        SELECT cafe_name, address_line1, city, state, pincode,
               phone, gst_number, fssai_license, updated_at
        FROM business_profiles
        WHERE cafe_id = $1
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let profile = match row {
        Some(row) => serde_json::json!({
            "cafe_name": row.try_get::<String, _>("cafe_name").map_err(|error| ApiError::internal(meta, error))?,
            "address_line1": row.try_get::<Option<String>, _>("address_line1").map_err(|error| ApiError::internal(meta, error))?,
            "city": row.try_get::<Option<String>, _>("city").map_err(|error| ApiError::internal(meta, error))?,
            "state": row.try_get::<Option<String>, _>("state").map_err(|error| ApiError::internal(meta, error))?,
            "pincode": row.try_get::<Option<String>, _>("pincode").map_err(|error| ApiError::internal(meta, error))?,
            "phone": row.try_get::<Option<String>, _>("phone").map_err(|error| ApiError::internal(meta, error))?,
            "gst_number": row.try_get::<Option<String>, _>("gst_number").map_err(|error| ApiError::internal(meta, error))?,
            "fssai_license": row.try_get::<Option<String>, _>("fssai_license").map_err(|error| ApiError::internal(meta, error))?,
            "updated_at": row.try_get::<DateTime<Utc>, _>("updated_at").map_err(|error| ApiError::internal(meta, error))?
        }),
        None => serde_json::json!({}),
    };
    Ok(success(
        meta,
        StatusCode::OK,
        "Business profile retrieved successfully.",
        profile,
    ))
}

async fn update_business_profile(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ProfileRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, "settings:write", meta)?;
    let key = request
        .setting_key
        .ok_or_else(|| ApiError::validation(meta, "setting_key is required.", "setting_key"))?;
    let value = request
        .setting_value
        .ok_or_else(|| ApiError::validation(meta, "setting_value is required.", "setting_value"))?;
    let text = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    let max_len = match key.as_str() {
        "cafe_name" | "address_line1" => 200,
        "city" | "state" => 100,
        "pincode" => 20,
        "phone" => 30,
        "gst_number" | "fssai_license" => 50,
        _ => {
            return Err(ApiError::validation(
                meta,
                "setting_key is not a supported business profile field.",
                "setting_key",
            ));
        }
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(ApiError::validation(
            meta,
            "setting_value length is out of bounds.",
            "setting_value",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let sql =
        format!("UPDATE business_profiles SET {key} = $1, updated_at = NOW() WHERE cafe_id = $2");
    sqlx::query(&sql)
        .bind(trimmed)
        .bind(auth.cafe_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "business_profile.updated",
        "business_profile",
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
        "Business profile updated successfully.",
        Option::<()>::None,
    ))
}

async fn resolve_uuid_to_id(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    table_name: &str,
    hash_id: Option<Uuid>,
    meta: RequestMeta,
) -> Result<Option<i64>, ApiError> {
    let Some(hash_id) = hash_id else {
        return Ok(None);
    };
    let statement = format!("SELECT id FROM {table_name} WHERE hash_id = $1 AND cafe_id = $2");
    let result = sqlx::query_scalar::<_, i64>(&statement)
        .bind(hash_id)
        .bind(cafe_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    result
        .ok_or_else(|| ApiError::validation(meta, "referenced UUID is not valid.", "reference_id"))
        .map(Some)
}

fn map_unique_conflict(meta: RequestMeta, error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|database_error| database_error.code().as_deref() == Some("23505"))
    {
        ApiError::conflict(meta)
    } else {
        ApiError::internal(meta, error)
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use rust_decimal::Decimal;
    use uuid::Uuid;

    use super::super::inventory::compute_purchase_costs;
    use super::{VoidRefundListQuery, parse_void_refund_filters};
    use crate::{config::SearchConfig, error::RequestMeta};

    #[test]
    fn purchase_cost_computes_unit_cost_and_weighted_average() {
        let (total, unit, weighted) = compute_purchase_costs(
            Decimal::from_str("10").unwrap(),
            Decimal::from_str("500.00").unwrap(),
            None,
            Decimal::from_str("10").unwrap(),
            Decimal::from_str("30.00").unwrap(),
        );
        assert_eq!(total, Decimal::from_str("500.00").unwrap());
        assert_eq!(unit, Decimal::from_str("50.00").unwrap());
        assert_eq!(weighted, Decimal::from_str("40.00").unwrap());
    }

    fn meta() -> RequestMeta {
        RequestMeta {
            transaction_id: Uuid::new_v4(),
        }
    }

    #[test]
    fn void_refund_query_validation_rejects_bad_event_type_dates_and_bounds() {
        let cfg = SearchConfig::default();

        let valid = parse_void_refund_filters(
            VoidRefundListQuery {
                event_type: Some("refund".to_owned()),
                search: Some("Latte".to_owned()),
                from: Some("01-10-2026".to_owned()),
                to: Some("18-10-2026".to_owned()),
                limit: Some(50),
                offset: Some(10),
            },
            &cfg,
            meta(),
        )
        .unwrap();
        assert_eq!(valid.event_type.as_deref(), Some("refund"));
        assert_eq!(valid.limit, 50);
        assert_eq!(valid.offset, 10);

        assert!(
            parse_void_refund_filters(
                VoidRefundListQuery {
                    event_type: Some("unknown_event".to_owned()),
                    ..Default::default()
                },
                &cfg,
                meta(),
            )
            .is_err()
        );
        assert!(
            parse_void_refund_filters(
                VoidRefundListQuery {
                    from: Some("20-10-2026".to_owned()),
                    to: Some("10-10-2026".to_owned()),
                    ..Default::default()
                },
                &cfg,
                meta(),
            )
            .is_err()
        );
        assert!(
            parse_void_refund_filters(
                VoidRefundListQuery {
                    offset: Some(-1),
                    ..Default::default()
                },
                &cfg,
                meta(),
            )
            .is_err()
        );
        assert!(
            parse_void_refund_filters(
                VoidRefundListQuery {
                    limit: Some(501),
                    ..Default::default()
                },
                &cfg,
                meta(),
            )
            .is_err()
        );
    }
}
