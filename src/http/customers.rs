use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, patch},
};
use chrono::{DateTime, Utc};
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
            "/api/v1/reservations",
            get(list_reservations).post(create_reservation),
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
                WHERE cafe_id = $1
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

async fn list_reservations(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_read(&auth, "tables", meta)?;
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
    require_write(&auth, "tables", meta)?;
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

async fn update_reservation_status(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(reservation_id): Path<Uuid>,
    Json(request): Json<ReservationStatusRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, "tables", meta)?;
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
    sqlx::query_scalar::<_, i64>("SELECT id FROM customers WHERE hash_id = $1 AND cafe_id = $2")
        .bind(hash_id)
        .bind(cafe_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| {
            ApiError::validation(meta, "customer_hash_id is not valid.", "customer_hash_id")
        })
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
