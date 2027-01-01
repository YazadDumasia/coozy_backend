use std::str::FromStr;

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
use sqlx::{Row, Transaction};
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

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct InventoryUpdateRequest {
    #[validate(length(min = 1, max = 200))]
    name: String,
    #[validate(length(max = 4000))]
    short_description: Option<String>,
    #[validate(length(min = 1, max = 50))]
    purchase_unit: String,
    cost_per_unit: Decimal,
    is_enabled: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ThresholdRequest {
    min_threshold: Decimal,
    reorder_quantity: Decimal,
    is_auto_reorder_enabled: Option<bool>,
    #[validate(length(max = 200))]
    preferred_supplier: Option<String>,
    preferred_unit_cost: Option<Decimal>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct AlertStatusRequest {
    status: String,
    #[validate(length(max = 1000))]
    remarks: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct PurchaseBillLineRequest {
    inventory_hash_id: Uuid,
    quantity: Decimal,
    rate: Decimal,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct PurchaseBillRequest {
    #[validate(length(min = 1, max = 200))]
    vendor_name: String,
    #[validate(length(max = 100))]
    bill_number: Option<String>,
    purchase_date: DateTime<Utc>,
    #[validate(length(min = 1, max = 200))]
    lines: Vec<PurchaseBillLineRequest>,
}

#[derive(Debug, Deserialize)]
struct AdjustmentQuery {
    inventory_hash_id: Option<Uuid>,
    kind: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct AlertQuery {
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InventoryListQuery {
    low_stock_only: Option<bool>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/inventory",
            get(list_inventory).post(create_inventory),
        )
        .route(
            "/api/v1/inventory/{inventory_id}",
            get(get_inventory)
                .put(update_inventory)
                .patch(update_inventory)
                .delete(delete_inventory),
        )
        .route("/api/v1/inventory/adjust", post(adjust_inventory))
        .route("/api/v1/inventory/adjustments", get(list_adjustments))
        .route("/api/v1/inventory/waste", post(record_waste))
        .route("/api/v1/inventory/shelf-count", post(record_shelf_count))
        .route("/api/v1/inventory/reorder", post(create_reorder_request))
        .route(
            "/api/v1/inventory/reorder-suggestions",
            get(reorder_suggestions),
        )
        .route("/api/v1/inventory/thresholds", get(list_thresholds))
        .route(
            "/api/v1/inventory/{inventory_id}/threshold",
            put(upsert_threshold),
        )
        .route("/api/v1/inventory/alerts", get(list_alerts))
        .route(
            "/api/v1/inventory/alerts/{alert_id}",
            patch(update_alert_status),
        )
        .route(
            "/api/v1/purchases/bills",
            get(list_purchase_bills).post(create_purchase_bill),
        )
        .route("/api/v1/purchases/bills/{bill_id}", get(get_purchase_bill))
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
    Query(query): Query<InventoryListQuery>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let low_stock_only = query.low_stock_only.unwrap_or(false);
    let rows = sqlx::query(
        r#"
        SELECT i.hash_id, i.name, i.short_description, i.purchase_unit,
               i.current_stock, i.cost_per_unit, i.is_enabled, i.created_at, i.updated_at
        FROM inventory i
        LEFT JOIN stock_thresholds t ON t.inventory_id = i.id AND t.cafe_id = i.cafe_id
        WHERE i.cafe_id = $1
          AND (
              NOT $2::boolean
              OR (i.is_enabled = TRUE AND i.current_stock <= COALESCE(t.min_threshold, 5))
          )
        ORDER BY i.name ASC
        "#,
    )
    .bind(auth.cafe_id)
    .bind(low_stock_only)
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
    sync_stock_alert_tx(&mut transaction, auth.cafe_id, inventory_id, meta).await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    state.trigger_outbox_relay();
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
    let total_cost = (cost * request.quantity).round_dp(2);
    sqlx::query(
        r#"
        INSERT INTO purchase
            (cafe_id, inventory_id, name, purchase_unit, purchase_qty,
             purchase_price, unit_cost, vendor_name, bill_number, created_by, updated_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(inventory_id)
    .bind(name)
    .bind(purchase_unit)
    .bind(request.quantity)
    .bind(total_cost)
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
        SELECT i.hash_id, i.name, i.purchase_unit, i.current_stock, i.cost_per_unit,
               COALESCE(t.min_threshold, 5) AS min_threshold,
               COALESCE(t.reorder_quantity, 20) AS reorder_quantity,
               COALESCE(t.is_auto_reorder_enabled, FALSE) AS is_auto_reorder_enabled,
               t.preferred_supplier,
               t.preferred_unit_cost
        FROM inventory i
        LEFT JOIN stock_thresholds t ON t.inventory_id = i.id AND t.cafe_id = i.cafe_id
        WHERE i.cafe_id = $1 AND i.is_enabled = TRUE
          AND i.current_stock <= COALESCE(t.min_threshold, 5)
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
            let min_threshold: Decimal = row.try_get("min_threshold")?;
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "name": row.try_get::<String, _>("name")?,
                "purchase_unit": row.try_get::<String, _>("purchase_unit")?,
                "current_stock": row.try_get::<Decimal, _>("current_stock")?,
                "cost_per_unit": row.try_get::<Decimal, _>("cost_per_unit")?,
                "min_threshold": min_threshold,
                "reorder_level": min_threshold,
                "reorder_quantity": row.try_get::<Decimal, _>("reorder_quantity")?,
                "is_auto_reorder_enabled": row.try_get::<bool, _>("is_auto_reorder_enabled")?,
                "preferred_supplier": row.try_get::<Option<String>, _>("preferred_supplier")?,
                "preferred_unit_cost": row.try_get::<Option<Decimal>, _>("preferred_unit_cost")?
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

pub(super) async fn sync_stock_alert_tx(
    transaction: &mut Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    inventory_id: i64,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let row = sqlx::query(
        r#"
        SELECT i.hash_id, i.name, i.purchase_unit, i.current_stock, i.is_enabled,
               COALESCE(t.min_threshold, 5) AS min_threshold
        FROM inventory i
        LEFT JOIN stock_thresholds t ON t.inventory_id = i.id AND t.cafe_id = i.cafe_id
        WHERE i.id = $1 AND i.cafe_id = $2
        "#,
    )
    .bind(inventory_id)
    .bind(cafe_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let Some(row) = row else {
        return Ok(());
    };
    let is_enabled: bool = row
        .try_get("is_enabled")
        .map_err(|error| ApiError::internal(meta, error))?;
    let current_stock: Decimal = row
        .try_get("current_stock")
        .map_err(|error| ApiError::internal(meta, error))?;
    let min_threshold: Decimal = row
        .try_get("min_threshold")
        .map_err(|error| ApiError::internal(meta, error))?;
    let name: String = row
        .try_get("name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let purchase_unit: String = row
        .try_get("purchase_unit")
        .map_err(|error| ApiError::internal(meta, error))?;
    let inv_hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;

    if !is_enabled || current_stock > min_threshold {
        sqlx::query(
            "UPDATE stock_alerts SET status = 'reordered', resolved_date = NOW(), current_stock = $1 \
             WHERE cafe_id = $2 AND inventory_id = $3 AND status = 'active'",
        )
        .bind(current_stock)
        .bind(cafe_id)
        .bind(inventory_id)
        .execute(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        return Ok(());
    }

    let half_threshold = min_threshold * Decimal::from_str("0.5").expect("0.5 is valid");
    let severity = if current_stock <= Decimal::ZERO {
        "out_of_stock"
    } else if current_stock <= half_threshold {
        "critical"
    } else {
        "warning"
    };

    sqlx::query(
        r#"
        INSERT INTO stock_alerts
            (cafe_id, inventory_id, inventory_name, current_stock, min_threshold, purchase_unit, severity, status)
        VALUES ($1, $2, $3, $4, $5, $6, $7, 'active')
        ON CONFLICT (cafe_id, inventory_id) WHERE status = 'active'
        DO UPDATE SET
            inventory_name = EXCLUDED.inventory_name,
            current_stock = EXCLUDED.current_stock,
            min_threshold = EXCLUDED.min_threshold,
            purchase_unit = EXCLUDED.purchase_unit,
            severity = EXCLUDED.severity
        "#,
    )
    .bind(cafe_id)
    .bind(inventory_id)
    .bind(&name)
    .bind(current_stock)
    .bind(min_threshold)
    .bind(&purchase_unit)
    .bind(severity)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    super::workers::enqueue_outbox_event(
        transaction,
        cafe_id,
        "inventory.stock_alert",
        inv_hash_id,
        serde_json::json!({
            "inventory_hash_id": inv_hash_id,
            "name": name,
            "current_stock": current_stock,
            "min_threshold": min_threshold,
            "severity": severity,
        }),
        meta,
    )
    .await?;

    Ok(())
}

async fn get_inventory(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(inventory_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let row = sqlx::query(
        r#"
        SELECT hash_id, name, short_description, purchase_unit,
               current_stock, cost_per_unit, is_enabled, created_at, updated_at
        FROM inventory
        WHERE hash_id = $1 AND cafe_id = $2
        "#,
    )
    .bind(inventory_id)
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let item = map_inventory(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Inventory item retrieved successfully.",
        item,
    ))
}

async fn update_inventory(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(inventory_id): Path<Uuid>,
    Json(request): Json<InventoryUpdateRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.cost_per_unit.is_sign_negative() {
        return Err(ApiError::validation(
            meta,
            "cost_per_unit must be zero or greater.",
            "cost_per_unit",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        UPDATE inventory
        SET name = $1,
            short_description = $2,
            purchase_unit = $3,
            cost_per_unit = $4,
            is_enabled = COALESCE($5, is_enabled),
            updated_by = $6,
            updated_at = NOW()
        WHERE hash_id = $7 AND cafe_id = $8
        RETURNING hash_id, name, short_description, purchase_unit,
                  current_stock, cost_per_unit, is_enabled, created_at, updated_at
        "#,
    )
    .bind(request.name.trim())
    .bind(&request.short_description)
    .bind(request.purchase_unit.trim())
    .bind(request.cost_per_unit)
    .bind(request.is_enabled)
    .bind(auth.user_id)
    .bind(inventory_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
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
    })?
    .ok_or_else(|| ApiError::not_found(meta))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "inventory.updated",
        "inventory",
        Some(inventory_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let item = map_inventory(&row, meta)?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Inventory item updated successfully.",
        item,
    ))
}

async fn delete_inventory(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(inventory_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let inv_row_id = sqlx::query_scalar::<_, i64>(
        "UPDATE inventory SET is_enabled = FALSE, updated_by = $1, updated_at = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND is_enabled = TRUE RETURNING id",
    )
    .bind(auth.user_id)
    .bind(inventory_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    sync_stock_alert_tx(&mut transaction, auth.cafe_id, inv_row_id, meta).await?;
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, 'inventory', $2) \
         ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(auth.cafe_id)
    .bind(inventory_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "inventory.disabled",
        "inventory",
        Some(inventory_id),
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
        "Inventory item disabled successfully.",
        Option::<()>::None,
    ))
}

async fn list_adjustments(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<AdjustmentQuery>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let kind_filter = query
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(kind) = kind_filter
        && !matches!(
            kind,
            "manual" | "waste" | "shelfCount" | "purchase" | "recipe"
        )
    {
        return Err(ApiError::validation(
            meta,
            "kind must be manual, waste, shelfCount, purchase, or recipe.",
            "kind",
        ));
    }
    let limit = query.limit.unwrap_or(200).clamp(1, 500);
    let rows = sqlx::query(
        r#"
        SELECT a.hash_id, i.hash_id AS inventory_hash_id, a.inventory_name,
               a.adjustment_type, a.adjusted_qty, a.previous_stock, a.new_stock,
               a.reason, a.kind, a.created_at
        FROM inventory_stock_adjustments a
        JOIN inventory i ON i.id = a.inventory_id
        WHERE a.cafe_id = $1
          AND ($2::uuid IS NULL OR i.hash_id = $2)
          AND ($3::text IS NULL OR a.kind = $3)
        ORDER BY a.created_at DESC, a.id DESC
        LIMIT $4
        "#,
    )
    .bind(auth.cafe_id)
    .bind(query.inventory_hash_id)
    .bind(kind_filter)
    .bind(limit)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let list = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "inventory_hash_id": row.try_get::<Uuid, _>("inventory_hash_id")?,
                "inventory_name": row.try_get::<Option<String>, _>("inventory_name")?,
                "adjustment_type": row.try_get::<String, _>("adjustment_type")?,
                "adjusted_qty": row.try_get::<Decimal, _>("adjusted_qty")?,
                "previous_stock": row.try_get::<Decimal, _>("previous_stock")?,
                "new_stock": row.try_get::<Decimal, _>("new_stock")?,
                "reason": row.try_get::<Option<String>, _>("reason")?,
                "kind": row.try_get::<String, _>("kind")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Inventory adjustments retrieved successfully.",
        list,
    ))
}

async fn list_thresholds(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT st.hash_id, i.hash_id AS inventory_hash_id, i.name AS inventory_name,
               i.current_stock, i.purchase_unit, st.min_threshold, st.reorder_quantity,
               st.is_auto_reorder_enabled, st.preferred_supplier, st.preferred_unit_cost,
               st.created_date, st.modified_date
        FROM stock_thresholds st
        JOIN inventory i ON i.id = st.inventory_id
        WHERE st.cafe_id = $1 AND i.cafe_id = $1
        ORDER BY i.name ASC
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
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "inventory_hash_id": row.try_get::<Uuid, _>("inventory_hash_id")?,
                "inventory_name": row.try_get::<String, _>("inventory_name")?,
                "current_stock": row.try_get::<Decimal, _>("current_stock")?,
                "purchase_unit": row.try_get::<String, _>("purchase_unit")?,
                "min_threshold": row.try_get::<Decimal, _>("min_threshold")?,
                "reorder_quantity": row.try_get::<Decimal, _>("reorder_quantity")?,
                "is_auto_reorder_enabled": row.try_get::<bool, _>("is_auto_reorder_enabled")?,
                "preferred_supplier": row.try_get::<Option<String>, _>("preferred_supplier")?,
                "preferred_unit_cost": row.try_get::<Option<Decimal>, _>("preferred_unit_cost")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_date")?,
                "updated_at": row.try_get::<DateTime<Utc>, _>("modified_date")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Stock thresholds retrieved successfully.",
        list,
    ))
}

async fn upsert_threshold(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(inventory_id): Path<Uuid>,
    Json(request): Json<ThresholdRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.min_threshold.is_sign_negative()
        || request.reorder_quantity <= Decimal::ZERO
        || request
            .preferred_unit_cost
            .is_some_and(|c| c.is_sign_negative())
    {
        return Err(ApiError::validation(
            meta,
            "Threshold values must be valid non-negative/positive numbers.",
            "min_threshold",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let inv_row_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM inventory WHERE hash_id = $1 AND cafe_id = $2 FOR UPDATE",
    )
    .bind(inventory_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;

    let threshold_hash = sqlx::query_scalar::<_, Uuid>(
        r#"
        INSERT INTO stock_thresholds
            (cafe_id, inventory_id, min_threshold, reorder_quantity,
             is_auto_reorder_enabled, preferred_supplier, preferred_unit_cost)
        VALUES ($1, $2, $3, $4, COALESCE($5, FALSE), $6, $7)
        ON CONFLICT (inventory_id)
        DO UPDATE SET
            min_threshold = EXCLUDED.min_threshold,
            reorder_quantity = EXCLUDED.reorder_quantity,
            is_auto_reorder_enabled = EXCLUDED.is_auto_reorder_enabled,
            preferred_supplier = EXCLUDED.preferred_supplier,
            preferred_unit_cost = EXCLUDED.preferred_unit_cost,
            modified_date = NOW()
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(inv_row_id)
    .bind(request.min_threshold)
    .bind(request.reorder_quantity)
    .bind(request.is_auto_reorder_enabled)
    .bind(&request.preferred_supplier)
    .bind(request.preferred_unit_cost)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sync_stock_alert_tx(&mut transaction, auth.cafe_id, inv_row_id, meta).await?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "inventory.threshold_updated",
        "stock_threshold",
        Some(threshold_hash),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    state.trigger_outbox_relay();
    Ok(success(
        meta,
        StatusCode::OK,
        "Stock threshold updated successfully.",
        serde_json::json!({
            "hash_id": threshold_hash,
            "inventory_hash_id": inventory_id,
            "min_threshold": request.min_threshold,
            "reorder_quantity": request.reorder_quantity,
        }),
    ))
}

async fn list_alerts(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<AlertQuery>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let status = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(s) = status
        && !matches!(s, "active" | "reordered" | "dismissed")
    {
        return Err(ApiError::validation(
            meta,
            "status must be active, reordered, or dismissed.",
            "status",
        ));
    }
    let rows = sqlx::query(
        r#"
        SELECT sa.hash_id, i.hash_id AS inventory_hash_id, sa.inventory_name,
               sa.current_stock, sa.min_threshold, sa.purchase_unit,
               sa.severity, sa.status, sa.created_date, sa.resolved_date, sa.remarks
        FROM stock_alerts sa
        JOIN inventory i ON i.id = sa.inventory_id
        WHERE sa.cafe_id = $1
          AND ($2::text IS NULL OR sa.status = $2)
        ORDER BY sa.created_date DESC, sa.id DESC
        LIMIT 200
        "#,
    )
    .bind(auth.cafe_id)
    .bind(status)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let alerts = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "inventory_hash_id": row.try_get::<Uuid, _>("inventory_hash_id")?,
                "inventory_name": row.try_get::<String, _>("inventory_name")?,
                "current_stock": row.try_get::<Decimal, _>("current_stock")?,
                "min_threshold": row.try_get::<Decimal, _>("min_threshold")?,
                "purchase_unit": row.try_get::<Option<String>, _>("purchase_unit")?,
                "severity": row.try_get::<String, _>("severity")?,
                "status": row.try_get::<String, _>("status")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_date")?,
                "resolved_at": row.try_get::<Option<DateTime<Utc>>, _>("resolved_date")?,
                "remarks": row.try_get::<Option<String>, _>("remarks")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Stock alerts retrieved successfully.",
        alerts,
    ))
}

async fn update_alert_status(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(alert_id): Path<Uuid>,
    Json(request): Json<AlertStatusRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if !matches!(
        request.status.as_str(),
        "active" | "reordered" | "dismissed"
    ) {
        return Err(ApiError::validation(
            meta,
            "status must be active, reordered, or dismissed.",
            "status",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let res = sqlx::query(
        r#"
        UPDATE stock_alerts
        SET status = $1,
            remarks = COALESCE($2, remarks),
            resolved_date = CASE WHEN $1 IN ('reordered', 'dismissed') THEN COALESCE(resolved_date, NOW()) ELSE NULL END
        WHERE hash_id = $3 AND cafe_id = $4
        "#,
    )
    .bind(&request.status)
    .bind(&request.remarks)
    .bind(alert_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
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
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "inventory.alert_updated",
        "stock_alert",
        Some(alert_id),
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
        "Stock alert updated successfully.",
        serde_json::json!({"hash_id": alert_id, "status": request.status}),
    ))
}

async fn list_purchase_bills(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT ph.hash_id, ph.vendor_name, ph.bill_number, ph.purchase_date,
               ph.total_amount, ph.created_at, COUNT(pl.id)::BIGINT AS line_count
        FROM purchase_headers ph
        LEFT JOIN purchase_lines pl ON pl.purchase_id = ph.id
        WHERE ph.cafe_id = $1
        GROUP BY ph.id
        ORDER BY ph.purchase_date DESC, ph.id DESC
        LIMIT 200
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let bills = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "vendor_name": row.try_get::<String, _>("vendor_name")?,
                "bill_number": row.try_get::<Option<String>, _>("bill_number")?,
                "purchase_date": row.try_get::<DateTime<Utc>, _>("purchase_date")?,
                "total_amount": row.try_get::<Decimal, _>("total_amount")?,
                "line_count": row.try_get::<i64, _>("line_count")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Purchase bills retrieved successfully.",
        bills,
    ))
}

async fn get_purchase_bill(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(bill_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let header = sqlx::query(
        "SELECT id, hash_id, vendor_name, bill_number, purchase_date, total_amount, created_at \
         FROM purchase_headers WHERE hash_id = $1 AND cafe_id = $2",
    )
    .bind(bill_id)
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let pid: i64 = header
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let lines = sqlx::query(
        r#"
        SELECT i.hash_id AS inventory_hash_id, i.name AS inventory_name, i.purchase_unit,
               pl.quantity, pl.rate, pl.total
        FROM purchase_lines pl
        JOIN inventory i ON i.id = pl.inventory_id
        WHERE pl.purchase_id = $1
        ORDER BY pl.id ASC
        "#,
    )
    .bind(pid)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mapped_lines = lines
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "inventory_hash_id": row.try_get::<Uuid, _>("inventory_hash_id")?,
                "inventory_name": row.try_get::<String, _>("inventory_name")?,
                "purchase_unit": row.try_get::<String, _>("purchase_unit")?,
                "quantity": row.try_get::<Decimal, _>("quantity")?,
                "rate": row.try_get::<Decimal, _>("rate")?,
                "total": row.try_get::<Decimal, _>("total")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Purchase bill retrieved successfully.",
        serde_json::json!({
            "hash_id": header.try_get::<Uuid, _>("hash_id").map_err(|e| ApiError::internal(meta, e))?,
            "vendor_name": header.try_get::<String, _>("vendor_name").map_err(|e| ApiError::internal(meta, e))?,
            "bill_number": header.try_get::<Option<String>, _>("bill_number").map_err(|e| ApiError::internal(meta, e))?,
            "purchase_date": header.try_get::<DateTime<Utc>, _>("purchase_date").map_err(|e| ApiError::internal(meta, e))?,
            "total_amount": header.try_get::<Decimal, _>("total_amount").map_err(|e| ApiError::internal(meta, e))?,
            "created_at": header.try_get::<DateTime<Utc>, _>("created_at").map_err(|e| ApiError::internal(meta, e))?,
            "lines": mapped_lines,
        }),
    ))
}

async fn create_purchase_bill(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<PurchaseBillRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.lines.is_empty() {
        return Err(ApiError::validation(
            meta,
            "At least one purchase line is required.",
            "lines",
        ));
    }
    for line in &request.lines {
        if line.quantity <= Decimal::ZERO || line.rate.is_sign_negative() {
            return Err(ApiError::validation(
                meta,
                "Each line requires positive quantity and non-negative rate.",
                "lines",
            ));
        }
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let mut sorted_indices: Vec<usize> = (0..request.lines.len()).collect();
    sorted_indices.sort_by_key(|&i| request.lines[i].inventory_hash_id);

    struct ComputedPurchaseLine {
        inventory_id: i64,
        quantity: Decimal,
        rate: Decimal,
        total: Decimal,
    }

    let mut total_amount = Decimal::ZERO;
    let mut computed_lines: Vec<ComputedPurchaseLine> = Vec::with_capacity(request.lines.len());
    for idx in sorted_indices {
        let line = &request.lines[idx];
        let inv = sqlx::query(
            "SELECT id, name, purchase_unit, current_stock, cost_per_unit \
             FROM inventory WHERE hash_id = $1 AND cafe_id = $2 AND is_enabled = TRUE FOR UPDATE",
        )
        .bind(line.inventory_hash_id)
        .bind(auth.cafe_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::validation(meta, "inventory_hash_id is not valid.", "lines"))?;
        let inv_id: i64 = inv
            .try_get("id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let inv_name: String = inv
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?;
        let unit: String = inv
            .try_get("purchase_unit")
            .map_err(|error| ApiError::internal(meta, error))?;
        let prev_stock: Decimal = inv
            .try_get("current_stock")
            .map_err(|error| ApiError::internal(meta, error))?;
        let prev_cost: Decimal = inv
            .try_get("cost_per_unit")
            .map_err(|error| ApiError::internal(meta, error))?;
        let (line_total, unit_cost, weighted_cost) = compute_purchase_costs(
            line.quantity,
            Decimal::ZERO,
            Some(line.rate),
            prev_stock,
            prev_cost,
        );
        let new_stock = prev_stock + line.quantity;
        sqlx::query(
            "UPDATE inventory SET current_stock = $1, cost_per_unit = $2, updated_by = $3, updated_at = NOW() WHERE id = $4",
        )
        .bind(new_stock)
        .bind(weighted_cost)
        .bind(auth.user_id)
        .bind(inv_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        sqlx::query(
            r#"
            INSERT INTO inventory_stock_adjustments
                (cafe_id, inventory_id, inventory_name, adjustment_type,
                 adjusted_qty, previous_stock, new_stock, reason, kind, created_by)
            VALUES ($1, $2, $3, 'add', $4, $5, $6, 'Purchase bill received', 'purchase', $7)
            "#,
        )
        .bind(auth.cafe_id)
        .bind(inv_id)
        .bind(&inv_name)
        .bind(line.quantity)
        .bind(prev_stock)
        .bind(new_stock)
        .bind(auth.user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        sqlx::query(
            r#"
            INSERT INTO purchase
                (cafe_id, inventory_id, name, purchase_unit, purchase_qty,
                 purchase_price, unit_cost, vendor_name, bill_number, purchase_date_time,
                 created_by, updated_by)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11)
            "#,
        )
        .bind(auth.cafe_id)
        .bind(inv_id)
        .bind(&inv_name)
        .bind(&unit)
        .bind(line.quantity)
        .bind(line_total)
        .bind(unit_cost)
        .bind(request.vendor_name.trim())
        .bind(&request.bill_number)
        .bind(request.purchase_date)
        .bind(auth.user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        sync_stock_alert_tx(&mut transaction, auth.cafe_id, inv_id, meta).await?;
        total_amount += line_total;
        computed_lines.push(ComputedPurchaseLine {
            inventory_id: inv_id,
            quantity: line.quantity,
            rate: unit_cost,
            total: line_total,
        });
    }

    let header = sqlx::query(
        r#"
        INSERT INTO purchase_headers
            (cafe_id, vendor_name, bill_number, purchase_date, total_amount, created_by)
        VALUES ($1, $2, $3, $4, $5, $6)
        RETURNING id, hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(request.vendor_name.trim())
    .bind(&request.bill_number)
    .bind(request.purchase_date)
    .bind(total_amount)
    .bind(auth.user_id)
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
    let header_id: i64 = header
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let bill_hash_id: Uuid = header
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;

    for computed in computed_lines {
        sqlx::query(
            "INSERT INTO purchase_lines (purchase_id, inventory_id, quantity, rate, total) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(header_id)
        .bind(computed.inventory_id)
        .bind(computed.quantity)
        .bind(computed.rate)
        .bind(computed.total)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "purchase.bill_created",
        "purchase_header",
        Some(bill_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    state.trigger_outbox_relay();
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Purchase bill recorded successfully.",
        serde_json::json!({
            "hash_id": bill_hash_id,
            "total_amount": total_amount,
        }),
    ))
}

pub(super) fn compute_purchase_costs(
    quantity: Decimal,
    purchase_price: Decimal,
    explicit_unit_cost: Option<Decimal>,
    previous_stock: Decimal,
    previous_cost_per_unit: Decimal,
) -> (Decimal, Decimal, Decimal) {
    let total_cost = if purchase_price == Decimal::ZERO {
        explicit_unit_cost
            .map(|cost| (cost * quantity).round_dp(2))
            .unwrap_or(Decimal::ZERO)
    } else {
        purchase_price.round_dp(2)
    };
    let unit_cost = explicit_unit_cost
        .map(|cost| cost.round_dp(2))
        .unwrap_or_else(|| (total_cost / quantity).round_dp(2));
    let new_stock = previous_stock + quantity;
    let new_cost_per_unit = if previous_stock > Decimal::ZERO
        && previous_cost_per_unit > Decimal::ZERO
        && new_stock > Decimal::ZERO
    {
        (((previous_stock * previous_cost_per_unit) + total_cost) / new_stock).round_dp(2)
    } else {
        unit_cost
    };
    (total_cost, unit_cost, new_cost_per_unit)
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

#[cfg(test)]
mod tests {
    use axum::{body::Body, extract::Extension, http::Request, routing::get};
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::{AppState, AuthContext, InventoryListQuery, list_inventory};
    use crate::{config::RateLimitConfig, error::RequestMeta, security::TokenService};

    #[tokio::test]
    async fn list_inventory_validates_low_stock_only_query_param() {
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
            .route("/api/v1/inventory", get(list_inventory))
            .with_state(state)
            .layer(Extension(AuthContext::for_test(
                1,
                &["manager"],
                &["inventory:read"],
            )))
            .layer(Extension(RequestMeta {
                transaction_id: Uuid::new_v4(),
            }));

        let bad = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/inventory?low_stock_only=maybe")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad.status(), axum::http::StatusCode::BAD_REQUEST);

        let parsed: InventoryListQuery =
            serde_json::from_value(serde_json::json!({ "low_stock_only": true }))
                .expect("low_stock_only query param should deserialize");
        assert_eq!(parsed.low_stock_only, Some(true));
    }
}
