use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::get,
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
    cache, success,
    validation::{
        deserialize_optional_quantity_text, resolve_quantity_with_unit, validate_duration_seconds,
    },
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct VariationRequest {
    #[validate(length(max = 150))]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_quantity_text")]
    #[validate(length(max = 50))]
    quantity: Option<String>,
    #[validate(length(max = 50))]
    purchase_unit: Option<String>,
    cost_price: Decimal,
    selling_price: Decimal,
    stock_quantity: Option<Decimal>,
    sort_order_index: Option<i32>,
    duration: Option<i32>,
    duration_seconds: Option<i32>,
    is_today_available: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReorderVariationsRequest {
    #[validate(length(min = 1, max = 500))]
    variation_ids: Vec<Uuid>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReviewRequest {
    customer_hash_id: Option<Uuid>,
    rating: Decimal,
    #[validate(length(max = 2000))]
    review_text: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct ComboItemInput {
    menu_item_hash_id: Uuid,
    variation_hash_id: Option<Uuid>,
    #[validate(range(min = 1, max = 100))]
    quantity: i32,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ComboRequest {
    #[validate(length(min = 1, max = 255))]
    name: String,
    #[validate(length(max = 4000))]
    description: Option<String>,
    original_price: Option<Decimal>,
    selling_price: Decimal,
    duration: Option<i32>,
    is_active: Option<bool>,
    sort_order_index: Option<i32>,
    #[validate(length(min = 1, max = 100))]
    #[validate(nested)]
    items: Vec<ComboItemInput>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReorderCombosRequest {
    #[validate(length(min = 1, max = 500))]
    combo_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize)]
struct VariationData {
    hash_id: Uuid,
    menu_item_hash_id: Uuid,
    name: Option<String>,
    quantity: Option<String>,
    purchase_unit: Option<String>,
    is_today_available: bool,
    cost_price: Decimal,
    selling_price: Decimal,
    stock_quantity: Decimal,
    sort_order_index: i32,
    duration: i32,
    duration_seconds: Option<i32>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/menu/items/{item_id}/variations",
            get(list_variations).post(create_variation),
        )
        .route(
            "/api/v1/menu/items/{item_id}/variations/reorder",
            axum::routing::put(reorder_variations),
        )
        .route(
            "/api/v1/menu/variations/{variation_id}",
            axum::routing::put(update_variation)
                .patch(update_variation)
                .delete(delete_variation),
        )
        .route(
            "/api/v1/menu/items/{item_id}/reviews",
            get(list_reviews).post(create_review),
        )
        .route(
            "/api/v1/menu/reviews/{review_id}",
            axum::routing::delete(delete_review),
        )
        .route("/api/v1/combos", get(list_combos).post(create_combo))
        .route(
            "/api/v1/combos/reorder",
            axum::routing::put(reorder_combos),
        )
        .route(
            "/api/v1/combos/{combo_id}",
            get(get_combo)
                .put(update_combo)
                .patch(update_combo)
                .delete(delete_combo),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_menu_read(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("menu:read") || auth.has_permission("menu:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_menu_write(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("menu:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn validate_rating(rating: Decimal, meta: RequestMeta) -> Result<(), ApiError> {
    if rating < Decimal::ONE || rating > Decimal::from(5) {
        return Err(ApiError::validation(
            meta,
            "rating must be between 1 and 5.",
            "rating",
        ));
    }
    Ok(())
}

async fn list_variations(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_menu_read(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT v.hash_id, i.hash_id AS menu_item_hash_id, v.name, v.quantity,
               v.purchase_unit, v.is_today_available, v.cost_price, v.selling_price,
               v.stock_quantity, v.sort_order_index, v.duration, v.duration_seconds,
               v.created_at, v.updated_at
        FROM menu_item_variations v
        JOIN menu_items i ON i.id = v.menu_item_id
        WHERE v.cafe_id = $1
          AND i.hash_id = $2
          AND i.cafe_id = $1
          AND i.is_deleted = FALSE
          AND v.is_deleted = FALSE
        ORDER BY v.sort_order_index ASC, v.id ASC
        "#,
    )
    .bind(auth.cafe_id)
    .bind(item_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let list = rows
        .iter()
        .map(|row| map_variation(row, meta))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu variations retrieved successfully.",
        list,
    ))
}

async fn create_variation(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
    Json(request): Json<VariationRequest>,
) -> Result<Response, ApiError> {
    require_menu_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let duration_seconds =
        validate_duration_seconds(meta, "duration_seconds", request.duration_seconds)?;
    if request.cost_price.is_sign_negative()
        || request.selling_price.is_sign_negative()
        || request.stock_quantity.is_some_and(|q| q.is_sign_negative())
        || request.duration.is_some_and(|d| d < 0)
        || request.sort_order_index.is_some_and(|s| s < 0)
    {
        return Err(ApiError::validation(
            meta,
            "Pricing, duration, sort_order_index, and stock fields must be non-negative.",
            "selling_price",
        ));
    }
    let variation_name = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let quantity =
        resolve_quantity_with_unit(request.quantity.clone(), request.purchase_unit.as_deref());
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let menu_item_row_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM menu_items WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(item_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;

    let sort_order_index = match request.sort_order_index {
        Some(v) => v,
        None => {
            normalize_and_next_variation_sort_order(
                &mut transaction,
                auth.cafe_id,
                menu_item_row_id,
                auth.user_id,
                meta,
            )
            .await?
        }
    };

    let row = sqlx::query(
        r#"
        WITH inserted AS (
            INSERT INTO menu_item_variations
                (cafe_id, menu_item_id, name, quantity, purchase_unit, is_today_available,
                 cost_price, selling_price, stock_quantity, sort_order_index, duration,
                 duration_seconds, created_by, updated_by)
            VALUES ($1, $2, $3, $4, $5, COALESCE($6, TRUE),
                    $7, $8, COALESCE($9, 0), $10, COALESCE($11, 15),
                    $12, $13, $13)
            RETURNING *
        )
        SELECT v.hash_id, $14::uuid AS menu_item_hash_id, v.name, v.quantity,
               v.purchase_unit, v.is_today_available, v.cost_price, v.selling_price,
               v.stock_quantity, v.sort_order_index, v.duration, v.duration_seconds,
               v.created_at, v.updated_at
        FROM inserted v
        "#,
    )
    .bind(auth.cafe_id)
    .bind(menu_item_row_id)
    .bind(variation_name)
    .bind(&quantity)
    .bind(&request.purchase_unit)
    .bind(request.is_today_available)
    .bind(request.cost_price)
    .bind(request.selling_price)
    .bind(request.stock_quantity)
    .bind(sort_order_index)
    .bind(request.duration)
    .bind(duration_seconds)
    .bind(auth.user_id)
    .bind(item_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let variation_hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    sync_item_simple_variation_flag(
        &mut transaction,
        auth.cafe_id,
        menu_item_row_id,
        auth.user_id,
        meta,
    )
    .await?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.variation_created",
        "menu_item_variation",
        Some(variation_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    let data = map_variation(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Menu variation created successfully.",
        data,
    ))
}

async fn update_variation(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(variation_id): Path<Uuid>,
    Json(request): Json<VariationRequest>,
) -> Result<Response, ApiError> {
    require_menu_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let duration_seconds =
        validate_duration_seconds(meta, "duration_seconds", request.duration_seconds)?;
    if request.cost_price.is_sign_negative()
        || request.selling_price.is_sign_negative()
        || request.stock_quantity.is_some_and(|q| q.is_sign_negative())
        || request.duration.is_some_and(|d| d < 0)
        || request.sort_order_index.is_some_and(|s| s < 0)
    {
        return Err(ApiError::validation(
            meta,
            "Pricing, duration, sort_order_index, and stock fields must be non-negative.",
            "selling_price",
        ));
    }
    let variation_name = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        WITH updated AS (
            UPDATE menu_item_variations
            SET name = $1,
                quantity = COALESCE($2, quantity),
                purchase_unit = COALESCE($3, purchase_unit),
                is_today_available = COALESCE($4, is_today_available),
                cost_price = $5,
                selling_price = $6,
                stock_quantity = COALESCE($7, stock_quantity),
                sort_order_index = COALESCE($8, sort_order_index),
                duration = COALESCE($9, duration),
                duration_seconds = COALESCE($10, duration_seconds),
                updated_by = $11,
                updated_at = NOW()
            WHERE hash_id = $12 AND cafe_id = $13 AND is_deleted = FALSE
            RETURNING *
        )
        SELECT v.hash_id, v.menu_item_id, i.hash_id AS menu_item_hash_id, v.name, v.quantity,
               v.purchase_unit, v.is_today_available, v.cost_price, v.selling_price,
               v.stock_quantity, v.sort_order_index, v.duration, v.duration_seconds,
               v.created_at, v.updated_at
        FROM updated v
        JOIN menu_items i ON i.id = v.menu_item_id
        "#,
    )
    .bind(variation_name)
    .bind(&request.quantity)
    .bind(&request.purchase_unit)
    .bind(request.is_today_available)
    .bind(request.cost_price)
    .bind(request.selling_price)
    .bind(request.stock_quantity)
    .bind(request.sort_order_index)
    .bind(request.duration)
    .bind(duration_seconds)
    .bind(auth.user_id)
    .bind(variation_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let menu_item_row_id: i64 = row
        .try_get("menu_item_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    sync_item_simple_variation_flag(
        &mut transaction,
        auth.cafe_id,
        menu_item_row_id,
        auth.user_id,
        meta,
    )
    .await?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.variation_updated",
        "menu_item_variation",
        Some(variation_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    let data = map_variation(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu variation updated successfully.",
        data,
    ))
}

async fn delete_variation(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(variation_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_menu_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted = sqlx::query(
        "UPDATE menu_item_variations SET is_deleted = TRUE, is_today_available = FALSE, \
         updated_by = $1, updated_at = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND is_deleted = FALSE \
         RETURNING menu_item_id, sort_order_index",
    )
    .bind(auth.user_id)
    .bind(variation_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let menu_item_row_id: i64 = deleted
        .try_get("menu_item_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted_sort_order: i32 = deleted
        .try_get("sort_order_index")
        .map_err(|error| ApiError::internal(meta, error))?;
    compact_variation_scope_after_removal(
        &mut transaction,
        auth.cafe_id,
        menu_item_row_id,
        deleted_sort_order,
        auth.user_id,
        meta,
    )
    .await?;
    sync_item_simple_variation_flag(
        &mut transaction,
        auth.cafe_id,
        menu_item_row_id,
        auth.user_id,
        meta,
    )
    .await?;
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, 'menu_item_variations', $2) \
         ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(auth.cafe_id)
    .bind(variation_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.variation_deleted",
        "menu_item_variation",
        Some(variation_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu variation deleted successfully.",
        Option::<()>::None,
    ))
}

async fn reorder_variations(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
    Json(request): Json<ReorderVariationsRequest>,
) -> Result<Response, ApiError> {
    require_menu_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut unique = std::collections::HashSet::new();
    if request.variation_ids.iter().any(|id| !unique.insert(*id)) {
        return Err(ApiError::validation(
            meta,
            "variation_ids must contain unique variation identifiers.",
            "variation_ids",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let menu_item_row_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM menu_items WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(item_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;

    let existing = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM menu_item_variations \
         WHERE cafe_id = $1 AND menu_item_id = $2 AND is_deleted = FALSE \
         ORDER BY id FOR UPDATE",
    )
    .bind(auth.cafe_id)
    .bind(menu_item_row_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if existing.len() != request.variation_ids.len() {
        return Err(ApiError::conflict(meta));
    }

    let updated = sqlx::query(
        r#"
        WITH requested AS (
            SELECT hash_id, (ordinality - 1)::INTEGER AS sort_order_index
            FROM unnest($1::UUID[]) WITH ORDINALITY AS item(hash_id, ordinality)
        )
        UPDATE menu_item_variations AS variation
        SET sort_order_index = requested.sort_order_index,
            updated_by = $2,
            updated_at = NOW()
        FROM requested
        WHERE variation.hash_id = requested.hash_id
          AND variation.cafe_id = $3
          AND variation.menu_item_id = $4
          AND variation.is_deleted = FALSE
        "#,
    )
    .bind(&request.variation_ids)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .bind(menu_item_row_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if updated.rows_affected() != request.variation_ids.len() as u64 {
        return Err(ApiError::conflict(meta));
    }

    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.variations_reordered",
        "menu_item_variation",
        Some(item_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu variations reordered successfully.",
        Option::<()>::None,
    ))
}

async fn list_reviews(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_menu_read(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT r.hash_id, c.hash_id AS customer_hash_id, c.name AS customer_name,
               r.rating, r.review_text, r.review_date, r.created_at
        FROM menu_item_reviews r
        JOIN menu_items m ON m.id = r.item_id
        LEFT JOIN customers c ON c.id = r.customer_id
        WHERE r.cafe_id = $1 AND m.cafe_id = $1 AND m.hash_id = $2
        ORDER BY r.review_date DESC, r.id DESC
        LIMIT 200
        "#,
    )
    .bind(auth.cafe_id)
    .bind(item_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let reviews = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "customer_hash_id": row.try_get::<Option<Uuid>, _>("customer_hash_id")?,
                "customer_name": row.try_get::<Option<String>, _>("customer_name")?,
                "rating": row.try_get::<Option<Decimal>, _>("rating")?,
                "review_text": row.try_get::<Option<String>, _>("review_text")?,
                "review_date": row.try_get::<DateTime<Utc>, _>("review_date")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu item reviews retrieved successfully.",
        reviews,
    ))
}

async fn create_review(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
    Json(request): Json<ReviewRequest>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("menu:write")
        && !auth.has_permission("orders:write")
        && !auth.has_permission("customers:write")
    {
        return Err(ApiError::forbidden(meta));
    }
    validate_payload(&request, meta)?;
    validate_rating(request.rating, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let menu_item_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM menu_items WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
    )
    .bind(item_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let customer_id = match request.customer_hash_id {
        Some(ch) => Some(
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM customers WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
            )
            .bind(ch)
            .bind(auth.cafe_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| {
                ApiError::validation(meta, "customer_hash_id is not valid.", "customer_hash_id")
            })?,
        ),
        None => None,
    };
    let hash_id = sqlx::query_scalar::<_, Uuid>(
        r#"
        INSERT INTO menu_item_reviews (cafe_id, item_id, customer_id, rating, review_text)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(menu_item_id)
    .bind(customer_id)
    .bind(request.rating.round_dp(2))
    .bind(&request.review_text)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.review_created",
        "menu_item_review",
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
        "Menu item review created successfully.",
        serde_json::json!({ "hash_id": hash_id }),
    ))
}

async fn delete_review(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(review_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_menu_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let res = sqlx::query("DELETE FROM menu_item_reviews WHERE hash_id = $1 AND cafe_id = $2")
        .bind(review_id)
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
        "menu.review_deleted",
        "menu_item_review",
        Some(review_id),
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
        "Menu item review deleted successfully.",
        Option::<()>::None,
    ))
}

async fn list_combos(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_menu_read(&auth, meta)?;
    let combos = sqlx::query(
        r#"
        SELECT id, hash_id, name, description, original_price, selling_price,
               duration, is_active, sort_order_index, creation_date, modification_date
        FROM combos
        WHERE cafe_id = $1 AND is_deleted = FALSE
        ORDER BY sort_order_index ASC, id ASC, name ASC
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let combo_ids: Vec<i64> = combos
        .iter()
        .filter_map(|r| r.try_get::<i64, _>("id").ok())
        .collect();
    let mut items_map: std::collections::HashMap<i64, Vec<serde_json::Value>> =
        std::collections::HashMap::new();
    if !combo_ids.is_empty() {
        let item_rows = sqlx::query(
            r#"
            SELECT ci.combo_id, ci.hash_id, mi.hash_id AS menu_item_hash_id,
                   mi.name AS menu_item_name, mv.hash_id AS variation_hash_id,
                   mv.name AS variation_name, ci.quantity
            FROM combo_items ci
            JOIN menu_items mi ON mi.id = ci.menu_item_id
            LEFT JOIN menu_item_variations mv ON mv.id = ci.variation_id
            WHERE ci.combo_id = ANY($1)
            ORDER BY ci.id ASC
            "#,
        )
        .bind(&combo_ids)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        for r in &item_rows {
            let cid: i64 = r
                .try_get("combo_id")
                .map_err(|error| ApiError::internal(meta, error))?;
            items_map
                .entry(cid)
                .or_default()
                .push(serde_json::json!({
                    "hash_id": r.try_get::<Uuid, _>("hash_id").map_err(|error| ApiError::internal(meta, error))?,
                    "menu_item_hash_id": r.try_get::<Uuid, _>("menu_item_hash_id").map_err(|error| ApiError::internal(meta, error))?,
                    "menu_item_name": r.try_get::<String, _>("menu_item_name").map_err(|error| ApiError::internal(meta, error))?,
                    "variation_hash_id": r.try_get::<Option<Uuid>, _>("variation_hash_id").map_err(|error| ApiError::internal(meta, error))?,
                    "variation_name": r.try_get::<Option<String>, _>("variation_name").map_err(|error| ApiError::internal(meta, error))?,
                    "quantity": r.try_get::<i32, _>("quantity").map_err(|error| ApiError::internal(meta, error))?,
                }));
        }
    }
    let result = combos
        .iter()
        .map(|row| {
            let id: i64 = row.try_get("id")?;
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "name": row.try_get::<String, _>("name")?,
                "description": row.try_get::<Option<String>, _>("description")?,
                "original_price": row.try_get::<Decimal, _>("original_price")?,
                "selling_price": row.try_get::<Decimal, _>("selling_price")?,
                "duration": row.try_get::<Option<i32>, _>("duration")?,
                "is_active": row.try_get::<bool, _>("is_active")?,
                "sort_order_index": row.try_get::<i32, _>("sort_order_index")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("creation_date")?,
                "updated_at": row.try_get::<DateTime<Utc>, _>("modification_date")?,
                "items": items_map.remove(&id).unwrap_or_default(),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Combos retrieved successfully.",
        result,
    ))
}

async fn get_combo(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(combo_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_menu_read(&auth, meta)?;
    let data = fetch_combo_by_hash(&state.pool, auth.cafe_id, combo_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Combo retrieved successfully.",
        data,
    ))
}

async fn create_combo(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ComboRequest>,
) -> Result<Response, ApiError> {
    require_menu_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.selling_price.is_sign_negative()
        || request.original_price.is_some_and(|p| p.is_sign_negative())
        || request.duration.is_some_and(|d| d < 0)
        || request.sort_order_index.is_some_and(|v| v < 0)
    {
        return Err(ApiError::validation(
            meta,
            "Prices, duration, and sort_order_index must be non-negative.",
            "selling_price",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let resolved_items =
        resolve_combo_items(&mut transaction, auth.cafe_id, &request.items, meta).await?;
    let original_price = request.original_price.unwrap_or_else(|| {
        resolved_items
            .iter()
            .fold(Decimal::ZERO, |acc, (_, _, qty, unit_price)| {
                acc + (*unit_price * Decimal::from(*qty))
            })
    });
    let sort_order_index = match request.sort_order_index {
        Some(v) => v,
        None => {
            normalize_and_next_combo_sort_order(&mut transaction, auth.cafe_id, auth.user_id, meta)
                .await?
        }
    };
    let row = sqlx::query(
        r#"
        INSERT INTO combos
            (cafe_id, name, description, original_price, selling_price, duration,
             is_active, sort_order_index, created_by, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, COALESCE($7, TRUE), $8, $9, $9)
        RETURNING id, hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(request.name.trim())
    .bind(&request.description)
    .bind(original_price)
    .bind(request.selling_price)
    .bind(request.duration)
    .bind(request.is_active)
    .bind(sort_order_index)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let cid: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let combo_hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    for (menu_item_id, variation_id, quantity, _) in resolved_items {
        sqlx::query(
            "INSERT INTO combo_items (combo_id, menu_item_id, variation_id, quantity) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(cid)
        .bind(menu_item_id)
        .bind(variation_id)
        .bind(quantity)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "combo.created",
        "combo",
        Some(combo_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let combo = fetch_combo_by_hash(&state.pool, auth.cafe_id, combo_hash_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Combo created successfully.",
        combo,
    ))
}

async fn update_combo(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(combo_id): Path<Uuid>,
    Json(request): Json<ComboRequest>,
) -> Result<Response, ApiError> {
    require_menu_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.selling_price.is_sign_negative()
        || request.original_price.is_some_and(|p| p.is_sign_negative())
        || request.duration.is_some_and(|d| d < 0)
        || request.sort_order_index.is_some_and(|v| v < 0)
    {
        return Err(ApiError::validation(
            meta,
            "Prices, duration, and sort_order_index must be non-negative.",
            "selling_price",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let cid = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM combos WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(combo_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let resolved_items =
        resolve_combo_items(&mut transaction, auth.cafe_id, &request.items, meta).await?;
    let original_price = request.original_price.unwrap_or_else(|| {
        resolved_items
            .iter()
            .fold(Decimal::ZERO, |acc, (_, _, qty, unit_price)| {
                acc + (*unit_price * Decimal::from(*qty))
            })
    });
    sqlx::query(
        r#"
        UPDATE combos
        SET name = $1, description = $2, original_price = $3, selling_price = $4,
            duration = $5, is_active = COALESCE($6, is_active),
            sort_order_index = COALESCE($7, sort_order_index),
            updated_by = $8, modification_date = NOW()
        WHERE id = $9
        "#,
    )
    .bind(request.name.trim())
    .bind(&request.description)
    .bind(original_price)
    .bind(request.selling_price)
    .bind(request.duration)
    .bind(request.is_active)
    .bind(request.sort_order_index)
    .bind(auth.user_id)
    .bind(cid)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query("DELETE FROM combo_items WHERE combo_id = $1")
        .bind(cid)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    for (menu_item_id, variation_id, quantity, _) in resolved_items {
        sqlx::query(
            "INSERT INTO combo_items (combo_id, menu_item_id, variation_id, quantity) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(cid)
        .bind(menu_item_id)
        .bind(variation_id)
        .bind(quantity)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "combo.updated",
        "combo",
        Some(combo_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let combo = fetch_combo_by_hash(&state.pool, auth.cafe_id, combo_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Combo updated successfully.",
        combo,
    ))
}

async fn delete_combo(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(combo_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_menu_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted = sqlx::query(
        "UPDATE combos SET is_deleted = TRUE, is_active = FALSE, updated_by = $1, modification_date = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND is_deleted = FALSE \
         RETURNING sort_order_index",
    )
    .bind(auth.user_id)
    .bind(combo_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let removed_sort_order: i32 = deleted
        .try_get("sort_order_index")
        .map_err(|error| ApiError::internal(meta, error))?;
    compact_combo_scope_after_removal(
        &mut transaction,
        auth.cafe_id,
        removed_sort_order,
        auth.user_id,
        meta,
    )
    .await?;
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, 'combos', $2) \
         ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(auth.cafe_id)
    .bind(combo_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "combo.deleted",
        "combo",
        Some(combo_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Combo deleted successfully.",
        Option::<()>::None,
    ))
}

async fn reorder_combos(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ReorderCombosRequest>,
) -> Result<Response, ApiError> {
    require_menu_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut unique = std::collections::HashSet::new();
    if request.combo_ids.iter().any(|id| !unique.insert(*id)) {
        return Err(ApiError::validation(
            meta,
            "combo_ids must contain unique combo identifiers.",
            "combo_ids",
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
        UPDATE combos AS combo
        SET sort_order_index = requested.sort_order_index,
            updated_by = $2,
            modification_date = NOW()
        FROM requested
        WHERE combo.hash_id = requested.hash_id
          AND combo.cafe_id = $3
          AND combo.is_deleted = FALSE
        "#,
    )
    .bind(&request.combo_ids)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if updated.rows_affected() != request.combo_ids.len() as u64 {
        return Err(ApiError::conflict(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.combos_reordered",
        "combo",
        None,
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Combos reordered successfully.",
        Option::<()>::None,
    ))
}

async fn resolve_combo_items(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    inputs: &[ComboItemInput],
    meta: RequestMeta,
) -> Result<Vec<(i64, Option<i64>, i32, Decimal)>, ApiError> {
    let mut out = Vec::with_capacity(inputs.len());
    for item in inputs {
        if let Some(var_hash) = item.variation_hash_id {
            let row = sqlx::query(
                r#"
                SELECT v.id AS var_id, v.menu_item_id, v.selling_price
                FROM menu_item_variations v
                JOIN menu_items m ON m.id = v.menu_item_id
                WHERE v.hash_id = $1 AND v.cafe_id = $2
                  AND m.hash_id = $3 AND m.cafe_id = $2
                  AND m.is_deleted = FALSE AND v.is_deleted = FALSE
                "#,
            )
            .bind(var_hash)
            .bind(cafe_id)
            .bind(item.menu_item_hash_id)
            .fetch_optional(&mut **transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| {
                ApiError::validation(meta, "variation_hash_id is not valid.", "variation_hash_id")
            })?;
            out.push((
                row.try_get("menu_item_id")
                    .map_err(|error| ApiError::internal(meta, error))?,
                Some(
                    row.try_get("var_id")
                        .map_err(|error| ApiError::internal(meta, error))?,
                ),
                item.quantity,
                row.try_get("selling_price")
                    .map_err(|error| ApiError::internal(meta, error))?,
            ));
        } else {
            let row = sqlx::query(
                "SELECT id, selling_price FROM menu_items \
                 WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
            )
            .bind(item.menu_item_hash_id)
            .bind(cafe_id)
            .fetch_optional(&mut **transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| {
                ApiError::validation(meta, "menu_item_hash_id is not valid.", "menu_item_hash_id")
            })?;
            out.push((
                row.try_get("id")
                    .map_err(|error| ApiError::internal(meta, error))?,
                None,
                item.quantity,
                row.try_get("selling_price")
                    .map_err(|error| ApiError::internal(meta, error))?,
            ));
        }
    }
    Ok(out)
}

async fn fetch_combo_by_hash(
    pool: &sqlx::PgPool,
    cafe_id: i64,
    combo_id: Uuid,
    meta: RequestMeta,
) -> Result<serde_json::Value, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT id, hash_id, name, description, original_price, selling_price,
               duration, is_active, sort_order_index, creation_date, modification_date
        FROM combos
        WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE
        "#,
    )
    .bind(combo_id)
    .bind(cafe_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let cid: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let item_rows = sqlx::query(
        r#"
        SELECT ci.hash_id, mi.hash_id AS menu_item_hash_id, mi.name AS menu_item_name,
               mv.hash_id AS variation_hash_id, mv.name AS variation_name, ci.quantity
        FROM combo_items ci
        JOIN menu_items mi ON mi.id = ci.menu_item_id
        LEFT JOIN menu_item_variations mv ON mv.id = ci.variation_id
        WHERE ci.combo_id = $1
        ORDER BY ci.id ASC
        "#,
    )
    .bind(cid)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let items = item_rows
        .iter()
        .map(|r| {
            Ok(serde_json::json!({
                "hash_id": r.try_get::<Uuid, _>("hash_id")?,
                "menu_item_hash_id": r.try_get::<Uuid, _>("menu_item_hash_id")?,
                "menu_item_name": r.try_get::<String, _>("menu_item_name")?,
                "variation_hash_id": r.try_get::<Option<Uuid>, _>("variation_hash_id")?,
                "variation_name": r.try_get::<Option<String>, _>("variation_name")?,
                "quantity": r.try_get::<i32, _>("quantity")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(serde_json::json!({
        "hash_id": row.try_get::<Uuid, _>("hash_id").map_err(|error| ApiError::internal(meta, error))?,
        "name": row.try_get::<String, _>("name").map_err(|error| ApiError::internal(meta, error))?,
        "description": row.try_get::<Option<String>, _>("description").map_err(|error| ApiError::internal(meta, error))?,
        "original_price": row.try_get::<Decimal, _>("original_price").map_err(|error| ApiError::internal(meta, error))?,
        "selling_price": row.try_get::<Decimal, _>("selling_price").map_err(|error| ApiError::internal(meta, error))?,
        "duration": row.try_get::<Option<i32>, _>("duration").map_err(|error| ApiError::internal(meta, error))?,
        "is_active": row.try_get::<bool, _>("is_active").map_err(|error| ApiError::internal(meta, error))?,
        "sort_order_index": row.try_get::<i32, _>("sort_order_index").map_err(|error| ApiError::internal(meta, error))?,
        "created_at": row.try_get::<DateTime<Utc>, _>("creation_date").map_err(|error| ApiError::internal(meta, error))?,
        "updated_at": row.try_get::<DateTime<Utc>, _>("modification_date").map_err(|error| ApiError::internal(meta, error))?,
        "items": items,
    }))
}

pub(super) async fn normalize_and_next_combo_sort_order(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    user_id: i64,
    meta: RequestMeta,
) -> Result<i32, ApiError> {
    let rows = sqlx::query(
        "SELECT id, sort_order_index FROM combos \
         WHERE cafe_id = $1 AND is_deleted = FALSE \
         ORDER BY sort_order_index ASC, id ASC FOR UPDATE",
    )
    .bind(cafe_id)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mut entries = Vec::with_capacity(rows.len());
    for row in &rows {
        let id: i64 = row
            .try_get("id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let sort_order: i32 = row
            .try_get("sort_order_index")
            .map_err(|error| ApiError::internal(meta, error))?;
        entries.push((id, sort_order));
    }
    let (updates, next_sort_order) = super::menu::plan_normalized_sort_positions(&entries);
    for (id, target) in updates {
        sqlx::query(
            "UPDATE combos \
             SET sort_order_index = $1, updated_by = $2, modification_date = NOW() \
             WHERE id = $3 AND cafe_id = $4",
        )
        .bind(target)
        .bind(user_id)
        .bind(id)
        .bind(cafe_id)
        .execute(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    Ok(next_sort_order)
}

pub(super) async fn compact_combo_scope_after_removal(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    removed_sort_order: i32,
    user_id: i64,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE combos \
         SET sort_order_index = sort_order_index - 1, updated_by = $3, modification_date = NOW() \
         WHERE cafe_id = $1 AND is_deleted = FALSE AND sort_order_index > $2",
    )
    .bind(cafe_id)
    .bind(removed_sort_order)
    .bind(user_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

pub(super) async fn normalize_and_next_variation_sort_order(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    menu_item_row_id: i64,
    user_id: i64,
    meta: RequestMeta,
) -> Result<i32, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT id, sort_order_index
        FROM menu_item_variations
        WHERE cafe_id = $1
          AND menu_item_id = $2
          AND is_deleted = FALSE
        ORDER BY sort_order_index ASC, id ASC
        FOR UPDATE
        "#,
    )
    .bind(cafe_id)
    .bind(menu_item_row_id)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    if rows.is_empty() {
        return Ok(0);
    }

    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    let mut needs_normalization = false;
    let mut max_index: i32 = -1;
    let mut entries = Vec::with_capacity(rows.len());

    for row in &rows {
        let id: i64 = row
            .try_get("id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let sort_order: i32 = row
            .try_get("sort_order_index")
            .map_err(|error| ApiError::internal(meta, error))?;
        if sort_order < 0 || !seen.insert(sort_order) {
            needs_normalization = true;
        }
        if sort_order > max_index {
            max_index = sort_order;
        }
        entries.push((id, sort_order));
    }

    if needs_normalization {
        for (seq, (id, current_order)) in entries.iter().enumerate() {
            let target = seq as i32;
            if *current_order != target {
                sqlx::query(
                    "UPDATE menu_item_variations \
                     SET sort_order_index = $1, updated_by = $2, updated_at = NOW() \
                     WHERE id = $3 AND cafe_id = $4",
                )
                .bind(target)
                .bind(user_id)
                .bind(*id)
                .bind(cafe_id)
                .execute(&mut **transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?;
            }
        }
        return Ok(rows.len() as i32);
    }

    Ok(max_index.saturating_add(1))
}

pub(super) async fn compact_variation_scope_after_removal(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    menu_item_row_id: i64,
    removed_sort_order: i32,
    user_id: i64,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        UPDATE menu_item_variations
        SET sort_order_index = sort_order_index - 1,
            updated_by = $4,
            updated_at = NOW()
        WHERE cafe_id = $1
          AND menu_item_id = $2
          AND is_deleted = FALSE
          AND sort_order_index > $3
        "#,
    )
    .bind(cafe_id)
    .bind(menu_item_row_id)
    .bind(removed_sort_order)
    .bind(user_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

pub(super) async fn sync_item_simple_variation_flag(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    menu_item_row_id: i64,
    user_id: i64,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        UPDATE menu_items
        SET is_simple_variation = NOT EXISTS (
            SELECT 1
            FROM menu_item_variations v
            WHERE v.menu_item_id = menu_items.id
              AND v.cafe_id = $1
              AND v.is_deleted = FALSE
            HAVING COUNT(*) > 1
                OR COALESCE(BOOL_OR(btrim(COALESCE(v.name, '')) <> ''), FALSE)
        ),
            updated_by = $2,
            updated_at = NOW()
        WHERE id = $3 AND cafe_id = $1
        "#,
    )
    .bind(cafe_id)
    .bind(user_id)
    .bind(menu_item_row_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

fn map_variation(
    row: &sqlx::postgres::PgRow,
    meta: RequestMeta,
) -> Result<VariationData, ApiError> {
    Ok(VariationData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        menu_item_hash_id: row
            .try_get("menu_item_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        name: row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?,
        quantity: row
            .try_get("quantity")
            .map_err(|error| ApiError::internal(meta, error))?,
        purchase_unit: row
            .try_get("purchase_unit")
            .map_err(|error| ApiError::internal(meta, error))?,
        is_today_available: row
            .try_get("is_today_available")
            .map_err(|error| ApiError::internal(meta, error))?,
        cost_price: row
            .try_get("cost_price")
            .map_err(|error| ApiError::internal(meta, error))?,
        selling_price: row
            .try_get("selling_price")
            .map_err(|error| ApiError::internal(meta, error))?,
        stock_quantity: row
            .try_get("stock_quantity")
            .map_err(|error| ApiError::internal(meta, error))?,
        sort_order_index: row
            .try_get("sort_order_index")
            .map_err(|error| ApiError::internal(meta, error))?,
        duration: row
            .try_get("duration")
            .map_err(|error| ApiError::internal(meta, error))?,
        duration_seconds: row
            .try_get("duration_seconds")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

#[cfg(test)]
mod tests {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use uuid::Uuid;

    use super::validate_rating;
    use crate::error::RequestMeta;

    #[test]
    fn rating_validation_enforces_one_to_five_bounds() {
        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        assert!(validate_rating(Decimal::from_str("4.5").unwrap(), meta).is_ok());
        assert!(validate_rating(Decimal::from_str("0.5").unwrap(), meta).is_err());
        assert!(validate_rating(Decimal::from_str("5.1").unwrap(), meta).is_err());
    }

    #[test]
    fn variation_request_allows_unnamed_variation_and_string_or_number_quantity() {
        let unnamed: super::VariationRequest = serde_json::from_value(serde_json::json!({
            "name": null,
            "quantity": 1,
            "purchase_unit": "Unit",
            "cost_price": 40,
            "selling_price": 120,
            "duration": 2,
            "duration_seconds": 15
        }))
        .expect("variation request without name should deserialize");
        assert_eq!(unnamed.name, None);
        assert_eq!(unnamed.quantity.as_deref(), Some("1"));
        assert_eq!(unnamed.duration_seconds, Some(15));

        let text_qty: super::VariationRequest = serde_json::from_value(serde_json::json!({
            "name": "Large",
            "quantity": "350 ml",
            "cost_price": 50,
            "selling_price": 160
        }))
        .expect("variation request with text quantity should deserialize");
        assert_eq!(text_qty.name.as_deref(), Some("Large"));
        assert_eq!(text_qty.quantity.as_deref(), Some("350 ml"));
    }

    #[test]
    fn reorder_variations_request_validates_bounds() {
        use validator::Validate;

        let empty: super::ReorderVariationsRequest = serde_json::from_value(serde_json::json!({
            "variation_ids": []
        }))
        .expect("empty list should deserialize");
        assert!(empty.validate().is_err());

        let valid: super::ReorderVariationsRequest = serde_json::from_value(serde_json::json!({
            "variation_ids": [Uuid::new_v4(), Uuid::new_v4()]
        }))
        .expect("valid variation_ids should deserialize");
        assert!(valid.validate().is_ok());
    }

    #[test]
    fn reorder_combos_request_validates_bounds() {
        use validator::Validate;

        let empty: super::ReorderCombosRequest = serde_json::from_value(serde_json::json!({
            "combo_ids": []
        }))
        .expect("empty list should deserialize");
        assert!(empty.validate().is_err());

        let valid: super::ReorderCombosRequest = serde_json::from_value(serde_json::json!({
            "combo_ids": [Uuid::new_v4(), Uuid::new_v4()]
        }))
        .expect("valid combo_ids should deserialize");
        assert!(valid.validate().is_ok());
    }
}
