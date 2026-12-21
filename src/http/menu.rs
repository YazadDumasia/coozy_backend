use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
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
struct CategoryRequest {
    #[validate(length(min = 1, max = 150))]
    name: String,
    position: Option<i32>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct SubcategoryRequest {
    #[validate(length(min = 1, max = 150))]
    name: String,
    category_hash_id: Uuid,
    position: Option<i32>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReorderCategoriesRequest {
    #[validate(length(min = 1, max = 500))]
    category_ids: Vec<Uuid>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReorderMenuItemsRequest {
    #[validate(length(min = 1, max = 500))]
    item_ids: Vec<Uuid>,
    category_hash_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct MenuItemRequest {
    #[validate(length(min = 1, max = 255))]
    name: String,
    #[validate(length(max = 4000))]
    description: Option<String>,
    #[validate(length(min = 1, max = 50))]
    food_type: Option<String>,
    duration: Option<i32>,
    category_hash_id: Option<Uuid>,
    subcategory_hash_id: Option<Uuid>,
    cost_price: Decimal,
    selling_price: Decimal,
    stock_quantity: Option<Decimal>,
    quantity: Option<String>,
    purchase_unit: Option<String>,
    is_today_available: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct AvailabilityRequest {
    is_today_available: bool,
}

#[derive(Debug, Serialize, serde::Deserialize)]
struct CategoryData {
    hash_id: Uuid,
    name: String,
    is_active: bool,
    position: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct SubcategoryData {
    hash_id: Uuid,
    name: String,
    category_hash_id: Uuid,
    is_active: bool,
    position: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, serde::Deserialize)]
struct MenuItemData {
    hash_id: Uuid,
    name: String,
    description: Option<String>,
    food_type: String,
    duration: i32,
    category_hash_id: Option<Uuid>,
    subcategory_hash_id: Option<Uuid>,
    is_today_available: bool,
    cost_price: Decimal,
    selling_price: Decimal,
    stock_quantity: Decimal,
    quantity: Option<String>,
    purchase_unit: Option<String>,
    sort_order_index: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, serde::Deserialize)]
struct MenuSearchQuery {
    search: Option<String>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/menu/categories",
            get(list_categories).post(create_category),
        )
        .route(
            "/api/v1/menu/subcategories",
            axum::routing::post(create_subcategory),
        )
        .route(
            "/api/v1/menu/categories/reorder",
            axum::routing::put(reorder_categories),
        )
        .route("/api/v1/menu/items", get(list_items).post(create_item))
        .route(
            "/api/v1/menu/items/reorder",
            axum::routing::put(reorder_menu_items),
        )
        .route(
            "/api/v1/menu/items/{item_id}/availability",
            axum::routing::patch(update_item_availability),
        )
        .route(
            "/api/v1/menu/items/{item_id}/variations/{variation_id}/availability",
            axum::routing::patch(update_variation_availability),
        )
        .route("/api/v1/sold-out-board", get(list_sold_out))
        .route(
            "/api/v1/sold-out-board/reset-all",
            axum::routing::post(reset_sold_out),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_read(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("menu:read") || auth.has_permission("menu:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_write(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("menu:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn list_categories(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<MenuSearchQuery>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let search = cache::normalize_search(query.search, meta)?;
    let cache_filter = format!("categories:{}", search.as_deref().unwrap_or_default());
    let cache_key = cache::versioned_key(&state.redis, auth.cafe_id, "menu", &cache_filter).await;
    if let Some(key) = &cache_key
        && let Some(categories) = cache::get::<Vec<CategoryData>>(&state.redis, key).await
    {
        return Ok(success(
            meta,
            StatusCode::OK,
            "Menu categories retrieved successfully.",
            categories,
        ));
    }
    let rows = if let Some(search) = search.as_deref() {
        let pattern = cache::prefix_pattern(search);
        sqlx::query(
            r#"
            SELECT hash_id, name, is_active, position, created_at, updated_at
            FROM menu_categories
            WHERE cafe_id = $1 AND lower(name) LIKE $2 ESCAPE E'\\'
            ORDER BY position ASC, name ASC
            "#,
        )
        .bind(auth.cafe_id)
        .bind(pattern)
        .fetch_all(&state.pool)
        .await
    } else {
        sqlx::query(
            r#"
            SELECT hash_id, name, is_active, position, created_at, updated_at
            FROM menu_categories
            WHERE cafe_id = $1
            ORDER BY position ASC, name ASC
            "#,
        )
        .bind(auth.cafe_id)
        .fetch_all(&state.pool)
        .await
    }
    .map_err(|error| ApiError::internal(meta, error))?;
    let categories = rows
        .iter()
        .map(|row| map_category(row, meta))
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(key) = &cache_key {
        cache::set(&state.redis, key, &categories).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu categories retrieved successfully.",
        categories,
    ))
}

async fn create_category(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CategoryRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let position = match request.position {
        Some(position) if position >= 0 => position,
        Some(_) => {
            return Err(ApiError::validation(
                meta,
                "position must be zero or greater.",
                "position",
            ));
        }
        None => sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MAX(position), -1) + 1 \
             FROM menu_categories WHERE cafe_id = $1",
        )
        .bind(auth.cafe_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .clamp(0, i32::MAX as i64) as i32,
    };
    let row = sqlx::query(
        r#"
        INSERT INTO menu_categories
            (cafe_id, name, position, created_by, updated_by)
        VALUES ($1, $2, $3, $4, $4)
        RETURNING hash_id, name, is_active, position, created_at, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.name)
    .bind(position)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| map_menu_write_error(meta, error))?;
    let hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.category_created",
        "menu_category",
        Some(hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    let category = map_category(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Menu category created successfully.",
        category,
    ))
}

async fn create_subcategory(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<SubcategoryRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let category = sqlx::query(
        r#"
        SELECT id, hash_id
        FROM menu_categories
        WHERE hash_id = $1 AND cafe_id = $2
        FOR UPDATE
        "#,
    )
    .bind(request.category_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let category_id: i64 = category
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let position = match request.position {
        Some(position) if position >= 0 => position,
        Some(_) => {
            return Err(ApiError::validation(
                meta,
                "position must be zero or greater.",
                "position",
            ));
        }
        None => sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MAX(position), -1) + 1 \
             FROM menu_subcategories WHERE cafe_id = $1 AND category_id = $2",
        )
        .bind(auth.cafe_id)
        .bind(category_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .clamp(0, i32::MAX as i64) as i32,
    };
    let row = sqlx::query(
        r#"
        WITH inserted AS (
            INSERT INTO menu_subcategories
            (cafe_id, name, category_id, position, created_by, updated_by)
        VALUES ($1, $2, $3, $4, $5, $5)
        RETURNING *
        )
        SELECT i.hash_id, i.name, c.hash_id AS category_hash_id,
               i.is_active, i.position, i.created_at, i.updated_at
        FROM inserted i
        JOIN menu_categories c ON c.id = i.category_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.name)
    .bind(category_id)
    .bind(position)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| map_menu_write_error(meta, error))?;
    let hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.subcategory_created",
        "menu_subcategory",
        Some(hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    let subcategory = map_subcategory(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Menu subcategory created successfully.",
        subcategory,
    ))
}

async fn reorder_categories(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ReorderCategoriesRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut unique = std::collections::HashSet::new();
    if request.category_ids.iter().any(|id| !unique.insert(*id)) {
        return Err(ApiError::validation(
            meta,
            "category_ids must contain unique category identifiers.",
            "category_ids",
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
            SELECT hash_id, (ordinality - 1)::INTEGER AS position
            FROM unnest($1::UUID[]) WITH ORDINALITY AS item(hash_id, ordinality)
        )
        UPDATE menu_categories AS category
        SET position = requested.position, updated_by = $2, updated_at = NOW()
        FROM requested
        WHERE category.hash_id = requested.hash_id
          AND category.cafe_id = $3
        "#,
    )
    .bind(&request.category_ids)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if updated.rows_affected() != request.category_ids.len() as u64 {
        return Err(ApiError::conflict(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.categories_reordered",
        "menu_category",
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
        "Menu categories reordered successfully.",
        Option::<()>::None,
    ))
}

async fn reorder_menu_items(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ReorderMenuItemsRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut unique = std::collections::HashSet::new();
    if request.item_ids.iter().any(|id| !unique.insert(*id)) {
        return Err(ApiError::validation(
            meta,
            "item_ids must contain unique menu item identifiers.",
            "item_ids",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let category_id = if let Some(category_hash_id) = request.category_hash_id {
        Some(
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM menu_categories WHERE hash_id = $1 AND cafe_id = $2 FOR SHARE",
            )
            .bind(category_hash_id)
            .bind(auth.cafe_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| ApiError::not_found(meta))?,
        )
    } else {
        None
    };
    let existing = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT id FROM menu_items
        WHERE cafe_id = $1 AND ($2::BIGINT IS NULL OR category_id = $2)
        ORDER BY id
        FOR UPDATE
        "#,
    )
    .bind(auth.cafe_id)
    .bind(category_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if existing.len() != request.item_ids.len() {
        return Err(ApiError::conflict(meta));
    }
    let updated = sqlx::query(
        r#"
        WITH requested AS (
            SELECT hash_id, (ordinality - 1)::INTEGER AS sort_order_index
            FROM unnest($1::UUID[]) WITH ORDINALITY AS item(hash_id, ordinality)
        )
        UPDATE menu_items AS menu_item
        SET sort_order_index = requested.sort_order_index,
            updated_by = $2,
            updated_at = NOW()
        FROM requested
        WHERE menu_item.hash_id = requested.hash_id
          AND menu_item.cafe_id = $3
          AND ($4::BIGINT IS NULL OR menu_item.category_id = $4)
        "#,
    )
    .bind(&request.item_ids)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .bind(category_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if updated.rows_affected() != request.item_ids.len() as u64 {
        return Err(ApiError::conflict(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.items_reordered",
        "menu_item",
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
        "Menu items reordered successfully.",
        Option::<()>::None,
    ))
}

async fn list_items(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<MenuSearchQuery>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let search = cache::normalize_search(query.search, meta)?;
    let cache_filter = format!("items:{}", search.as_deref().unwrap_or_default());
    let cache_key = cache::versioned_key(&state.redis, auth.cafe_id, "menu", &cache_filter).await;
    if let Some(key) = &cache_key
        && let Some(items) = cache::get::<Vec<MenuItemData>>(&state.redis, key).await
    {
        return Ok(success(
            meta,
            StatusCode::OK,
            "Menu items retrieved successfully.",
            items,
        ));
    }
    let rows = if let Some(search) = search.as_deref() {
        let pattern = cache::prefix_pattern(search);
        sqlx::query(
            r#"
            SELECT i.hash_id, i.name, i.description, i.food_type, i.duration,
                   c.hash_id AS category_hash_id, s.hash_id AS subcategory_hash_id,
                   i.is_today_available, i.cost_price, i.selling_price,
                   i.stock_quantity, i.quantity, i.purchase_unit,
                   i.sort_order_index, i.created_at, i.updated_at
            FROM menu_items i
            LEFT JOIN menu_categories c ON c.id = i.category_id
            LEFT JOIN menu_subcategories s ON s.id = i.subcategory_id
            WHERE i.cafe_id = $1 AND lower(i.name) LIKE $2 ESCAPE E'\\'
            ORDER BY i.sort_order_index ASC, i.name ASC
            "#,
        )
        .bind(auth.cafe_id)
        .bind(pattern)
        .fetch_all(&state.pool)
        .await
    } else {
        sqlx::query(
            r#"
            SELECT i.hash_id, i.name, i.description, i.food_type, i.duration,
                   c.hash_id AS category_hash_id, s.hash_id AS subcategory_hash_id,
                   i.is_today_available, i.cost_price, i.selling_price,
                   i.stock_quantity, i.quantity, i.purchase_unit,
                   i.sort_order_index, i.created_at, i.updated_at
            FROM menu_items i
            LEFT JOIN menu_categories c ON c.id = i.category_id
            LEFT JOIN menu_subcategories s ON s.id = i.subcategory_id
            WHERE i.cafe_id = $1
            ORDER BY i.sort_order_index ASC, i.name ASC
            "#,
        )
        .bind(auth.cafe_id)
        .fetch_all(&state.pool)
        .await
    }
    .map_err(|error| ApiError::internal(meta, error))?;
    let items = rows
        .iter()
        .map(|row| map_menu_item(row, meta))
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(key) = &cache_key {
        cache::set(&state.redis, key, &items).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu items retrieved successfully.",
        items,
    ))
}

async fn create_item(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<MenuItemRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.cost_price.is_sign_negative() || request.selling_price.is_sign_negative() {
        return Err(ApiError::validation(
            meta,
            "cost_price and selling_price must be zero or greater.",
            "selling_price",
        ));
    }
    let stock_quantity = request.stock_quantity.unwrap_or(Decimal::ZERO);
    if stock_quantity.is_sign_negative() {
        return Err(ApiError::validation(
            meta,
            "stock_quantity must be zero or greater.",
            "stock_quantity",
        ));
    }
    if !matches!(
        request.food_type.as_deref(),
        None | Some("veg") | Some("non-veg") | Some("vegan") | Some("egg")
    ) {
        return Err(ApiError::validation(
            meta,
            "food_type must be veg, non-veg, vegan, or egg.",
            "food_type",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let category_id = resolve_category(
        &mut transaction,
        auth.cafe_id,
        request.category_hash_id,
        meta,
    )
    .await?;
    let subcategory_id = resolve_subcategory(
        &mut transaction,
        auth.cafe_id,
        request.subcategory_hash_id,
        meta,
    )
    .await?;
    let row = sqlx::query(
        r#"
        INSERT INTO menu_items
            (cafe_id, name, description, food_type, duration, category_id,
             subcategory_id, is_today_available, cost_price, selling_price,
             stock_quantity, quantity, purchase_unit, created_by, updated_by)
        VALUES ($1, $2, $3, $4, COALESCE($5, 15), $6, $7,
                COALESCE($8, TRUE), $9, $10, $11, $12, $13, $14, $14)
        RETURNING hash_id, name, description, food_type, duration,
                  category_id, subcategory_id, is_today_available,
                  cost_price, selling_price, stock_quantity, quantity,
                  purchase_unit, sort_order_index, created_at, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.name)
    .bind(&request.description)
    .bind(request.food_type.as_deref().unwrap_or("veg"))
    .bind(request.duration)
    .bind(category_id)
    .bind(subcategory_id)
    .bind(request.is_today_available)
    .bind(request.cost_price)
    .bind(request.selling_price)
    .bind(stock_quantity)
    .bind(&request.quantity)
    .bind(&request.purchase_unit)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| map_menu_write_error(meta, error))?;
    let hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.item_created",
        "menu_item",
        Some(hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    let item = sqlx::query(
        r#"
        SELECT i.hash_id, i.name, i.description, i.food_type, i.duration,
               c.hash_id AS category_hash_id, s.hash_id AS subcategory_hash_id,
               i.is_today_available, i.cost_price, i.selling_price,
               i.stock_quantity, i.quantity, i.purchase_unit,
               i.sort_order_index, i.created_at, i.updated_at
        FROM menu_items i
        LEFT JOIN menu_categories c ON c.id = i.category_id
        LEFT JOIN menu_subcategories s ON s.id = i.subcategory_id
        WHERE i.hash_id = $1 AND i.cafe_id = $2
        "#,
    )
    .bind(hash_id)
    .bind(auth.cafe_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let item = map_menu_item(&item, meta)?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Menu item created successfully.",
        item,
    ))
}

async fn update_item_availability(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
    Json(request): Json<AvailabilityRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let result = sqlx::query(
        "UPDATE menu_items SET is_today_available = $1, updated_by = $2, updated_at = NOW() \
         WHERE hash_id = $3 AND cafe_id = $4",
    )
    .bind(request.is_today_available)
    .bind(auth.user_id)
    .bind(item_id)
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
        "menu.item_availability_updated",
        "menu_item",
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
        "Menu item availability updated successfully.",
        Option::<()>::None,
    ))
}

async fn update_variation_availability(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path((item_id, variation_id)): Path<(Uuid, Uuid)>,
    Json(request): Json<AvailabilityRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let result = sqlx::query(
        r#"
        UPDATE menu_item_variations v
        SET is_today_available = $1, updated_by = $2, updated_at = NOW()
        FROM menu_items i
        WHERE v.menu_item_id = i.id
          AND v.hash_id = $3
          AND i.hash_id = $4
          AND v.cafe_id = $5
          AND i.cafe_id = $5
        "#,
    )
    .bind(request.is_today_available)
    .bind(auth.user_id)
    .bind(variation_id)
    .bind(item_id)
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
        "menu.variation_availability_updated",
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
        "Menu variation availability updated successfully.",
        Option::<()>::None,
    ))
}

async fn list_sold_out(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let items = sqlx::query_scalar::<_, Uuid>(
        "SELECT hash_id FROM menu_items \
         WHERE cafe_id = $1 AND is_today_available = FALSE \
         ORDER BY sort_order_index ASC",
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let variations = sqlx::query_scalar::<_, Uuid>(
        "SELECT hash_id FROM menu_item_variations \
         WHERE cafe_id = $1 AND is_today_available = FALSE \
         ORDER BY sort_order_index ASC",
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Sold-out board retrieved successfully.",
        serde_json::json!({
            "items": items,
            "variations": variations
        }),
    ))
}

async fn reset_sold_out(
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
        "UPDATE menu_items SET is_today_available = TRUE, updated_by = $1, updated_at = NOW() \
         WHERE cafe_id = $2",
    )
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "UPDATE menu_item_variations SET is_today_available = TRUE, updated_by = $1, updated_at = NOW() \
         WHERE cafe_id = $2",
    )
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.sold_out_reset",
        "menu",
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
        "Sold-out board reset successfully.",
        Option::<()>::None,
    ))
}

async fn resolve_category(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    category_hash_id: Option<Uuid>,
    meta: RequestMeta,
) -> Result<Option<i64>, ApiError> {
    let Some(hash_id) = category_hash_id else {
        return Ok(None);
    };
    sqlx::query_scalar::<_, i64>(
        "SELECT id FROM menu_categories WHERE hash_id = $1 AND cafe_id = $2",
    )
    .bind(hash_id)
    .bind(cafe_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::validation(meta, "category_hash_id is not valid.", "category_hash_id"))
    .map(Some)
}

async fn resolve_subcategory(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    subcategory_hash_id: Option<Uuid>,
    meta: RequestMeta,
) -> Result<Option<i64>, ApiError> {
    let Some(hash_id) = subcategory_hash_id else {
        return Ok(None);
    };
    sqlx::query_scalar::<_, i64>(
        "SELECT id FROM menu_subcategories WHERE hash_id = $1 AND cafe_id = $2",
    )
    .bind(hash_id)
    .bind(cafe_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| {
        ApiError::validation(
            meta,
            "subcategory_hash_id is not valid.",
            "subcategory_hash_id",
        )
    })
    .map(Some)
}

fn map_menu_item(row: &sqlx::postgres::PgRow, meta: RequestMeta) -> Result<MenuItemData, ApiError> {
    Ok(MenuItemData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        name: row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?,
        description: row
            .try_get("description")
            .map_err(|error| ApiError::internal(meta, error))?,
        food_type: row
            .try_get("food_type")
            .map_err(|error| ApiError::internal(meta, error))?,
        duration: row
            .try_get("duration")
            .map_err(|error| ApiError::internal(meta, error))?,
        category_hash_id: row
            .try_get("category_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        subcategory_hash_id: row
            .try_get("subcategory_hash_id")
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
        quantity: row
            .try_get("quantity")
            .map_err(|error| ApiError::internal(meta, error))?,
        purchase_unit: row
            .try_get("purchase_unit")
            .map_err(|error| ApiError::internal(meta, error))?,
        sort_order_index: row
            .try_get("sort_order_index")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

fn map_category(row: &sqlx::postgres::PgRow, meta: RequestMeta) -> Result<CategoryData, ApiError> {
    Ok(CategoryData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        name: row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?,
        is_active: row
            .try_get("is_active")
            .map_err(|error| ApiError::internal(meta, error))?,
        position: row
            .try_get("position")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

fn map_subcategory(
    row: &sqlx::postgres::PgRow,
    meta: RequestMeta,
) -> Result<SubcategoryData, ApiError> {
    Ok(SubcategoryData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        name: row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?,
        category_hash_id: row
            .try_get("category_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        is_active: row
            .try_get("is_active")
            .map_err(|error| ApiError::internal(meta, error))?,
        position: row
            .try_get("position")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

fn map_menu_write_error(meta: RequestMeta, error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|database_error| database_error.code().as_deref() == Some("23505"))
    {
        ApiError::conflict(meta)
    } else {
        ApiError::internal(meta, error)
    }
}
