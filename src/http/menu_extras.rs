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
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct VariationRequest {
    #[validate(length(min = 1, max = 150))]
    name: String,
    quantity: Option<Decimal>,
    #[validate(length(max = 50))]
    purchase_unit: Option<String>,
    cost_price: Decimal,
    selling_price: Decimal,
    stock_quantity: Option<Decimal>,
    sort_order_index: Option<i32>,
    duration: Option<i32>,
    is_today_available: Option<bool>,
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
    #[validate(length(min = 1, max = 100))]
    #[validate(nested)]
    items: Vec<ComboItemInput>,
}

#[derive(Debug, Serialize)]
struct VariationData {
    hash_id: Uuid,
    menu_item_hash_id: Uuid,
    name: String,
    quantity: Decimal,
    purchase_unit: Option<String>,
    is_today_available: bool,
    cost_price: Decimal,
    selling_price: Decimal,
    stock_quantity: Decimal,
    sort_order_index: i32,
    duration: i32,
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
               v.stock_quantity, v.sort_order_index, v.duration, v.created_at, v.updated_at
        FROM menu_item_variations v
        JOIN menu_items i ON i.id = v.menu_item_id
        WHERE v.cafe_id = $1
          AND i.hash_id = $2
          AND i.cafe_id = $1
          AND i.is_deleted = FALSE
          AND v.is_deleted = FALSE
        ORDER BY v.sort_order_index ASC, v.name ASC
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
    if request.cost_price.is_sign_negative()
        || request.selling_price.is_sign_negative()
        || request.stock_quantity.is_some_and(|q| q.is_sign_negative())
        || request.quantity.is_some_and(|q| q.is_sign_negative())
        || request.duration.is_some_and(|d| d < 0)
    {
        return Err(ApiError::validation(
            meta,
            "Pricing, quantity, duration, and stock fields must be non-negative.",
            "selling_price",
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

    let row = sqlx::query(
        r#"
        WITH inserted AS (
            INSERT INTO menu_item_variations
                (cafe_id, menu_item_id, name, quantity, purchase_unit, is_today_available,
                 cost_price, selling_price, stock_quantity, sort_order_index, duration,
                 created_by, updated_by)
            VALUES ($1, $2, $3, COALESCE($4, 1), $5, COALESCE($6, TRUE),
                    $7, $8, COALESCE($9, 0), COALESCE($10, 0), COALESCE($11, 15), $12, $12)
            RETURNING *
        )
        SELECT v.hash_id, $13::uuid AS menu_item_hash_id, v.name, v.quantity,
               v.purchase_unit, v.is_today_available, v.cost_price, v.selling_price,
               v.stock_quantity, v.sort_order_index, v.duration, v.created_at, v.updated_at
        FROM inserted v
        "#,
    )
    .bind(auth.cafe_id)
    .bind(menu_item_row_id)
    .bind(request.name.trim())
    .bind(request.quantity)
    .bind(&request.purchase_unit)
    .bind(request.is_today_available)
    .bind(request.cost_price)
    .bind(request.selling_price)
    .bind(request.stock_quantity)
    .bind(request.sort_order_index)
    .bind(request.duration)
    .bind(auth.user_id)
    .bind(item_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let variation_hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "UPDATE menu_items SET is_simple_variation = FALSE, updated_by = $1, updated_at = NOW() WHERE id = $2",
    )
    .bind(auth.user_id)
    .bind(menu_item_row_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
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
    if request.cost_price.is_sign_negative()
        || request.selling_price.is_sign_negative()
        || request.stock_quantity.is_some_and(|q| q.is_sign_negative())
        || request.quantity.is_some_and(|q| q.is_sign_negative())
        || request.duration.is_some_and(|d| d < 0)
    {
        return Err(ApiError::validation(
            meta,
            "Pricing, quantity, duration, and stock fields must be non-negative.",
            "selling_price",
        ));
    }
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
                updated_by = $10,
                updated_at = NOW()
            WHERE hash_id = $11 AND cafe_id = $12 AND is_deleted = FALSE
            RETURNING *
        )
        SELECT v.hash_id, i.hash_id AS menu_item_hash_id, v.name, v.quantity,
               v.purchase_unit, v.is_today_available, v.cost_price, v.selling_price,
               v.stock_quantity, v.sort_order_index, v.duration, v.created_at, v.updated_at
        FROM updated v
        JOIN menu_items i ON i.id = v.menu_item_id
        "#,
    )
    .bind(request.name.trim())
    .bind(request.quantity)
    .bind(&request.purchase_unit)
    .bind(request.is_today_available)
    .bind(request.cost_price)
    .bind(request.selling_price)
    .bind(request.stock_quantity)
    .bind(request.sort_order_index)
    .bind(request.duration)
    .bind(auth.user_id)
    .bind(variation_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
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
    let result = sqlx::query(
        "UPDATE menu_item_variations SET is_deleted = TRUE, is_today_available = FALSE, \
         updated_by = $1, updated_at = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND is_deleted = FALSE",
    )
    .bind(auth.user_id)
    .bind(variation_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if result.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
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
        ORDER BY sort_order_index ASC, name ASC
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
    {
        return Err(ApiError::validation(
            meta,
            "Prices and duration must be non-negative.",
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
    let row = sqlx::query(
        r#"
        INSERT INTO combos
            (cafe_id, name, description, original_price, selling_price, duration,
             is_active, created_by, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, COALESCE($7, TRUE), $8, $8)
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
    {
        return Err(ApiError::validation(
            meta,
            "Prices and duration must be non-negative.",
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
            updated_by = $7, modification_date = NOW()
        WHERE id = $8
        "#,
    )
    .bind(request.name.trim())
    .bind(&request.description)
    .bind(original_price)
    .bind(request.selling_price)
    .bind(request.duration)
    .bind(request.is_active)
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
    let res = sqlx::query(
        "UPDATE combos SET is_deleted = TRUE, is_active = FALSE, updated_by = $1, modification_date = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND is_deleted = FALSE",
    )
    .bind(auth.user_id)
    .bind(combo_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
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
    Ok(success(
        meta,
        StatusCode::OK,
        "Combo deleted successfully.",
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
}
