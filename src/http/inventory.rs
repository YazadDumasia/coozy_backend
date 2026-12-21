use axum::{
    Json, Router,
    extract::{Extension, State},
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
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct InventoryRequest {
    #[validate(length(min = 1, max = 200))]
    name: String,
    #[validate(length(max = 4000))]
    short_description: Option<String>,
    #[validate(length(min = 1, max = 50))]
    purchase_unit: String,
    cost_per_unit: Option<Decimal>,
    current_stock: Option<Decimal>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct StockAdjustmentRequest {
    inventory_hash_id: Uuid,
    quantity: Decimal,
    adjustment_type: String,
    #[validate(length(max = 200))]
    reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct InventoryData {
    hash_id: Uuid,
    name: String,
    short_description: Option<String>,
    purchase_unit: String,
    current_stock: Decimal,
    cost_per_unit: Decimal,
    is_enabled: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/inventory",
            get(list_inventory).post(create_inventory),
        )
        .route("/api/v1/inventory/adjust", post(adjust_inventory))
        .route("/api/v1/inventory/waste", post(record_waste))
        .route("/api/v1/inventory/shelf-count", post(record_shelf_count))
        .route("/api/v1/inventory/reorder", post(create_reorder_request))
        .route(
            "/api/v1/inventory/reorder-suggestions",
            get(reorder_suggestions),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_read(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("inventory:read") || auth.has_permission("inventory:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_write(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("inventory:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn list_inventory(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT hash_id, name, short_description, purchase_unit,
               current_stock, cost_per_unit, is_enabled, created_at, updated_at
        FROM inventory
        WHERE cafe_id = $1
        ORDER BY name ASC
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let inventory = rows
        .iter()
        .map(|row| map_inventory(row, meta))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Inventory retrieved successfully.",
        inventory,
    ))
}

async fn create_inventory(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<InventoryRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let cost = request.cost_per_unit.unwrap_or(Decimal::ZERO);
    let stock = request.current_stock.unwrap_or(Decimal::ZERO);
    if cost.is_sign_negative() || stock.is_sign_negative() {
        return Err(ApiError::validation(
            meta,
            "cost_per_unit and current_stock must be zero or greater.",
            "current_stock",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO inventory
            (cafe_id, name, short_description, purchase_unit, current_stock,
             cost_per_unit, created_by, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $7)
        RETURNING hash_id, name, short_description, purchase_unit,
                  current_stock, cost_per_unit, is_enabled, created_at, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.name)
    .bind(&request.short_description)
    .bind(&request.purchase_unit)
    .bind(stock)
    .bind(cost)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| map_inventory_error(meta, error))?;
    let hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "inventory.created",
        "inventory",
        Some(hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let inventory = map_inventory(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Inventory item created successfully.",
        inventory,
    ))
}

async fn adjust_inventory(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<StockAdjustmentRequest>,
) -> Result<Response, ApiError> {
    adjust_stock(state, meta, auth, request, "manual").await
}

async fn record_waste(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<StockAdjustmentRequest>,
) -> Result<Response, ApiError> {
    adjust_stock(state, meta, auth, request, "waste").await
}

async fn record_shelf_count(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<StockAdjustmentRequest>,
) -> Result<Response, ApiError> {
    adjust_stock(state, meta, auth, request, "shelfCount").await
}

async fn adjust_stock(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    request: StockAdjustmentRequest,
    kind: &str,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if !matches!(request.adjustment_type.as_str(), "add" | "remove") {
        return Err(ApiError::validation(
            meta,
            "adjustment_type must be add or remove.",
            "adjustment_type",
        ));
    }
    if request.quantity <= Decimal::ZERO {
        return Err(ApiError::validation(
            meta,
            "quantity must be greater than zero.",
            "quantity",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        "SELECT id, name, current_stock FROM inventory \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_enabled = TRUE FOR UPDATE",
    )
    .bind(request.inventory_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let inventory_id: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let inventory_name: String = row
        .try_get("name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let previous_stock: Decimal = row
        .try_get("current_stock")
        .map_err(|error| ApiError::internal(meta, error))?;
    let new_stock = if request.adjustment_type == "add" {
        previous_stock + request.quantity
    } else if previous_stock < request.quantity {
        return Err(ApiError::insufficient_stock(meta));
    } else {
        previous_stock - request.quantity
    };
    sqlx::query(
        "UPDATE inventory SET current_stock = $1, updated_by = $2, updated_at = NOW() WHERE id = $3",
    )
    .bind(new_stock)
    .bind(auth.user_id)
    .bind(inventory_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        r#"
        INSERT INTO inventory_stock_adjustments
            (cafe_id, inventory_id, inventory_name, adjustment_type,
             adjusted_qty, previous_stock, new_stock, reason, kind, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(inventory_id)
    .bind(inventory_name)
    .bind(request.adjustment_type)
    .bind(request.quantity)
    .bind(previous_stock)
    .bind(new_stock)
    .bind(&request.reason)
    .bind(kind)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "inventory.adjusted",
        "inventory",
        Some(request.inventory_hash_id),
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
        "Inventory stock adjusted successfully.",
        serde_json::json!({
            "inventory_hash_id": request.inventory_hash_id,
            "previous_stock": previous_stock,
            "new_stock": new_stock
        }),
    ))
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ReorderRequest {
    inventory_hash_id: Uuid,
    quantity: Decimal,
    vendor_name: Option<String>,
    bill_number: Option<String>,
}

async fn create_reorder_request(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ReorderRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.quantity <= Decimal::ZERO {
        return Err(ApiError::validation(
            meta,
            "quantity must be greater than zero.",
            "quantity",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        "SELECT id, name, purchase_unit, cost_per_unit FROM inventory \
         WHERE hash_id = $1 AND cafe_id = $2 FOR UPDATE",
    )
    .bind(request.inventory_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let inventory_id: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let name: String = row
        .try_get("name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let purchase_unit: String = row
        .try_get("purchase_unit")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cost: Decimal = row
        .try_get("cost_per_unit")
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        r#"
        INSERT INTO purchase
            (cafe_id, inventory_id, name, purchase_unit, purchase_qty,
             purchase_price, vendor_name, bill_number, created_by, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(inventory_id)
    .bind(name)
    .bind(purchase_unit)
    .bind(request.quantity)
    .bind(cost)
    .bind(&request.vendor_name)
    .bind(&request.bill_number)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "inventory.reorder_created",
        "purchase",
        Some(request.inventory_hash_id),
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
        "Purchase/reorder record created successfully.",
        serde_json::json!({
            "inventory_hash_id": request.inventory_hash_id,
            "quantity": request.quantity
        }),
    ))
}

async fn reorder_suggestions(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT i.hash_id, i.name, i.purchase_unit, i.current_stock,
               COALESCE(t.reorder_level, 0) AS reorder_level
        FROM inventory i
        LEFT JOIN stock_thresholds t ON t.inventory_id = i.id AND t.cafe_id = i.cafe_id
        WHERE i.cafe_id = $1 AND i.is_enabled = TRUE
          AND i.current_stock <= COALESCE(t.reorder_level, 0)
        ORDER BY i.current_stock ASC, i.name ASC
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let suggestions = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "name": row.try_get::<String, _>("name")?,
                "purchase_unit": row.try_get::<String, _>("purchase_unit")?,
                "current_stock": row.try_get::<Decimal, _>("current_stock")?,
                "reorder_level": row.try_get::<Decimal, _>("reorder_level")?
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Reorder suggestions retrieved successfully.",
        suggestions,
    ))
}

fn map_inventory(
    row: &sqlx::postgres::PgRow,
    meta: RequestMeta,
) -> Result<InventoryData, ApiError> {
    Ok(InventoryData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        name: row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?,
        short_description: row
            .try_get("short_description")
            .map_err(|error| ApiError::internal(meta, error))?,
        purchase_unit: row
            .try_get("purchase_unit")
            .map_err(|error| ApiError::internal(meta, error))?,
        current_stock: row
            .try_get("current_stock")
            .map_err(|error| ApiError::internal(meta, error))?,
        cost_per_unit: row
            .try_get("cost_per_unit")
            .map_err(|error| ApiError::internal(meta, error))?,
        is_enabled: row
            .try_get("is_enabled")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

fn map_inventory_error(meta: RequestMeta, error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|database_error| database_error.code().as_deref() == Some("23505"))
    {
        ApiError::conflict(meta)
    } else {
        ApiError::internal(meta, error)
    }
}
