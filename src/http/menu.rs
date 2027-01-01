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
    validation::{
        deserialize_optional_quantity_text, resolve_quantity_with_unit, validate_duration_seconds,
        validate_food_type,
    },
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
struct ReorderSubcategoriesRequest {
    #[validate(length(min = 1, max = 500))]
    subcategory_ids: Vec<Uuid>,
    category_hash_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReorderMenuItemsRequest {
    #[validate(length(min = 1, max = 500))]
    item_ids: Vec<Uuid>,
    category_hash_id: Option<Uuid>,
    subcategory_hash_id: Option<Uuid>,
    #[serde(default)]
    uncategorized_only: bool,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct MenuItemRequest {
    #[validate(length(min = 1, max = 255))]
    name: String,
    #[validate(length(max = 4000))]
    description: Option<String>,
    #[validate(length(max = 50))]
    food_type: Option<String>,
    duration: Option<i32>,
    duration_seconds: Option<i32>,
    category_hash_id: Option<Uuid>,
    subcategory_hash_id: Option<Uuid>,
    cost_price: Decimal,
    selling_price: Decimal,
    stock_quantity: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_quantity_text")]
    #[validate(length(max = 50))]
    quantity: Option<String>,
    #[validate(length(max = 50))]
    purchase_unit: Option<String>,
    is_today_available: Option<bool>,
    is_simple_variation: Option<bool>,
    sort_order_index: Option<i32>,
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

#[derive(Debug, Serialize, serde::Deserialize)]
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
    duration_seconds: Option<i32>,
    category_hash_id: Option<Uuid>,
    subcategory_hash_id: Option<Uuid>,
    is_today_available: bool,
    is_simple_variation: bool,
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
struct MenuCategoryQuery {
    search: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, serde::Deserialize)]
struct SubcategoryQuery {
    search: Option<String>,
    category_hash_id: Option<Uuid>,
    limit: Option<i64>,
}

#[derive(Debug, serde::Deserialize)]
struct MenuItemsQuery {
    search: Option<String>,
    category_id: Option<String>,
    category_hash_id: Option<Uuid>,
    subcategory_hash_id: Option<Uuid>,
    uncategorized_only: Option<bool>,
    is_available: Option<bool>,
    page: Option<i64>,
    limit: Option<i64>,
}

fn parse_category_filter(
    category_hash_id: Option<Uuid>,
    category_id: Option<&str>,
    meta: RequestMeta,
) -> Result<(Option<Uuid>, Option<i64>), ApiError> {
    if category_hash_id.is_some() {
        return Ok((category_hash_id, None));
    }
    let Some(raw) = category_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok((None, None));
    };
    if let Ok(uuid) = Uuid::parse_str(raw) {
        return Ok((Some(uuid), None));
    }
    if let Ok(id) = raw.parse::<i64>()
        && id > 0
    {
        return Ok((None, Some(id)));
    }
    Err(ApiError::validation(
        meta,
        "category_id must be a valid UUID or positive integer.",
        "category_id",
    ))
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/menu/categories",
            get(list_categories).post(create_category),
        )
        .route(
            "/api/v1/menu/categories/{category_id}",
            put(update_category)
                .patch(update_category)
                .delete(delete_category),
        )
        .route(
            "/api/v1/menu/subcategories",
            get(list_subcategories).post(create_subcategory),
        )
        .route(
            "/api/v1/menu/subcategories/{subcategory_id}",
            put(update_subcategory)
                .patch(update_subcategory)
                .delete(delete_subcategory),
        )
        .route("/api/v1/menu/categories/reorder", put(reorder_categories))
        .route(
            "/api/v1/menu/subcategories/reorder",
            put(reorder_subcategories),
        )
        .route("/api/v1/menu/items", get(list_items).post(create_item))
        .route(
            "/api/v1/menu/items/{item_id}",
            get(get_item)
                .put(update_item)
                .patch(update_item)
                .delete(delete_item),
        )
        .route("/api/v1/menu/items/reorder", put(reorder_menu_items))
        .route(
            "/api/v1/menu/items/{item_id}/availability",
            patch(update_item_availability),
        )
        .route(
            "/api/v1/menu/items/{item_id}/variations/{variation_id}/availability",
            patch(update_variation_availability),
        )
        .route("/api/v1/sold-out-board", get(list_sold_out))
        .route("/api/v1/sold-out-board/reset-all", post(reset_sold_out))
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_read(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("menu:read")
        || auth.has_permission("menu:write")
        || auth.has_permission("sold_out:write")
    {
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

fn require_sold_out_write(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("menu:write") || auth.has_permission("sold_out:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn list_categories(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<MenuCategoryQuery>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let plan = SearchQueryPlan::build_with_config(query.search, &state.search, meta)?;
    let limit = search::parse_limit(
        query.limit,
        state.search.max_limit,
        state.search.max_limit,
        meta,
    )?;
    let cache_filter = format!(
        "categories:mode={:?}:q={}:limit={limit}",
        plan.mode, plan.raw_normalized
    );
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
    let rows = match plan.mode {
        SearchMode::Empty => {
            sqlx::query(
                r#"
                SELECT hash_id, name, is_active, position, created_at, updated_at
                FROM menu_categories
                WHERE cafe_id = $1 AND is_deleted = FALSE
                ORDER BY position ASC, name ASC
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
                SELECT hash_id, name, is_active, position, created_at, updated_at
                FROM menu_categories
                WHERE cafe_id = $1 AND is_deleted = FALSE AND lower(name) LIKE $2 ESCAPE E'\\'
                ORDER BY (lower(name) = $3) DESC, position ASC, name ASC
                LIMIT $4
                "#,
            )
            .bind(auth.cafe_id)
            .bind(&plan.prefix_pattern)
            .bind(&plan.raw_normalized)
            .bind(limit)
            .fetch_all(&state.pool)
            .await
        }
        SearchMode::Full => {
            let fuzzy = plan.fuzzy_term.as_deref().unwrap_or(&plan.raw_normalized);
            sqlx::query(
                r#"
                SELECT hash_id, name, is_active, position, created_at, updated_at
                FROM menu_categories
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND (
                      lower(name) LIKE $2 ESCAPE E'\\'
                      OR lower(name) % $3
                      OR $3 <% lower(name)
                  )
                ORDER BY
                    CASE
                        WHEN lower(name) = $3 THEN 4
                        WHEN lower(name) LIKE $4 ESCAPE E'\\' THEN 3
                        WHEN lower(name) LIKE $2 ESCAPE E'\\' THEN 2
                        ELSE 1
                    END DESC,
                    GREATEST(similarity(lower(name), $3), word_similarity($3, lower(name))) DESC,
                    position ASC,
                    name ASC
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
        None => {
            normalize_and_next_category_position(&mut transaction, auth.cafe_id, auth.user_id, meta)
                .await?
        }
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

async fn update_category(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(category_id): Path<Uuid>,
    Json(request): Json<CategoryRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.position.is_some_and(|p| p < 0) {
        return Err(ApiError::validation(
            meta,
            "position must be zero or greater.",
            "position",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        UPDATE menu_categories
        SET name = $1,
            position = COALESCE($2, position),
            updated_by = $3,
            updated_at = NOW()
        WHERE hash_id = $4 AND cafe_id = $5 AND is_deleted = FALSE
        RETURNING hash_id, name, is_active, position, created_at, updated_at
        "#,
    )
    .bind(request.name.trim())
    .bind(request.position)
    .bind(auth.user_id)
    .bind(category_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| map_menu_write_error(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.category_updated",
        "menu_category",
        Some(category_id),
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
        StatusCode::OK,
        "Menu category updated successfully.",
        category,
    ))
}

async fn delete_category(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(category_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted = sqlx::query(
        "UPDATE menu_categories SET is_deleted = TRUE, is_active = FALSE, updated_by = $1, updated_at = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND is_deleted = FALSE \
         RETURNING position",
    )
    .bind(auth.user_id)
    .bind(category_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let removed_position: i32 = deleted
        .try_get("position")
        .map_err(|error| ApiError::internal(meta, error))?;
    compact_category_scope_after_removal(
        &mut transaction,
        auth.cafe_id,
        removed_position,
        auth.user_id,
        meta,
    )
    .await?;
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, 'categories', $2) \
         ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(auth.cafe_id)
    .bind(category_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.category_deleted",
        "menu_category",
        Some(category_id),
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
        "Menu category deleted successfully.",
        Option::<()>::None,
    ))
}

async fn list_subcategories(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<SubcategoryQuery>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let plan = SearchQueryPlan::build_with_config(query.search, &state.search, meta)?;
    let limit = search::parse_limit(
        query.limit,
        state.search.max_limit,
        state.search.max_limit,
        meta,
    )?;
    let cache_filter = format!(
        "subcategories:mode={:?}:q={}:cat_uuid={:?}:limit={limit}",
        plan.mode, plan.raw_normalized, query.category_hash_id
    );
    let cache_key = cache::versioned_key(&state.redis, auth.cafe_id, "menu", &cache_filter).await;
    if let Some(key) = &cache_key
        && let Some(subcategories) = cache::get::<Vec<SubcategoryData>>(&state.redis, key).await
    {
        return Ok(success(
            meta,
            StatusCode::OK,
            "Menu subcategories retrieved successfully.",
            subcategories,
        ));
    }
    let rows = match plan.mode {
        SearchMode::Empty => {
            sqlx::query(
                r#"
                SELECT s.hash_id, s.name, c.hash_id AS category_hash_id,
                       s.is_active, s.position, s.created_at, s.updated_at
                FROM menu_subcategories s
                JOIN menu_categories c ON c.id = s.category_id
                WHERE s.cafe_id = $1
                  AND s.is_deleted = FALSE
                  AND c.is_deleted = FALSE
                  AND ($2::uuid IS NULL OR c.hash_id = $2)
                ORDER BY s.position ASC, s.name ASC
                LIMIT $3
                "#,
            )
            .bind(auth.cafe_id)
            .bind(query.category_hash_id)
            .bind(limit)
            .fetch_all(&state.pool)
            .await
        }
        SearchMode::PrefixOnly => {
            sqlx::query(
                r#"
                SELECT s.hash_id, s.name, c.hash_id AS category_hash_id,
                       s.is_active, s.position, s.created_at, s.updated_at
                FROM menu_subcategories s
                JOIN menu_categories c ON c.id = s.category_id
                WHERE s.cafe_id = $1
                  AND s.is_deleted = FALSE
                  AND c.is_deleted = FALSE
                  AND ($2::uuid IS NULL OR c.hash_id = $2)
                  AND lower(s.name) LIKE $3 ESCAPE E'\\'
                ORDER BY (lower(s.name) = $4) DESC, s.position ASC, s.name ASC
                LIMIT $5
                "#,
            )
            .bind(auth.cafe_id)
            .bind(query.category_hash_id)
            .bind(&plan.prefix_pattern)
            .bind(&plan.raw_normalized)
            .bind(limit)
            .fetch_all(&state.pool)
            .await
        }
        SearchMode::Full => {
            let fuzzy = plan.fuzzy_term.as_deref().unwrap_or(&plan.raw_normalized);
            sqlx::query(
                r#"
                SELECT s.hash_id, s.name, c.hash_id AS category_hash_id,
                       s.is_active, s.position, s.created_at, s.updated_at
                FROM menu_subcategories s
                JOIN menu_categories c ON c.id = s.category_id
                WHERE s.cafe_id = $1
                  AND s.is_deleted = FALSE
                  AND c.is_deleted = FALSE
                  AND ($2::uuid IS NULL OR c.hash_id = $2)
                  AND (
                      lower(s.name) LIKE $3 ESCAPE E'\\'
                      OR lower(s.name) % $4
                      OR $4 <% lower(s.name)
                  )
                ORDER BY
                    CASE
                        WHEN lower(s.name) = $4 THEN 4
                        WHEN lower(s.name) LIKE $5 ESCAPE E'\\' THEN 3
                        WHEN lower(s.name) LIKE $3 ESCAPE E'\\' THEN 2
                        ELSE 1
                    END DESC,
                    GREATEST(similarity(lower(s.name), $4), word_similarity($4, lower(s.name))) DESC,
                    s.position ASC,
                    s.name ASC
                LIMIT $6
                "#,
            )
            .bind(auth.cafe_id)
            .bind(query.category_hash_id)
            .bind(&plan.contains_pattern)
            .bind(fuzzy)
            .bind(&plan.prefix_pattern)
            .bind(limit)
            .fetch_all(&state.pool)
            .await
        }
    }
    .map_err(|error| ApiError::internal(meta, error))?;
    let list = rows
        .iter()
        .map(|row| map_subcategory(row, meta))
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(key) = &cache_key {
        cache::set(&state.redis, key, &list).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu subcategories retrieved successfully.",
        list,
    ))
}

async fn update_subcategory(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(subcategory_id): Path<Uuid>,
    Json(request): Json<SubcategoryRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.position.is_some_and(|p| p < 0) {
        return Err(ApiError::validation(
            meta,
            "position must be zero or greater.",
            "position",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing = sqlx::query(
        "SELECT category_id, position FROM menu_subcategories \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(subcategory_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let existing_category_id: i64 = existing
        .try_get("category_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing_position: i32 = existing
        .try_get("position")
        .map_err(|error| ApiError::internal(meta, error))?;

    let category_id = resolve_category(
        &mut transaction,
        auth.cafe_id,
        Some(request.category_hash_id),
        meta,
    )
    .await?
    .ok_or_else(|| {
        ApiError::validation(meta, "category_hash_id is not valid.", "category_hash_id")
    })?;
    let next_position = if category_id != existing_category_id {
        compact_subcategory_scope_after_removal(
            &mut transaction,
            auth.cafe_id,
            existing_category_id,
            existing_position,
            auth.user_id,
            meta,
        )
        .await?;
        match request.position {
            Some(v) => v,
            None => {
                normalize_and_next_subcategory_position(
                    &mut transaction,
                    auth.cafe_id,
                    category_id,
                    auth.user_id,
                    meta,
                )
                .await?
            }
        }
    } else {
        request.position.unwrap_or(existing_position)
    };
    let row = sqlx::query(
        r#"
        WITH updated AS (
            UPDATE menu_subcategories
            SET name = $1,
                category_id = $2,
                position = $3,
                updated_by = $4,
                updated_at = NOW()
            WHERE hash_id = $5 AND cafe_id = $6 AND is_deleted = FALSE
            RETURNING *
        )
        SELECT s.hash_id, s.name, c.hash_id AS category_hash_id,
               s.is_active, s.position, s.created_at, s.updated_at
        FROM updated s
        JOIN menu_categories c ON c.id = s.category_id
        "#,
    )
    .bind(request.name.trim())
    .bind(category_id)
    .bind(next_position)
    .bind(auth.user_id)
    .bind(subcategory_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| map_menu_write_error(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.subcategory_updated",
        "menu_subcategory",
        Some(subcategory_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    let sub = map_subcategory(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu subcategory updated successfully.",
        sub,
    ))
}

async fn delete_subcategory(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(subcategory_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted = sqlx::query(
        "UPDATE menu_subcategories SET is_deleted = TRUE, is_active = FALSE, updated_by = $1, updated_at = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND is_deleted = FALSE \
         RETURNING category_id, position",
    )
    .bind(auth.user_id)
    .bind(subcategory_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let deleted_category_id: i64 = deleted
        .try_get("category_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let removed_position: i32 = deleted
        .try_get("position")
        .map_err(|error| ApiError::internal(meta, error))?;
    compact_subcategory_scope_after_removal(
        &mut transaction,
        auth.cafe_id,
        deleted_category_id,
        removed_position,
        auth.user_id,
        meta,
    )
    .await?;
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, 'menu_subcategories', $2) \
         ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(auth.cafe_id)
    .bind(subcategory_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.subcategory_deleted",
        "menu_subcategory",
        Some(subcategory_id),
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
        "Menu subcategory deleted successfully.",
        Option::<()>::None,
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
        None => {
            normalize_and_next_subcategory_position(
                &mut transaction,
                auth.cafe_id,
                category_id,
                auth.user_id,
                meta,
            )
            .await?
        }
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
          AND category.is_deleted = FALSE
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

async fn reorder_subcategories(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ReorderSubcategoriesRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut unique = std::collections::HashSet::new();
    if request.subcategory_ids.iter().any(|id| !unique.insert(*id)) {
        return Err(ApiError::validation(
            meta,
            "subcategory_ids must contain unique subcategory identifiers.",
            "subcategory_ids",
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
                "SELECT id FROM menu_categories WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR SHARE",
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
    let updated = sqlx::query(
        r#"
        WITH requested AS (
            SELECT hash_id, (ordinality - 1)::INTEGER AS position
            FROM unnest($1::UUID[]) WITH ORDINALITY AS item(hash_id, ordinality)
        )
        UPDATE menu_subcategories AS subcategory
        SET position = requested.position, updated_by = $2, updated_at = NOW()
        FROM requested
        WHERE subcategory.hash_id = requested.hash_id
          AND subcategory.cafe_id = $3
          AND subcategory.is_deleted = FALSE
          AND ($4::BIGINT IS NULL OR subcategory.category_id = $4)
        "#,
    )
    .bind(&request.subcategory_ids)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .bind(category_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if updated.rows_affected() != request.subcategory_ids.len() as u64 {
        return Err(ApiError::conflict(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.subcategories_reordered",
        "menu_subcategory",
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
        "Menu subcategories reordered successfully.",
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
    if request.subcategory_hash_id.is_some() && request.uncategorized_only {
        return Err(ApiError::validation(
            meta,
            "subcategory_hash_id and uncategorized_only cannot both be set.",
            "subcategory_hash_id",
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
    let subcategory_id = if let Some(subcategory_hash_id) = request.subcategory_hash_id {
        Some(
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM menu_subcategories \
                 WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE \
                   AND ($3::BIGINT IS NULL OR category_id = $3) \
                 FOR SHARE",
            )
            .bind(subcategory_hash_id)
            .bind(auth.cafe_id)
            .bind(category_id)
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
        WHERE cafe_id = $1
          AND is_deleted = FALSE
          AND ($2::BIGINT IS NULL OR category_id = $2)
          AND (
              (NOT $3::BOOLEAN AND $4::BIGINT IS NULL)
              OR ($3::BOOLEAN AND subcategory_id IS NULL)
              OR ($4::BIGINT IS NOT NULL AND subcategory_id = $4)
          )
        ORDER BY id
        FOR UPDATE
        "#,
    )
    .bind(auth.cafe_id)
    .bind(category_id)
    .bind(request.uncategorized_only)
    .bind(subcategory_id)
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
          AND menu_item.is_deleted = FALSE
          AND ($4::BIGINT IS NULL OR menu_item.category_id = $4)
          AND (
              (NOT $5::BOOLEAN AND $6::BIGINT IS NULL)
              OR ($5::BOOLEAN AND menu_item.subcategory_id IS NULL)
              OR ($6::BIGINT IS NOT NULL AND menu_item.subcategory_id = $6)
          )
        "#,
    )
    .bind(&request.item_ids)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .bind(category_id)
    .bind(request.uncategorized_only)
    .bind(subcategory_id)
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
    Query(query): Query<MenuItemsQuery>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let uncategorized_only = query.uncategorized_only.unwrap_or(false);
    if query.subcategory_hash_id.is_some() && uncategorized_only {
        return Err(ApiError::validation(
            meta,
            "subcategory_hash_id and uncategorized_only cannot both be set.",
            "subcategory_hash_id",
        ));
    }
    let plan = SearchQueryPlan::build_with_config(query.search, &state.search, meta)?;
    let (cat_hash_id, cat_id) =
        parse_category_filter(query.category_hash_id, query.category_id.as_deref(), meta)?;
    let page = search::parse_page(query.page, meta)?;
    let default_limit = if query.page.is_some() {
        state.search.default_limit
    } else {
        state.search.max_limit
    };
    let limit = search::parse_limit(query.limit, default_limit, state.search.max_limit, meta)?;
    let offset = (page - 1) * limit;
    let cache_filter = format!(
        "items:mode={:?}:q={}:cat_uuid={:?}:cat_id={:?}:sub_uuid={:?}:uncat={}:avail={:?}:page={page}:limit={limit}",
        plan.mode,
        plan.raw_normalized,
        cat_hash_id,
        cat_id,
        query.subcategory_hash_id,
        uncategorized_only,
        query.is_available
    );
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
    let rows = match plan.mode {
        SearchMode::Empty => {
            sqlx::query(
                r#"
                SELECT i.hash_id, i.name, i.description, i.food_type, i.duration, i.duration_seconds,
                       c.hash_id AS category_hash_id, s.hash_id AS subcategory_hash_id,
                       i.is_today_available, i.is_simple_variation, i.cost_price, i.selling_price,
                       i.stock_quantity, i.quantity, i.purchase_unit,
                       i.sort_order_index, i.created_at, i.updated_at
                FROM menu_items i
                LEFT JOIN menu_categories c ON c.id = i.category_id
                LEFT JOIN menu_subcategories s ON s.id = i.subcategory_id
                WHERE i.cafe_id = $1
                  AND i.is_deleted = FALSE
                  AND ($2::uuid IS NULL OR c.hash_id = $2)
                  AND ($3::bigint IS NULL OR i.category_id = $3)
                  AND ($4::boolean IS NULL OR i.is_today_available = $4)
                  AND ($5::uuid IS NULL OR s.hash_id = $5)
                  AND (NOT $6::boolean OR i.subcategory_id IS NULL)
                ORDER BY i.sort_order_index ASC, i.name ASC, i.id ASC
                LIMIT $7 OFFSET $8
                "#,
            )
            .bind(auth.cafe_id)
            .bind(cat_hash_id)
            .bind(cat_id)
            .bind(query.is_available)
            .bind(query.subcategory_hash_id)
            .bind(uncategorized_only)
            .bind(limit)
            .bind(offset)
            .fetch_all(&state.pool)
            .await
        }
        SearchMode::PrefixOnly => {
            sqlx::query(
                r#"
                SELECT i.hash_id, i.name, i.description, i.food_type, i.duration, i.duration_seconds,
                       c.hash_id AS category_hash_id, s.hash_id AS subcategory_hash_id,
                       i.is_today_available, i.is_simple_variation, i.cost_price, i.selling_price,
                       i.stock_quantity, i.quantity, i.purchase_unit,
                       i.sort_order_index, i.created_at, i.updated_at
                FROM menu_items i
                LEFT JOIN menu_categories c ON c.id = i.category_id
                LEFT JOIN menu_subcategories s ON s.id = i.subcategory_id
                WHERE i.cafe_id = $1
                  AND i.is_deleted = FALSE
                  AND ($2::uuid IS NULL OR c.hash_id = $2)
                  AND ($3::bigint IS NULL OR i.category_id = $3)
                  AND ($4::boolean IS NULL OR i.is_today_available = $4)
                  AND ($5::uuid IS NULL OR s.hash_id = $5)
                  AND (NOT $6::boolean OR i.subcategory_id IS NULL)
                  AND lower(i.name) LIKE $7 ESCAPE E'\\'
                ORDER BY (lower(i.name) = $8) DESC, i.sort_order_index ASC, i.name ASC, i.id ASC
                LIMIT $9 OFFSET $10
                "#,
            )
            .bind(auth.cafe_id)
            .bind(cat_hash_id)
            .bind(cat_id)
            .bind(query.is_available)
            .bind(query.subcategory_hash_id)
            .bind(uncategorized_only)
            .bind(&plan.prefix_pattern)
            .bind(&plan.raw_normalized)
            .bind(limit)
            .bind(offset)
            .fetch_all(&state.pool)
            .await
        }
        SearchMode::Full => {
            let fuzzy = plan.fuzzy_term.as_deref().unwrap_or(&plan.raw_normalized);
            sqlx::query(
                r#"
                SELECT i.hash_id, i.name, i.description, i.food_type, i.duration, i.duration_seconds,
                       c.hash_id AS category_hash_id, s.hash_id AS subcategory_hash_id,
                       i.is_today_available, i.is_simple_variation, i.cost_price, i.selling_price,
                       i.stock_quantity, i.quantity, i.purchase_unit,
                       i.sort_order_index, i.created_at, i.updated_at
                FROM menu_items i
                LEFT JOIN menu_categories c ON c.id = i.category_id
                LEFT JOIN menu_subcategories s ON s.id = i.subcategory_id
                WHERE i.cafe_id = $1
                  AND i.is_deleted = FALSE
                  AND ($2::uuid IS NULL OR c.hash_id = $2)
                  AND ($3::bigint IS NULL OR i.category_id = $3)
                  AND ($4::boolean IS NULL OR i.is_today_available = $4)
                  AND ($11::uuid IS NULL OR s.hash_id = $11)
                  AND (NOT $12::boolean OR i.subcategory_id IS NULL)
                  AND (
                      lower(i.name) LIKE $5 ESCAPE E'\\'
                      OR (
                          $6 <> ''
                          AND to_tsvector('simple', COALESCE(i.name, '') || ' ' || COALESCE(i.description, ''))
                              @@ to_tsquery('simple', $6)
                      )
                      OR lower(i.name) % $7
                      OR $7 <% lower(i.name)
                  )
                ORDER BY
                    CASE
                        WHEN lower(i.name) = $7 THEN 5
                        WHEN lower(i.name) LIKE $8 ESCAPE E'\\' THEN 4
                        WHEN lower(i.name) LIKE $5 ESCAPE E'\\' THEN 3
                        WHEN (
                            $6 <> ''
                            AND to_tsvector('simple', COALESCE(i.name, '') || ' ' || COALESCE(i.description, ''))
                                @@ to_tsquery('simple', $6)
                        ) THEN 2
                        ELSE 1
                    END DESC,
                    GREATEST(similarity(lower(i.name), $7), word_similarity($7, lower(i.name))) DESC,
                    i.sort_order_index ASC,
                    i.name ASC,
                    i.id ASC
                LIMIT $9 OFFSET $10
                "#,
            )
            .bind(auth.cafe_id)
            .bind(cat_hash_id)
            .bind(cat_id)
            .bind(query.is_available)
            .bind(&plan.contains_pattern)
            .bind(&plan.tsquery)
            .bind(fuzzy)
            .bind(&plan.prefix_pattern)
            .bind(limit)
            .bind(offset)
            .bind(query.subcategory_hash_id)
            .bind(uncategorized_only)
            .fetch_all(&state.pool)
            .await
        }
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
    let food_type = validate_food_type(meta, "food_type", request.food_type.as_deref())?;
    let duration_seconds =
        validate_duration_seconds(meta, "duration_seconds", request.duration_seconds)?;
    let quantity =
        resolve_quantity_with_unit(request.quantity.clone(), request.purchase_unit.as_deref());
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
    if request.sort_order_index.is_some_and(|v| v < 0) {
        return Err(ApiError::validation(
            meta,
            "sort_order_index must be zero or greater.",
            "sort_order_index",
        ));
    }
    let sort_order_index = match request.sort_order_index {
        Some(v) => v,
        None => {
            normalize_and_next_menu_item_sort_order(
                &mut transaction,
                auth.cafe_id,
                category_id,
                subcategory_id,
                auth.user_id,
                meta,
            )
            .await?
        }
    };
    let row = sqlx::query(
        r#"
        INSERT INTO menu_items
            (cafe_id, name, description, food_type, duration, duration_seconds,
             category_id, subcategory_id, is_today_available, is_simple_variation,
             cost_price, selling_price, stock_quantity, quantity, purchase_unit,
             sort_order_index, created_by, updated_by)
        VALUES ($1, $2, $3, $4, COALESCE($5, 15), $6,
                $7, $8, COALESCE($9, TRUE), COALESCE($10, TRUE),
                $11, $12, $13, $14, $15, $16, $17, $17)
        RETURNING hash_id, name, description, food_type, duration, duration_seconds,
                  category_id, subcategory_id, is_today_available, is_simple_variation,
                  cost_price, selling_price, stock_quantity, quantity,
                  purchase_unit, sort_order_index, created_at, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.name)
    .bind(&request.description)
    .bind(food_type.as_deref().unwrap_or("veg"))
    .bind(request.duration)
    .bind(duration_seconds)
    .bind(category_id)
    .bind(subcategory_id)
    .bind(request.is_today_available)
    .bind(request.is_simple_variation)
    .bind(request.cost_price)
    .bind(request.selling_price)
    .bind(stock_quantity)
    .bind(&quantity)
    .bind(&request.purchase_unit)
    .bind(sort_order_index)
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
        SELECT i.hash_id, i.name, i.description, i.food_type, i.duration, i.duration_seconds,
               c.hash_id AS category_hash_id, s.hash_id AS subcategory_hash_id,
               i.is_today_available, i.is_simple_variation, i.cost_price, i.selling_price,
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

async fn get_item(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let row = sqlx::query(
        r#"
        SELECT i.hash_id, i.name, i.description, i.food_type, i.duration, i.duration_seconds,
               c.hash_id AS category_hash_id, s.hash_id AS subcategory_hash_id,
               i.is_today_available, i.is_simple_variation, i.cost_price, i.selling_price,
               i.stock_quantity, i.quantity, i.purchase_unit,
               i.sort_order_index, i.created_at, i.updated_at
        FROM menu_items i
        LEFT JOIN menu_categories c ON c.id = i.category_id
        LEFT JOIN menu_subcategories s ON s.id = i.subcategory_id
        WHERE i.hash_id = $1 AND i.cafe_id = $2 AND i.is_deleted = FALSE
        "#,
    )
    .bind(item_id)
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let item = map_menu_item(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu item retrieved successfully.",
        item,
    ))
}

async fn update_item(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
    Json(request): Json<MenuItemRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let food_type = validate_food_type(meta, "food_type", request.food_type.as_deref())?;
    let duration_seconds =
        validate_duration_seconds(meta, "duration_seconds", request.duration_seconds)?;
    if request.cost_price < Decimal::ZERO
        || request.selling_price < Decimal::ZERO
        || request
            .stock_quantity
            .is_some_and(|qty| qty < Decimal::ZERO)
        || request.duration.is_some_and(|d| d < 0)
    {
        return Err(ApiError::validation(
            meta,
            "Pricing, duration, and stock fields must be zero or greater.",
            "selling_price",
        ));
    }
    if request.sort_order_index.is_some_and(|v| v < 0) {
        return Err(ApiError::validation(
            meta,
            "sort_order_index must be zero or greater.",
            "sort_order_index",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing = sqlx::query(
        "SELECT id, category_id, subcategory_id, sort_order_index \
         FROM menu_items WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(item_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let existing_category_id: Option<i64> = existing
        .try_get("category_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing_subcategory_id: Option<i64> = existing
        .try_get("subcategory_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing_sort_order: i32 = existing
        .try_get("sort_order_index")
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
    let scope_changed =
        category_id != existing_category_id || subcategory_id != existing_subcategory_id;
    let next_sort_order = if scope_changed {
        compact_menu_item_scope_after_removal(
            &mut transaction,
            auth.cafe_id,
            existing_category_id,
            existing_subcategory_id,
            existing_sort_order,
            auth.user_id,
            meta,
        )
        .await?;
        match request.sort_order_index {
            Some(v) => v,
            None => {
                normalize_and_next_menu_item_sort_order(
                    &mut transaction,
                    auth.cafe_id,
                    category_id,
                    subcategory_id,
                    auth.user_id,
                    meta,
                )
                .await?
            }
        }
    } else {
        request.sort_order_index.unwrap_or(existing_sort_order)
    };
    let res = sqlx::query(
        r#"
        UPDATE menu_items
        SET name = $1,
            description = $2,
            food_type = COALESCE($3, food_type),
            duration = COALESCE($4, duration),
            duration_seconds = COALESCE($5, duration_seconds),
            category_id = $6,
            subcategory_id = $7,
            is_today_available = COALESCE($8, is_today_available),
            is_simple_variation = COALESCE($9, is_simple_variation),
            cost_price = $10,
            selling_price = $11,
            stock_quantity = COALESCE($12, stock_quantity),
            quantity = COALESCE($13, quantity),
            purchase_unit = COALESCE($14, purchase_unit),
            sort_order_index = $15,
            updated_by = $16,
            updated_at = NOW()
        WHERE hash_id = $17 AND cafe_id = $18 AND is_deleted = FALSE
        "#,
    )
    .bind(request.name.trim())
    .bind(&request.description)
    .bind(food_type.as_deref())
    .bind(request.duration)
    .bind(duration_seconds)
    .bind(category_id)
    .bind(subcategory_id)
    .bind(request.is_today_available)
    .bind(request.is_simple_variation)
    .bind(request.cost_price)
    .bind(request.selling_price)
    .bind(request.stock_quantity)
    .bind(&request.quantity)
    .bind(&request.purchase_unit)
    .bind(next_sort_order)
    .bind(auth.user_id)
    .bind(item_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| map_menu_write_error(meta, error))?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.item_updated",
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
    let row = sqlx::query(
        r#"
        SELECT i.hash_id, i.name, i.description, i.food_type, i.duration, i.duration_seconds,
               c.hash_id AS category_hash_id, s.hash_id AS subcategory_hash_id,
               i.is_today_available, i.is_simple_variation, i.cost_price, i.selling_price,
               i.stock_quantity, i.quantity, i.purchase_unit,
               i.sort_order_index, i.created_at, i.updated_at
        FROM menu_items i
        LEFT JOIN menu_categories c ON c.id = i.category_id
        LEFT JOIN menu_subcategories s ON s.id = i.subcategory_id
        WHERE i.hash_id = $1 AND i.cafe_id = $2
        "#,
    )
    .bind(item_id)
    .bind(auth.cafe_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let item = map_menu_item(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Menu item updated successfully.",
        item,
    ))
}

async fn delete_item(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted = sqlx::query(
        "UPDATE menu_items SET is_deleted = TRUE, is_today_available = FALSE, updated_by = $1, updated_at = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND is_deleted = FALSE \
         RETURNING category_id, subcategory_id, sort_order_index",
    )
    .bind(auth.user_id)
    .bind(item_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let deleted_category_id: Option<i64> = deleted
        .try_get("category_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted_subcategory_id: Option<i64> = deleted
        .try_get("subcategory_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted_sort_order: i32 = deleted
        .try_get("sort_order_index")
        .map_err(|error| ApiError::internal(meta, error))?;
    compact_menu_item_scope_after_removal(
        &mut transaction,
        auth.cafe_id,
        deleted_category_id,
        deleted_subcategory_id,
        deleted_sort_order,
        auth.user_id,
        meta,
    )
    .await?;
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, 'menu_items', $2) \
         ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(auth.cafe_id)
    .bind(item_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.item_deleted",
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
        "Menu item deleted successfully.",
        Option::<()>::None,
    ))
}

async fn update_item_availability(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
    Json(request): Json<AvailabilityRequest>,
) -> Result<Response, ApiError> {
    require_sold_out_write(&auth, meta)?;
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
    require_sold_out_write(&auth, meta)?;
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
         WHERE cafe_id = $1 AND is_today_available = FALSE AND is_deleted = FALSE \
         ORDER BY sort_order_index ASC",
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let variations = sqlx::query_scalar::<_, Uuid>(
        "SELECT hash_id FROM menu_item_variations \
         WHERE cafe_id = $1 AND is_today_available = FALSE AND is_deleted = FALSE \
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
    require_sold_out_write(&auth, meta)?;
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

pub(super) async fn normalize_and_next_menu_item_sort_order(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    category_id: Option<i64>,
    subcategory_id: Option<i64>,
    user_id: i64,
    meta: RequestMeta,
) -> Result<i32, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT id, sort_order_index
        FROM menu_items
        WHERE cafe_id = $1
          AND is_deleted = FALSE
          AND category_id IS NOT DISTINCT FROM $2
          AND subcategory_id IS NOT DISTINCT FROM $3
        ORDER BY sort_order_index ASC, id ASC
        FOR UPDATE
        "#,
    )
    .bind(cafe_id)
    .bind(category_id)
    .bind(subcategory_id)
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
                    "UPDATE menu_items \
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

pub(super) async fn compact_menu_item_scope_after_removal(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    category_id: Option<i64>,
    subcategory_id: Option<i64>,
    removed_sort_order: i32,
    user_id: i64,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        UPDATE menu_items
        SET sort_order_index = sort_order_index - 1,
            updated_by = $5,
            updated_at = NOW()
        WHERE cafe_id = $1
          AND is_deleted = FALSE
          AND category_id IS NOT DISTINCT FROM $2
          AND subcategory_id IS NOT DISTINCT FROM $3
          AND sort_order_index > $4
        "#,
    )
    .bind(cafe_id)
    .bind(category_id)
    .bind(subcategory_id)
    .bind(removed_sort_order)
    .bind(user_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

pub(super) fn plan_normalized_sort_positions(entries: &[(i64, i32)]) -> (Vec<(i64, i32)>, i32) {
    if entries.is_empty() {
        return (Vec::new(), 0);
    }
    let mut seen = std::collections::HashSet::with_capacity(entries.len());
    let mut needs_normalization = false;
    let mut max_index: i32 = -1;
    for (_, current) in entries {
        if *current < 0 || !seen.insert(*current) {
            needs_normalization = true;
        }
        if *current > max_index {
            max_index = *current;
        }
    }
    if needs_normalization {
        let updates = entries
            .iter()
            .enumerate()
            .filter_map(|(seq, (id, current))| {
                let target = seq as i32;
                (*current != target).then_some((*id, target))
            })
            .collect();
        return (updates, entries.len() as i32);
    }
    (Vec::new(), max_index.saturating_add(1))
}

pub(super) async fn normalize_and_next_category_position(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    user_id: i64,
    meta: RequestMeta,
) -> Result<i32, ApiError> {
    let rows = sqlx::query(
        "SELECT id, position FROM menu_categories \
         WHERE cafe_id = $1 AND is_deleted = FALSE \
         ORDER BY position ASC, id ASC FOR UPDATE",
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
        let position: i32 = row
            .try_get("position")
            .map_err(|error| ApiError::internal(meta, error))?;
        entries.push((id, position));
    }
    let (updates, next_position) = plan_normalized_sort_positions(&entries);
    for (id, target) in updates {
        sqlx::query(
            "UPDATE menu_categories \
             SET position = $1, updated_by = $2, updated_at = NOW() \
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
    Ok(next_position)
}

pub(super) async fn compact_category_scope_after_removal(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    removed_position: i32,
    user_id: i64,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE menu_categories \
         SET position = position - 1, updated_by = $3, updated_at = NOW() \
         WHERE cafe_id = $1 AND is_deleted = FALSE AND position > $2",
    )
    .bind(cafe_id)
    .bind(removed_position)
    .bind(user_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

pub(super) async fn normalize_and_next_subcategory_position(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    category_id: i64,
    user_id: i64,
    meta: RequestMeta,
) -> Result<i32, ApiError> {
    let rows = sqlx::query(
        "SELECT id, position FROM menu_subcategories \
         WHERE cafe_id = $1 AND category_id = $2 AND is_deleted = FALSE \
         ORDER BY position ASC, id ASC FOR UPDATE",
    )
    .bind(cafe_id)
    .bind(category_id)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mut entries = Vec::with_capacity(rows.len());
    for row in &rows {
        let id: i64 = row
            .try_get("id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let position: i32 = row
            .try_get("position")
            .map_err(|error| ApiError::internal(meta, error))?;
        entries.push((id, position));
    }
    let (updates, next_position) = plan_normalized_sort_positions(&entries);
    for (id, target) in updates {
        sqlx::query(
            "UPDATE menu_subcategories \
             SET position = $1, updated_by = $2, updated_at = NOW() \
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
    Ok(next_position)
}

pub(super) async fn compact_subcategory_scope_after_removal(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    category_id: i64,
    removed_position: i32,
    user_id: i64,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE menu_subcategories \
         SET position = position - 1, updated_by = $4, updated_at = NOW() \
         WHERE cafe_id = $1 AND category_id = $2 AND is_deleted = FALSE AND position > $3",
    )
    .bind(cafe_id)
    .bind(category_id)
    .bind(removed_position)
    .bind(user_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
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
        "SELECT id FROM menu_categories WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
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
        "SELECT id FROM menu_subcategories WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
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
        duration_seconds: row
            .try_get("duration_seconds")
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
        is_simple_variation: row
            .try_get("is_simple_variation")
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

#[cfg(test)]
mod tests {
    use axum::{Extension, body::Body, http::Request, routing::get};
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::{list_categories, list_items, parse_category_filter};
    use crate::{
        config::RateLimitConfig,
        error::RequestMeta,
        http::{AppState, auth::AuthContext},
        security::TokenService,
    };

    fn meta() -> RequestMeta {
        RequestMeta {
            transaction_id: Uuid::new_v4(),
        }
    }

    fn test_state() -> AppState {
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
        AppState::new(pool, redis, tokens, RateLimitConfig::default(), Vec::new())
    }

    #[test]
    fn category_filter_accepts_uuid_or_positive_int_and_rejects_invalid() {
        let id = Uuid::new_v4();
        assert_eq!(
            parse_category_filter(Some(id), None, meta()).unwrap(),
            (Some(id), None)
        );
        assert_eq!(
            parse_category_filter(None, Some(&id.to_string()), meta()).unwrap(),
            (Some(id), None)
        );
        assert_eq!(
            parse_category_filter(None, Some("42"), meta()).unwrap(),
            (None, Some(42))
        );
        assert!(parse_category_filter(None, Some("0"), meta()).is_err());
        assert!(parse_category_filter(None, Some("not-an-id"), meta()).is_err());
    }

    #[test]
    fn menu_item_request_deserializes_flutter_fields_and_flexible_quantity() {
        let req: super::MenuItemRequest = serde_json::from_value(serde_json::json!({
            "name": "Iced Matcha Latte",
            "description": null,
            "food_type": "Vegetarian",
            "duration": 4,
            "duration_seconds": 30,
            "cost_price": 60,
            "selling_price": 180,
            "quantity": 250,
            "purchase_unit": "ml",
            "is_simple_variation": true
        }))
        .expect("menu item request should deserialize");
        assert_eq!(req.food_type.as_deref(), Some("Vegetarian"));
        assert_eq!(req.duration_seconds, Some(30));
        assert_eq!(req.quantity.as_deref(), Some("250"));
        assert_eq!(req.is_simple_variation, Some(true));
    }

    #[tokio::test]
    async fn list_menu_endpoints_reject_invalid_pagination_bounds() {
        let app = axum::Router::new()
            .route("/api/v1/menu/categories", get(list_categories))
            .route("/api/v1/menu/subcategories", get(super::list_subcategories))
            .route("/api/v1/menu/items", get(list_items))
            .with_state(test_state())
            .layer(Extension(AuthContext::for_test(
                1,
                &["owner"],
                &["menu:read"],
            )))
            .layer(Extension(meta()));

        let cat_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/menu/categories?limit=501")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            cat_res.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );

        let sub_limit_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/menu/subcategories?limit=501")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            sub_limit_res.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );

        let overlong_search = "a".repeat(101);
        let sub_search_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/menu/subcategories?search={overlong_search}"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            sub_search_res.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );

        let sub_bad_cat_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/menu/subcategories?category_hash_id=not-a-uuid")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            sub_bad_cat_res.status(),
            axum::http::StatusCode::BAD_REQUEST
        );

        let item_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/menu/items?page=0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            item_res.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );

        let sub_uuid = Uuid::new_v4();
        let conflict_scope_res = app
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/menu/items?subcategory_hash_id={sub_uuid}&uncategorized_only=true"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            conflict_scope_res.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[test]
    fn reorder_menu_items_request_supports_subcategory_and_uncategorized_scopes() {
        let cat_id = Uuid::new_v4();
        let sub_id = Uuid::new_v4();
        let item_id = Uuid::new_v4();

        let scoped: super::ReorderMenuItemsRequest = serde_json::from_value(serde_json::json!({
            "item_ids": [item_id],
            "category_hash_id": cat_id,
            "subcategory_hash_id": sub_id
        }))
        .expect("scoped reorder request should deserialize");
        assert_eq!(scoped.category_hash_id, Some(cat_id));
        assert_eq!(scoped.subcategory_hash_id, Some(sub_id));
        assert!(!scoped.uncategorized_only);

        let uncat: super::ReorderMenuItemsRequest = serde_json::from_value(serde_json::json!({
            "item_ids": [item_id],
            "category_hash_id": cat_id,
            "uncategorized_only": true
        }))
        .expect("uncategorized reorder request should deserialize");
        assert!(uncat.uncategorized_only);
        assert_eq!(uncat.subcategory_hash_id, None);
    }

    #[tokio::test]
    async fn reorder_menu_items_endpoint_rejects_conflicting_scope_flags() {
        let app = axum::Router::new()
            .route(
                "/api/v1/menu/items/reorder",
                axum::routing::put(super::reorder_menu_items),
            )
            .with_state(test_state())
            .layer(Extension(AuthContext::for_test(
                1,
                &["owner"],
                &["menu:write"],
            )))
            .layer(Extension(meta()));

        let res = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/menu/items/reorder")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "item_ids": [Uuid::new_v4()],
                            "subcategory_hash_id": Uuid::new_v4(),
                            "uncategorized_only": true
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn reorder_subcategories_request_validates_bounds() {
        use validator::Validate;

        let empty: super::ReorderSubcategoriesRequest = serde_json::from_value(serde_json::json!({
            "subcategory_ids": []
        }))
        .expect("empty list should deserialize");
        assert!(empty.validate().is_err());

        let cat_id = Uuid::new_v4();
        let valid: super::ReorderSubcategoriesRequest = serde_json::from_value(serde_json::json!({
            "subcategory_ids": [Uuid::new_v4(), Uuid::new_v4()],
            "category_hash_id": cat_id
        }))
        .expect("valid scoped request should deserialize");
        assert!(valid.validate().is_ok());
        assert_eq!(valid.category_hash_id, Some(cat_id));
    }
}
