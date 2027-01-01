use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, patch, post, put},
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
    cache,
    search::{self, SearchMode, SearchQueryPlan},
    success,
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct CustomerRequest {
    #[validate(length(min = 1, max = 150))]
    name: Option<String>,
    #[validate(length(min = 4, max = 30))]
    phone_number: String,
    #[validate(length(min = 1, max = 10))]
    #[serde(default = "default_iso_code")]
    iso_code: String,
    #[validate(email, length(max = 255))]
    email: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReservationRequest {
    customer_hash_id: Option<Uuid>,
    #[validate(length(min = 1, max = 150))]
    customer_name: Option<String>,
    #[validate(length(max = 30))]
    phone_number: Option<String>,
    #[validate(length(max = 10))]
    iso_code: Option<String>,
    table_hash_id: Option<Uuid>,
    #[validate(length(max = 100))]
    table_name: Option<String>,
    reservation_date_time: DateTime<Utc>,
    #[validate(range(min = 1, max = 100))]
    number_of_people: i32,
    #[validate(length(max = 100))]
    occasion: Option<String>,
    #[validate(length(max = 4000))]
    notes: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReservationStatusRequest {
    #[validate(range(min = 0, max = 4))]
    status: i16,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct LoyaltyPointsRequest {
    #[validate(range(min = 1, max = 1_000_000))]
    points: i64,
    bill_amount: Option<Decimal>,
    order_hash_id: Option<Uuid>,
    invoice_hash_id: Option<Uuid>,
    #[validate(length(max = 500))]
    notes: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct LoyaltyAdjustRequest {
    points_delta: i64,
    #[validate(length(max = 500))]
    notes: Option<String>,
}

#[derive(Debug, Serialize, serde::Deserialize)]
struct CustomerData {
    hash_id: Uuid,
    name: Option<String>,
    phone_number: String,
    iso_code: String,
    email: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
struct CustomerSearchQuery {
    search: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Serialize)]
struct ReservationData {
    hash_id: Uuid,
    customer_hash_id: Option<Uuid>,
    customer_name: Option<String>,
    phone_number: Option<String>,
    iso_code: Option<String>,
    table_hash_id: Option<Uuid>,
    table_name: Option<String>,
    reservation_date_time: DateTime<Utc>,
    number_of_people: i32,
    status: i16,
    status_name: &'static str,
    occasion: Option<String>,
    notes: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/customers",
            get(list_customers).post(create_customer),
        )
        .route(
            "/api/v1/customers/{customer_id}",
            get(get_customer)
                .put(update_customer)
                .patch(update_customer)
                .delete(delete_customer),
        )
        .route(
            "/api/v1/customers/{customer_id}/loyalty",
            get(get_customer_loyalty),
        )
        .route(
            "/api/v1/customers/{customer_id}/loyalty/earn",
            post(earn_customer_loyalty),
        )
        .route(
            "/api/v1/customers/{customer_id}/loyalty/redeem",
            post(redeem_customer_loyalty),
        )
        .route(
            "/api/v1/customers/{customer_id}/loyalty/adjust",
            post(adjust_customer_loyalty),
        )
        .route("/api/v1/loyalty/leaderboard", get(loyalty_leaderboard))
        .route(
            "/api/v1/reservations",
            get(list_reservations).post(create_reservation),
        )
        .route(
            "/api/v1/reservations/{reservation_id}",
            put(update_reservation)
                .patch(update_reservation)
                .delete(delete_reservation),
        )
        .route(
            "/api/v1/reservations/{reservation_id}/status",
            patch(update_reservation_status),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_read(
    auth: &AuthContext,
    permission_area: &str,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let read = format!("{permission_area}:read");
    let write = format!("{permission_area}:write");
    if auth.has_permission(&read) || auth.has_permission(&write) {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_write(
    auth: &AuthContext,
    permission_area: &str,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if auth.has_permission(&format!("{permission_area}:write")) {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_any_permission(
    auth: &AuthContext,
    permissions: &[&str],
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if permissions.iter().any(|perm| auth.has_permission(perm)) {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn list_customers(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<CustomerSearchQuery>,
) -> Result<Response, ApiError> {
    require_read(&auth, "customers", meta)?;
    let plan = SearchQueryPlan::build_with_config(query.search, &state.search, meta)?;
    let limit = search::parse_limit(
        query.limit,
        state.search.max_limit,
        state.search.max_limit,
        meta,
    )?;
    let cache_filter = format!(
        "customers:mode={:?}:q={}:limit={limit}",
        plan.mode, plan.raw_normalized
    );
    let cache_key =
        cache::versioned_key(&state.redis, auth.cafe_id, "customers", &cache_filter).await;
    if let Some(key) = &cache_key
        && let Some(customers) = cache::get::<Vec<CustomerData>>(&state.redis, key).await
    {
        return Ok(success(
            meta,
            StatusCode::OK,
            "Customers retrieved successfully.",
            customers,
        ));
    }
    let rows = match plan.mode {
        SearchMode::Empty => {
            sqlx::query(
                r#"
                SELECT hash_id, name, phone_number, iso_code, email, created_at, updated_at
                FROM customers
                WHERE cafe_id = $1 AND is_deleted = FALSE
                ORDER BY updated_at DESC
                LIMIT $2
                "#,
            )
            .bind(auth.cafe_id)
            .bind(limit)
            .fetch_all(&state.pool)
            .await
        }
        SearchMode::PrefixOnly => {
            sqlx::query(
                r#"
                SELECT hash_id, name, phone_number, iso_code, email, created_at, updated_at
                FROM customers
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND (lower(name) LIKE $2 ESCAPE E'\\'
                       OR phone_number LIKE $2 ESCAPE E'\\'
                       OR lower(email) LIKE $2 ESCAPE E'\\')
                ORDER BY updated_at DESC
                LIMIT $3
                "#,
            )
            .bind(auth.cafe_id)
            .bind(&plan.prefix_pattern)
            .bind(limit)
            .fetch_all(&state.pool)
            .await
        }
        SearchMode::Full => {
            let fuzzy = plan.fuzzy_term.as_deref().unwrap_or(&plan.raw_normalized);
            sqlx::query(
                r#"
                SELECT hash_id, name, phone_number, iso_code, email, created_at, updated_at
                FROM customers
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND (
                      lower(name) LIKE $2 ESCAPE E'\\'
                      OR phone_number LIKE $2 ESCAPE E'\\'
                      OR lower(email) LIKE $2 ESCAPE E'\\'
                      OR (name IS NOT NULL AND (lower(name) % $3 OR $3 <% lower(name)))
                      OR (email IS NOT NULL AND (lower(email) % $3 OR $3 <% lower(email)))
                      OR phone_number % $3
                  )
                ORDER BY
                    CASE
                        WHEN lower(name) = $3 OR phone_number = $3 OR lower(email) = $3 THEN 4
                        WHEN lower(name) LIKE $4 ESCAPE E'\\'
                             OR phone_number LIKE $4 ESCAPE E'\\'
                             OR lower(email) LIKE $4 ESCAPE E'\\' THEN 3
                        WHEN lower(name) LIKE $2 ESCAPE E'\\'
                             OR phone_number LIKE $2 ESCAPE E'\\'
                             OR lower(email) LIKE $2 ESCAPE E'\\' THEN 2
                        ELSE 1
                    END DESC,
                    GREATEST(
                        COALESCE(similarity(lower(name), $3)::float8, 0.0::float8),
                        COALESCE(word_similarity($3, lower(name))::float8, 0.0::float8),
                        similarity(phone_number, $3)::float8,
                        COALESCE(similarity(lower(email), $3)::float8, 0.0::float8)
                    ) DESC,
                    updated_at DESC
                LIMIT $5
                "#,
            )
            .bind(auth.cafe_id)
            .bind(&plan.contains_pattern)
            .bind(fuzzy)
            .bind(&plan.prefix_pattern)
            .bind(limit)
            .fetch_all(&state.pool)
            .await
        }
    }
    .map_err(|error| ApiError::internal(meta, error))?;
    let customers = rows
        .iter()
        .map(|row| map_customer(row, meta))
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(key) = &cache_key {
        cache::set(&state.redis, key, &customers).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Customers retrieved successfully.",
        customers,
    ))
}

async fn create_customer(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CustomerRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, "customers", meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO customers
            (cafe_id, name, phone_number, iso_code, email, created_by)
        VALUES ($1, $2, $3, $4, $5, $6)
        RETURNING hash_id, name, phone_number, iso_code, email, created_at, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.name)
    .bind(&request.phone_number)
    .bind(&request.iso_code)
    .bind(&request.email)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| map_customer_write_error(meta, error))?;
    let hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "customer.created",
        "customer",
        Some(hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "customers").await;
    let customer = map_customer(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Customer created successfully.",
        customer,
    ))
}

async fn get_customer(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(customer_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_read(&auth, "customers", meta)?;
    let row = sqlx::query(
        "SELECT hash_id, name, phone_number, iso_code, email, created_at, updated_at \
         FROM customers WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
    )
    .bind(customer_id)
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let customer = map_customer(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Customer retrieved successfully.",
        customer,
    ))
}

async fn update_customer(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(customer_id): Path<Uuid>,
    Json(request): Json<CustomerRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, "customers", meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        UPDATE customers
        SET name = $1,
            phone_number = $2,
            iso_code = $3,
            email = $4,
            updated_at = NOW()
        WHERE hash_id = $5 AND cafe_id = $6 AND is_deleted = FALSE
        RETURNING hash_id, name, phone_number, iso_code, email, created_at, updated_at
        "#,
    )
    .bind(&request.name)
    .bind(&request.phone_number)
    .bind(&request.iso_code)
    .bind(&request.email)
    .bind(customer_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| map_customer_write_error(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "customer.updated",
        "customer",
        Some(customer_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "customers").await;
    let customer = map_customer(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Customer updated successfully.",
        customer,
    ))
}

async fn delete_customer(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(customer_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_write(&auth, "customers", meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let res = sqlx::query(
        "UPDATE customers SET is_deleted = TRUE, updated_at = NOW() \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
    )
    .bind(customer_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, 'customers', $2) \
         ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(auth.cafe_id)
    .bind(customer_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "customer.deleted",
        "customer",
        Some(customer_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "customers").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Customer deleted successfully.",
        Option::<()>::None,
    ))
}

async fn get_customer_loyalty(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(customer_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_read(&auth, "customers", meta)?;
    let cid = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM customers WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
    )
    .bind(customer_id)
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;

    let profile = sqlx::query(
        r#"
        SELECT points_balance, lifetime_points_earned, lifetime_points_redeemed,
               tier, total_spent, total_visits, last_visit_date, created_at, modified_at
        FROM customer_loyalty
        WHERE cafe_id = $1 AND customer_id = $2
        "#,
    )
    .bind(auth.cafe_id)
    .bind(cid)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let tx_rows = sqlx::query(
        r#"
        SELECT hash_id, transaction_type, points, bill_amount, notes, created_date
        FROM loyalty_transactions
        WHERE cafe_id = $1 AND customer_id = $2
        ORDER BY created_date DESC, id DESC
        LIMIT 100
        "#,
    )
    .bind(auth.cafe_id)
    .bind(cid)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let history = tx_rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "transaction_type": row.try_get::<String, _>("transaction_type")?,
                "points": row.try_get::<i64, _>("points")?,
                "bill_amount": row.try_get::<Option<Decimal>, _>("bill_amount")?,
                "notes": row.try_get::<Option<String>, _>("notes")?,
                "created_date": row.try_get::<DateTime<Utc>, _>("created_date")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;

    let summary = match profile {
        Some(row) => serde_json::json!({
            "customer_hash_id": customer_id,
            "points_balance": row.try_get::<i64, _>("points_balance").map_err(|e| ApiError::internal(meta, e))?,
            "lifetime_points_earned": row.try_get::<i64, _>("lifetime_points_earned").map_err(|e| ApiError::internal(meta, e))?,
            "lifetime_points_redeemed": row.try_get::<i64, _>("lifetime_points_redeemed").map_err(|e| ApiError::internal(meta, e))?,
            "tier": row.try_get::<String, _>("tier").map_err(|e| ApiError::internal(meta, e))?,
            "total_spent": row.try_get::<Decimal, _>("total_spent").map_err(|e| ApiError::internal(meta, e))?,
            "total_visits": row.try_get::<i64, _>("total_visits").map_err(|e| ApiError::internal(meta, e))?,
            "last_visit_date": row.try_get::<Option<DateTime<Utc>>, _>("last_visit_date").map_err(|e| ApiError::internal(meta, e))?,
            "transactions": history,
        }),
        None => serde_json::json!({
            "customer_hash_id": customer_id,
            "points_balance": 0,
            "lifetime_points_earned": 0,
            "lifetime_points_redeemed": 0,
            "tier": "Bronze",
            "total_spent": Decimal::ZERO,
            "total_visits": 0,
            "last_visit_date": Option::<DateTime<Utc>>::None,
            "transactions": history,
        }),
    };
    Ok(success(
        meta,
        StatusCode::OK,
        "Customer loyalty retrieved successfully.",
        summary,
    ))
}

async fn earn_customer_loyalty(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(customer_id): Path<Uuid>,
    Json(request): Json<LoyaltyPointsRequest>,
) -> Result<Response, ApiError> {
    mutate_loyalty(
        state,
        meta,
        auth,
        customer_id,
        "EARNED",
        request.points,
        request.bill_amount,
        request.order_hash_id,
        request.invoice_hash_id,
        request.notes,
    )
    .await
}

async fn redeem_customer_loyalty(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(customer_id): Path<Uuid>,
    Json(request): Json<LoyaltyPointsRequest>,
) -> Result<Response, ApiError> {
    mutate_loyalty(
        state,
        meta,
        auth,
        customer_id,
        "REDEEMED",
        -request.points,
        request.bill_amount,
        request.order_hash_id,
        request.invoice_hash_id,
        request.notes,
    )
    .await
}

async fn adjust_customer_loyalty(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(customer_id): Path<Uuid>,
    Json(request): Json<LoyaltyAdjustRequest>,
) -> Result<Response, ApiError> {
    validate_payload(&request, meta)?;
    if request.points_delta == 0 {
        return Err(ApiError::validation(
            meta,
            "points_delta must be non-zero.",
            "points_delta",
        ));
    }
    mutate_loyalty(
        state,
        meta,
        auth,
        customer_id,
        "ADJUSTED",
        request.points_delta,
        None,
        None,
        None,
        request.notes,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn mutate_loyalty(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    customer_id: Uuid,
    tx_type: &'static str,
    delta: i64,
    bill_amount: Option<Decimal>,
    order_hash_id: Option<Uuid>,
    invoice_hash_id: Option<Uuid>,
    notes: Option<String>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("customers:write") && !auth.has_permission("invoices:write") {
        return Err(ApiError::forbidden(meta));
    }
    if delta == 0 {
        return Err(ApiError::validation(
            meta,
            "points must be non-zero.",
            "points",
        ));
    }
    if bill_amount.is_some_and(|b| b.is_sign_negative()) {
        return Err(ApiError::validation(
            meta,
            "bill_amount must be zero or greater.",
            "bill_amount",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let cid = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM customers WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(customer_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;

    sqlx::query(
        "INSERT INTO customer_loyalty (cafe_id, customer_id) VALUES ($1, $2) \
         ON CONFLICT (customer_id) DO NOTHING",
    )
    .bind(auth.cafe_id)
    .bind(cid)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let loyalty = sqlx::query(
        "SELECT points_balance, lifetime_points_earned, lifetime_points_redeemed, total_spent, total_visits \
         FROM customer_loyalty WHERE cafe_id = $1 AND customer_id = $2 FOR UPDATE",
    )
    .bind(auth.cafe_id)
    .bind(cid)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let balance: i64 = loyalty
        .try_get("points_balance")
        .map_err(|e| ApiError::internal(meta, e))?;
    let earned: i64 = loyalty
        .try_get("lifetime_points_earned")
        .map_err(|e| ApiError::internal(meta, e))?;
    let redeemed: i64 = loyalty
        .try_get("lifetime_points_redeemed")
        .map_err(|e| ApiError::internal(meta, e))?;
    let total_spent: Decimal = loyalty
        .try_get("total_spent")
        .map_err(|e| ApiError::internal(meta, e))?;
    let total_visits: i64 = loyalty
        .try_get("total_visits")
        .map_err(|e| ApiError::internal(meta, e))?;

    let next_balance = balance
        .checked_add(delta)
        .ok_or_else(|| ApiError::conflict(meta))?;
    if next_balance < 0 {
        return Err(ApiError::conflict(meta));
    }
    let next_earned = if delta > 0 { earned + delta } else { earned };
    let next_redeemed = if tx_type == "REDEEMED" && delta < 0 {
        redeemed + delta.abs()
    } else {
        redeemed
    };
    let next_tier = loyalty_tier_for_lifetime_points(next_earned);
    let added_spend = bill_amount.unwrap_or(Decimal::ZERO);
    let added_visit = if tx_type == "EARNED" { 1 } else { 0 };

    sqlx::query(
        r#"
        UPDATE customer_loyalty
        SET points_balance = $1,
            lifetime_points_earned = $2,
            lifetime_points_redeemed = $3,
            tier = $4,
            total_spent = $5,
            total_visits = $6,
            last_visit_date = CASE WHEN $7 > 0 THEN NOW() ELSE last_visit_date END,
            modified_at = NOW()
        WHERE cafe_id = $8 AND customer_id = $9
        "#,
    )
    .bind(next_balance)
    .bind(next_earned)
    .bind(next_redeemed)
    .bind(next_tier)
    .bind(total_spent + added_spend)
    .bind(total_visits + added_visit)
    .bind(added_visit)
    .bind(auth.cafe_id)
    .bind(cid)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let order_id = match order_hash_id {
        Some(h) => sqlx::query_scalar::<_, i64>(
            "SELECT id FROM orders WHERE hash_id = $1 AND cafe_id = $2",
        )
        .bind(h)
        .bind(auth.cafe_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?,
        None => None,
    };
    let invoice_id = match invoice_hash_id {
        Some(h) => sqlx::query_scalar::<_, i64>(
            "SELECT id FROM invoices WHERE hash_id = $1 AND cafe_id = $2",
        )
        .bind(h)
        .bind(auth.cafe_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?,
        None => None,
    };

    let tx_hash_id = sqlx::query_scalar::<_, Uuid>(
        r#"
        INSERT INTO loyalty_transactions
            (cafe_id, customer_id, order_id, invoice_id, transaction_type, points, bill_amount, notes)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(cid)
    .bind(order_id)
    .bind(invoice_id)
    .bind(tx_type)
    .bind(delta)
    .bind(bill_amount)
    .bind(&notes)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "customer.loyalty_updated",
        "customer_loyalty",
        Some(tx_hash_id),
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
        "Customer loyalty updated successfully.",
        serde_json::json!({
            "transaction_hash_id": tx_hash_id,
            "customer_hash_id": customer_id,
            "points_balance": next_balance,
            "lifetime_points_earned": next_earned,
            "lifetime_points_redeemed": next_redeemed,
            "tier": next_tier,
        }),
    ))
}

pub(super) async fn record_invoice_loyalty_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    customer_id: i64,
    order_id: i64,
    invoice_id: i64,
    grand_total: Decimal,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    use rust_decimal::prelude::ToPrimitive;
    if grand_total <= Decimal::ZERO {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO customer_loyalty (cafe_id, customer_id) VALUES ($1, $2) \
         ON CONFLICT (customer_id) DO NOTHING",
    )
    .bind(cafe_id)
    .bind(customer_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let loyalty = sqlx::query(
        "SELECT points_balance, lifetime_points_earned, total_spent, total_visits \
         FROM customer_loyalty WHERE cafe_id = $1 AND customer_id = $2 FOR UPDATE",
    )
    .bind(cafe_id)
    .bind(customer_id)
    .fetch_one(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let balance: i64 = loyalty
        .try_get("points_balance")
        .map_err(|error| ApiError::internal(meta, error))?;
    let earned: i64 = loyalty
        .try_get("lifetime_points_earned")
        .map_err(|error| ApiError::internal(meta, error))?;
    let total_spent: Decimal = loyalty
        .try_get("total_spent")
        .map_err(|error| ApiError::internal(meta, error))?;
    let total_visits: i64 = loyalty
        .try_get("total_visits")
        .map_err(|error| ApiError::internal(meta, error))?;

    let delta = (grand_total / Decimal::from(10))
        .floor()
        .to_i64()
        .unwrap_or(0)
        .max(0);
    let next_balance = balance.saturating_add(delta);
    let next_earned = earned.saturating_add(delta);
    let next_tier = loyalty_tier_for_lifetime_points(next_earned);

    sqlx::query(
        r#"
        UPDATE customer_loyalty
        SET points_balance = $1,
            lifetime_points_earned = $2,
            tier = $3,
            total_spent = $4,
            total_visits = $5,
            last_visit_date = NOW(),
            modified_at = NOW()
        WHERE cafe_id = $6 AND customer_id = $7
        "#,
    )
    .bind(next_balance)
    .bind(next_earned)
    .bind(next_tier)
    .bind(total_spent + grand_total)
    .bind(total_visits + 1)
    .bind(cafe_id)
    .bind(customer_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    if delta > 0 {
        sqlx::query(
            r#"
            INSERT INTO loyalty_transactions
                (cafe_id, customer_id, order_id, invoice_id, transaction_type, points, bill_amount, notes)
            VALUES ($1, $2, $3, $4, 'EARNED', $5, $6, 'Auto-earned on invoice settlement')
            "#,
        )
        .bind(cafe_id)
        .bind(customer_id)
        .bind(order_id)
        .bind(invoice_id)
        .bind(delta)
        .bind(grand_total)
        .execute(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    Ok(())
}

async fn loyalty_leaderboard(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_read(&auth, "customers", meta)?;
    let rows = sqlx::query(
        r#"
        SELECT c.hash_id AS customer_hash_id, c.name, c.phone_number,
               cl.points_balance, cl.lifetime_points_earned, cl.tier,
               cl.total_spent, cl.total_visits
        FROM customer_loyalty cl
        JOIN customers c ON c.id = cl.customer_id
        WHERE cl.cafe_id = $1 AND c.is_deleted = FALSE
        ORDER BY cl.lifetime_points_earned DESC, cl.points_balance DESC
        LIMIT 100
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let list = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "customer_hash_id": row.try_get::<Uuid, _>("customer_hash_id")?,
                "name": row.try_get::<Option<String>, _>("name")?,
                "phone_number": row.try_get::<String, _>("phone_number")?,
                "points_balance": row.try_get::<i64, _>("points_balance")?,
                "lifetime_points_earned": row.try_get::<i64, _>("lifetime_points_earned")?,
                "tier": row.try_get::<String, _>("tier")?,
                "total_spent": row.try_get::<Decimal, _>("total_spent")?,
                "total_visits": row.try_get::<i64, _>("total_visits")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Loyalty leaderboard retrieved successfully.",
        list,
    ))
}

fn loyalty_tier_for_lifetime_points(lifetime_points: i64) -> &'static str {
    if lifetime_points >= 5_000 {
        "Platinum"
    } else if lifetime_points >= 1_500 {
        "Gold"
    } else if lifetime_points >= 500 {
        "Silver"
    } else {
        "Bronze"
    }
}

async fn list_reservations(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_any_permission(
        &auth,
        &["tables:read", "tables:write", "reservations:write"],
        meta,
    )?;
    let rows = sqlx::query(
        r#"
        SELECT r.hash_id, c.hash_id AS customer_hash_id,
               r.customer_name, r.phone_number, r.iso_code,
               t.hash_id AS table_hash_id, r.table_name,
               r.reservation_date_time, r.number_of_people, r.status,
               r.occasion, r.notes, r.created_at, r.updated_at
        FROM reservations r
        LEFT JOIN customers c ON c.id = r.customer_id
        LEFT JOIN table_info t ON t.id = r.table_id
        WHERE r.cafe_id = $1
        ORDER BY r.reservation_date_time DESC
        LIMIT 500
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let reservations = rows
        .iter()
        .map(|row| map_reservation(row, meta))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Reservations retrieved successfully.",
        reservations,
    ))
}

async fn create_reservation(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ReservationRequest>,
) -> Result<Response, ApiError> {
    require_any_permission(&auth, &["tables:write", "reservations:write"], meta)?;
    validate_payload(&request, meta)?;
    if request.reservation_date_time <= Utc::now() {
        return Err(ApiError::validation(
            meta,
            "reservation_date_time must be in the future.",
            "reservation_date_time",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let customer_id = resolve_customer(
        &mut transaction,
        auth.cafe_id,
        request.customer_hash_id,
        meta,
    )
    .await?;
    let table_id =
        resolve_table(&mut transaction, auth.cafe_id, request.table_hash_id, meta).await?;
    ensure_no_reservation_conflict(
        &mut transaction,
        auth.cafe_id,
        table_id,
        request.reservation_date_time,
        None,
        meta,
    )
    .await?;
    let row = sqlx::query(
        r#"
        INSERT INTO reservations
            (cafe_id, customer_id, customer_name, phone_number, iso_code,
             table_id, table_name, reservation_date_time, number_of_people,
             status, occasion, notes, created_by, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 0, $10, $11, $12, $12)
        RETURNING hash_id, customer_id, customer_name, phone_number, iso_code,
                  table_id, table_name, reservation_date_time, number_of_people,
                  status, occasion, notes, created_at, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(customer_id)
    .bind(&request.customer_name)
    .bind(&request.phone_number)
    .bind(&request.iso_code)
    .bind(table_id)
    .bind(&request.table_name)
    .bind(request.reservation_date_time)
    .bind(request.number_of_people)
    .bind(&request.occasion)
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
        "reservation.created",
        "reservation",
        Some(hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let reservation = fetch_reservation(&state.pool, auth.cafe_id, hash_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Reservation created successfully.",
        reservation,
    ))
}

async fn update_reservation(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(reservation_id): Path<Uuid>,
    Json(request): Json<ReservationRequest>,
) -> Result<Response, ApiError> {
    require_any_permission(&auth, &["tables:write", "reservations:write"], meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing = sqlx::query(
        "SELECT id, status FROM reservations WHERE hash_id = $1 AND cafe_id = $2 FOR UPDATE",
    )
    .bind(reservation_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let existing_id: i64 = existing
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing_status: i16 = existing
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    if matches!(existing_status, 3 | 4) {
        return Err(ApiError::conflict(meta));
    }
    let customer_id = resolve_customer(
        &mut transaction,
        auth.cafe_id,
        request.customer_hash_id,
        meta,
    )
    .await?;
    let table_id =
        resolve_table(&mut transaction, auth.cafe_id, request.table_hash_id, meta).await?;
    ensure_no_reservation_conflict(
        &mut transaction,
        auth.cafe_id,
        table_id,
        request.reservation_date_time,
        Some(existing_id),
        meta,
    )
    .await?;
    sqlx::query(
        r#"
        UPDATE reservations
        SET customer_id = $1,
            customer_name = $2,
            phone_number = $3,
            iso_code = $4,
            table_id = $5,
            table_name = $6,
            reservation_date_time = $7,
            number_of_people = $8,
            occasion = $9,
            notes = $10,
            updated_by = $11,
            updated_at = NOW()
        WHERE id = $12 AND cafe_id = $13
        "#,
    )
    .bind(customer_id)
    .bind(&request.customer_name)
    .bind(&request.phone_number)
    .bind(&request.iso_code)
    .bind(table_id)
    .bind(&request.table_name)
    .bind(request.reservation_date_time)
    .bind(request.number_of_people)
    .bind(&request.occasion)
    .bind(&request.notes)
    .bind(auth.user_id)
    .bind(existing_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "reservation.updated",
        "reservation",
        Some(reservation_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let reservation = fetch_reservation(&state.pool, auth.cafe_id, reservation_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Reservation updated successfully.",
        reservation,
    ))
}

async fn delete_reservation(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(reservation_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_any_permission(&auth, &["tables:write", "reservations:write"], meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let res = sqlx::query(
        "UPDATE reservations SET status = 4, updated_by = $1, updated_at = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND status <> 4",
    )
    .bind(auth.user_id)
    .bind(reservation_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "reservation.cancelled",
        "reservation",
        Some(reservation_id),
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
        "Reservation cancelled successfully.",
        Option::<()>::None,
    ))
}

async fn ensure_no_reservation_conflict(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    table_id: Option<i64>,
    when: DateTime<Utc>,
    exclude_id: Option<i64>,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let Some(table_id) = table_id else {
        return Ok(());
    };
    let conflict: bool = sqlx::query_scalar(
        r#"
        SELECT EXISTS (
            SELECT 1
            FROM reservations
            WHERE cafe_id = $1
              AND table_id = $2
              AND status IN (0, 1)
              AND ($3::bigint IS NULL OR id <> $3)
              AND ABS(EXTRACT(EPOCH FROM (reservation_date_time - $4))) < 7200
        )
        "#,
    )
    .bind(cafe_id)
    .bind(table_id)
    .bind(exclude_id)
    .bind(when)
    .fetch_one(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if conflict {
        return Err(ApiError::conflict(meta));
    }
    Ok(())
}

async fn update_reservation_status(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(reservation_id): Path<Uuid>,
    Json(request): Json<ReservationStatusRequest>,
) -> Result<Response, ApiError> {
    require_any_permission(&auth, &["tables:write", "reservations:write"], meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let result = sqlx::query(
        "UPDATE reservations SET status = $1, updated_by = $2, updated_at = NOW() \
         WHERE hash_id = $3 AND cafe_id = $4",
    )
    .bind(request.status)
    .bind(auth.user_id)
    .bind(reservation_id)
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
        "reservation.status_updated",
        "reservation",
        Some(reservation_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let reservation = fetch_reservation(&state.pool, auth.cafe_id, reservation_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Reservation status updated successfully.",
        reservation,
    ))
}

async fn fetch_reservation(
    pool: &sqlx::PgPool,
    cafe_id: i64,
    reservation_id: Uuid,
    meta: RequestMeta,
) -> Result<ReservationData, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT r.hash_id, c.hash_id AS customer_hash_id,
               r.customer_name, r.phone_number, r.iso_code,
               t.hash_id AS table_hash_id, r.table_name,
               r.reservation_date_time, r.number_of_people, r.status,
               r.occasion, r.notes, r.created_at, r.updated_at
        FROM reservations r
        LEFT JOIN customers c ON c.id = r.customer_id
        LEFT JOIN table_info t ON t.id = r.table_id
        WHERE r.hash_id = $1 AND r.cafe_id = $2
        "#,
    )
    .bind(reservation_id)
    .bind(cafe_id)
    .fetch_one(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    map_reservation(&row, meta)
}

async fn resolve_customer(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    customer_hash_id: Option<Uuid>,
    meta: RequestMeta,
) -> Result<Option<i64>, ApiError> {
    let Some(hash_id) = customer_hash_id else {
        return Ok(None);
    };
    sqlx::query_scalar::<_, i64>(
        "SELECT id FROM customers WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
    )
    .bind(hash_id)
    .bind(cafe_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::validation(meta, "customer_hash_id is not valid.", "customer_hash_id"))
    .map(Some)
}

async fn resolve_table(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    table_hash_id: Option<Uuid>,
    meta: RequestMeta,
) -> Result<Option<i64>, ApiError> {
    let Some(hash_id) = table_hash_id else {
        return Ok(None);
    };
    sqlx::query_scalar::<_, i64>("SELECT id FROM table_info WHERE hash_id = $1 AND cafe_id = $2")
        .bind(hash_id)
        .bind(cafe_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::validation(meta, "table_hash_id is not valid.", "table_hash_id"))
        .map(Some)
}

fn map_customer(row: &sqlx::postgres::PgRow, meta: RequestMeta) -> Result<CustomerData, ApiError> {
    Ok(CustomerData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        name: row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?,
        phone_number: row
            .try_get("phone_number")
            .map_err(|error| ApiError::internal(meta, error))?,
        iso_code: row
            .try_get("iso_code")
            .map_err(|error| ApiError::internal(meta, error))?,
        email: row
            .try_get("email")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

fn map_reservation(
    row: &sqlx::postgres::PgRow,
    meta: RequestMeta,
) -> Result<ReservationData, ApiError> {
    let status: i16 = row
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(ReservationData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        customer_hash_id: row
            .try_get("customer_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        customer_name: row
            .try_get("customer_name")
            .map_err(|error| ApiError::internal(meta, error))?,
        phone_number: row
            .try_get("phone_number")
            .map_err(|error| ApiError::internal(meta, error))?,
        iso_code: row
            .try_get("iso_code")
            .map_err(|error| ApiError::internal(meta, error))?,
        table_hash_id: row
            .try_get("table_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        table_name: row
            .try_get("table_name")
            .map_err(|error| ApiError::internal(meta, error))?,
        reservation_date_time: row
            .try_get("reservation_date_time")
            .map_err(|error| ApiError::internal(meta, error))?,
        number_of_people: row
            .try_get("number_of_people")
            .map_err(|error| ApiError::internal(meta, error))?,
        status,
        status_name: reservation_status_name(status),
        occasion: row
            .try_get("occasion")
            .map_err(|error| ApiError::internal(meta, error))?,
        notes: row
            .try_get("notes")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

fn reservation_status_name(status: i16) -> &'static str {
    match status {
        0 => "pending",
        1 => "confirmed",
        2 => "seated",
        3 => "completed",
        4 => "cancelled",
        _ => "unknown",
    }
}

fn map_customer_write_error(meta: RequestMeta, error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|database_error| database_error.code().as_deref() == Some("23505"))
    {
        ApiError::conflict(meta)
    } else {
        ApiError::internal(meta, error)
    }
}

fn default_iso_code() -> String {
    "+91".to_owned()
}

#[cfg(test)]
mod tests {
    use axum::{Extension, body::Body, http::Request, routing::get};
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::{ReservationRequest, list_customers};
    use crate::{
        config::RateLimitConfig,
        error::RequestMeta,
        http::{AppState, auth::AuthContext},
        security::TokenService,
    };

    #[test]
    fn reservation_timestamp_accepts_offsets_and_normalizes_to_utc() {
        let request: ReservationRequest = serde_json::from_value(serde_json::json!({
            "reservation_date_time": "2026-12-21T21:15:00+05:30",
            "number_of_people": 2
        }))
        .expect("RFC 3339 timestamps should deserialize");

        assert_eq!(
            request
                .reservation_date_time
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "2026-12-21T15:45:00Z"
        );
    }

    #[tokio::test]
    async fn list_customers_rejects_invalid_limit_and_overlong_search() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://localhost/coozy")
            .expect("valid lazy URL");
        let redis = redis::Client::open("redis://127.0.0.1/").expect("valid redis URL");
        let tokens = TokenService::new(
            b"development-only-test-secret-at-least-32-bytes",
            "coozy-test",
            "coozy-client-test",
            900,
        )
        .expect("valid key");
        let state = AppState::new(pool, redis, tokens, RateLimitConfig::default(), Vec::new());

        let app = axum::Router::new()
            .route("/api/v1/customers", get(list_customers))
            .with_state(state)
            .layer(Extension(AuthContext::for_test(
                1,
                &["owner"],
                &["customers:read"],
            )))
            .layer(Extension(RequestMeta {
                transaction_id: Uuid::new_v4(),
            }));

        for uri in [
            "/api/v1/customers?limit=0",
            "/api/v1/customers?limit=501",
            &format!("/api/v1/customers?search={}", "a".repeat(101)),
        ] {
            let res = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        }
    }
}
