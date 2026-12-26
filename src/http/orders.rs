use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware,
    response::Response,
    routing::{get, patch, post},
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;
use validator::Validate;

use super::{
    AppState,
    auth::{AuthContext, authenticate, insert_audit_event, validate_payload},
    cache, notifications, success,
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct OrderItemRequest {
    menu_item_hash_id: Uuid,
    variation_hash_id: Option<Uuid>,
    #[validate(range(min = 1, max = 100))]
    quantity: i32,
    #[validate(length(max = 4000))]
    remarks: Option<String>,
    is_parcel: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct CreateOrderRequest {
    #[serde(skip)]
    client_hash_id: Option<Uuid>,
    table_hash_id: Option<Uuid>,
    #[validate(length(max = 100))]
    table_name: Option<String>,
    customer_hash_id: Option<Uuid>,
    #[validate(length(max = 150))]
    customer_name: Option<String>,
    #[validate(length(max = 30))]
    phone_number: Option<String>,
    #[validate(length(max = 10))]
    iso_code: Option<String>,
    reservation_hash_id: Option<Uuid>,
    order_type: Option<String>,
    #[validate(length(min = 1, max = 500))]
    items: Vec<OrderItemRequest>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfflineOrderPayload {
    hash_id: Uuid,
    idempotency_key: Uuid,
    table_hash_id: Option<Uuid>,
    table_name: Option<String>,
    customer_hash_id: Option<Uuid>,
    customer_name: Option<String>,
    phone_number: Option<String>,
    iso_code: Option<String>,
    reservation_hash_id: Option<Uuid>,
    order_type: Option<String>,
    items: Vec<OfflineOrderItemPayload>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfflineOrderDeletion {
    hash_id: Uuid,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfflineOrderUpdate {
    hash_id: Uuid,
    idempotency_key: Uuid,
    table_hash_id: Option<Uuid>,
    #[validate(length(max = 100))]
    table_name: Option<String>,
    customer_hash_id: Option<Uuid>,
    #[validate(length(max = 150))]
    customer_name: Option<String>,
    #[validate(length(max = 30))]
    phone_number: Option<String>,
    #[validate(length(max = 10))]
    iso_code: Option<String>,
    reservation_hash_id: Option<Uuid>,
    order_type: Option<String>,
    #[validate(length(min = 1, max = 500))]
    #[validate(nested)]
    items: Vec<OfflineOrderItemPayload>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfflineOrderItemPayload {
    menu_item_hash_id: Uuid,
    variation_hash_id: Option<Uuid>,
    #[validate(range(min = 1, max = 100))]
    quantity: i32,
    #[validate(length(max = 4000))]
    remarks: Option<String>,
    is_parcel: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct AddOrderItemRequest {
    menu_item_hash_id: Uuid,
    variation_hash_id: Option<Uuid>,
    #[validate(range(min = 1, max = 100))]
    quantity: i32,
    #[validate(length(max = 4000))]
    remarks: Option<String>,
    is_parcel: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct KitchenStatusRequest {
    status: String,
}

#[derive(Debug, Serialize)]
struct OrderData {
    hash_id: Uuid,
    table_hash_id: Option<Uuid>,
    table_name: Option<String>,
    customer_hash_id: Option<Uuid>,
    customer_name: Option<String>,
    order_type: String,
    status: String,
    subtotal_amount: Decimal,
    discount_amount: Decimal,
    tax_amount: Decimal,
    other_charges_amount: Decimal,
    grand_total: Decimal,
    placed_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

struct PricedItem {
    item_id: i64,
    variation_id: Option<i64>,
    item_name: String,
    selling_price: Decimal,
    cost_price: Decimal,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/orders", get(list_orders).post(create_order))
        .route("/api/v1/orders/{order_id}/items", post(add_order_item))
        .route(
            "/api/v1/kitchen/items/{item_id}/status",
            patch(update_kitchen_status),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_read(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("orders:read")
        || auth.has_permission("orders:write")
        || auth.has_permission("kitchen:read")
    {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_write(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("orders:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn list_orders(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT o.hash_id, t.hash_id AS table_hash_id, o.table_name_text,
               c.hash_id AS customer_hash_id, o.customer_name,
               o.order_type, o.status, o.subtotal_amount, o.discount_amount,
               o.tax_amount, o.other_charges_amount, o.grand_total,
               o.placed_at, o.created_at
        FROM orders o
        LEFT JOIN table_info t ON t.id = o.table_info_id
        LEFT JOIN customers c ON c.id = o.customer_id
        WHERE o.cafe_id = $1 AND o.is_deleted = FALSE
        ORDER BY o.created_at DESC
        LIMIT 500
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let orders = rows
        .iter()
        .map(|row| map_order(row, meta))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Orders retrieved successfully.",
        orders,
    ))
}

async fn create_order(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreateOrderRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let order_type = request.order_type.as_deref().unwrap_or("dine_in");
    if !matches!(order_type, "dine_in" | "takeaway" | "delivery") {
        return Err(ApiError::validation(
            meta,
            "order_type must be dine_in, takeaway, or delivery.",
            "order_type",
        ));
    }
    if request.items.is_empty() {
        return Err(ApiError::validation(
            meta,
            "At least one order item is required.",
            "items",
        ));
    }
    let idempotency_key = parse_idempotency_key(&headers, meta)?;
    let request_hash = Sha256::digest(
        serde_json::to_vec(&request).map_err(|error| ApiError::internal(meta, error))?,
    )
    .to_vec();
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(key) = idempotency_key {
        if let Some(record) = lookup_idempotency(&mut transaction, auth.cafe_id, key, meta).await? {
            if record.request_hash != request_hash {
                return Err(ApiError::conflict(meta));
            }
            if record.state == "completed" {
                let order_hash_id = record
                    .response_body
                    .and_then(|body| {
                        body.get("hash_id")
                            .and_then(|value| value.as_str())
                            .map(str::to_owned)
                    })
                    .and_then(|value| Uuid::parse_str(&value).ok())
                    .ok_or_else(|| ApiError::internal(meta, "missing idempotent order result"))?;
                transaction
                    .commit()
                    .await
                    .map_err(|error| ApiError::internal(meta, error))?;
                let order = fetch_order(&state.pool, auth.cafe_id, order_hash_id, meta).await?;
                return Ok(success(
                    meta,
                    StatusCode::CREATED,
                    "Order created successfully.",
                    order,
                ));
            }
            return Err(ApiError::conflict(meta));
        }
        insert_idempotency(
            &mut transaction,
            auth.cafe_id,
            key,
            "order.create",
            &request_hash,
            meta,
        )
        .await?;
    }

    let table_id = resolve_optional_id(
        &mut transaction,
        auth.cafe_id,
        "table_info",
        request.table_hash_id,
        "table_hash_id",
        meta,
    )
    .await?;
    let customer_id = resolve_optional_id(
        &mut transaction,
        auth.cafe_id,
        "customers",
        request.customer_hash_id,
        "customer_hash_id",
        meta,
    )
    .await?;
    let reservation_id = resolve_optional_id(
        &mut transaction,
        auth.cafe_id,
        "reservations",
        request.reservation_hash_id,
        "reservation_hash_id",
        meta,
    )
    .await?;
    let mut subtotal = Decimal::ZERO;
    let mut priced_items = Vec::with_capacity(request.items.len());
    for item in &request.items {
        let priced = lock_and_price_item(
            &mut transaction,
            auth.cafe_id,
            item.menu_item_hash_id,
            item.variation_hash_id,
            item.quantity,
            meta,
        )
        .await?;
        subtotal += priced.selling_price * Decimal::from(item.quantity);
        priced_items.push(priced);
    }
    let order_row = sqlx::query(
        r#"
        INSERT INTO orders
            (cafe_id, hash_id, table_info_id, table_name_text, customer_id, customer_name,
             phone_number, iso_code, reservation_id, order_type, status,
             subtotal_amount, discount_amount, tax_amount, other_charges_amount,
             grand_total, placed_at, created_by, updated_by)
        VALUES ($1, COALESCE($2, gen_random_uuid()), $3, $4, $5, $6, $7, $8, $9, $10, 'placed',
                $11, 0, 0, 0, $11, NOW(), $12, $12)
        RETURNING id, hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(request.client_hash_id)
    .bind(table_id)
    .bind(&request.table_name)
    .bind(customer_id)
    .bind(&request.customer_name)
    .bind(&request.phone_number)
    .bind(&request.iso_code)
    .bind(reservation_id)
    .bind(order_type)
    .bind(subtotal)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let order_row_id: i64 = order_row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let order_hash_id: Uuid = order_row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    for (item, priced) in request.items.iter().zip(priced_items) {
        sqlx::query(
            r#"
            INSERT INTO order_items
                (cafe_id, order_id, item_id, menu_item_id, selected_variation_id,
                 item_name, quantity, selling_price, cost_price, status,
                 is_menu_item, remarks, is_parcel, placed_at, created_by, updated_by)
            VALUES ($1, $2, $3, $3, $4, $5, $6, $7, $8, 'pending',
                    TRUE, $9, $10, NOW(), $11, $11)
            "#,
        )
        .bind(auth.cafe_id)
        .bind(order_row_id)
        .bind(priced.item_id)
        .bind(priced.variation_id)
        .bind(&priced.item_name)
        .bind(item.quantity)
        .bind(priced.selling_price)
        .bind(priced.cost_price)
        .bind(&item.remarks)
        .bind(item.is_parcel.unwrap_or(false))
        .bind(auth.user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "order.created",
        "order",
        Some(order_hash_id),
        meta,
    )
    .await?;
    notifications::notify_order_created(&mut transaction, auth.cafe_id, order_hash_id, meta)
        .await?;
    if let Some(key) = idempotency_key {
        complete_idempotency(
            &mut transaction,
            auth.cafe_id,
            key,
            StatusCode::CREATED.as_u16(),
            &serde_json::json!({"hash_id": order_hash_id}),
            meta,
        )
        .await?;
    }
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    let order = fetch_order(&state.pool, auth.cafe_id, order_hash_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Order created successfully.",
        order,
    ))
}

pub(super) async fn apply_offline_order(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    operation: &str,
    payload: serde_json::Value,
) -> Result<Uuid, ApiError> {
    if operation == "DELETE" {
        let deletion: OfflineOrderDeletion = serde_json::from_value(payload).map_err(|_| {
            ApiError::validation(meta, "Offline order payload is invalid.", "orders")
        })?;
        return delete_offline_order(state, meta, auth, deletion.hash_id).await;
    }
    if operation == "UPDATE" {
        let update: OfflineOrderUpdate = serde_json::from_value(payload).map_err(|_| {
            ApiError::validation(meta, "Offline order update payload is invalid.", "orders")
        })?;
        return update_offline_order(state, meta, auth, update).await;
    }
    if operation != "CREATE" {
        return Err(ApiError::conflict(meta));
    }
    let order: OfflineOrderPayload = serde_json::from_value(payload)
        .map_err(|_| ApiError::validation(meta, "Offline order payload is invalid.", "orders"))?;
    let order_hash_id = order.hash_id;
    let idempotency_key = HeaderValue::from_str(&order.idempotency_key.to_string())
        .map_err(|error| ApiError::internal(meta, error))?;
    let mut headers = HeaderMap::new();
    headers.insert("x-idempotency-key", idempotency_key);

    let request = CreateOrderRequest {
        client_hash_id: Some(order.hash_id),
        table_hash_id: order.table_hash_id,
        table_name: order.table_name,
        customer_hash_id: order.customer_hash_id,
        customer_name: order.customer_name,
        phone_number: order.phone_number,
        iso_code: order.iso_code,
        reservation_hash_id: order.reservation_hash_id,
        order_type: order.order_type,
        items: order
            .items
            .into_iter()
            .map(|item| OrderItemRequest {
                menu_item_hash_id: item.menu_item_hash_id,
                variation_hash_id: item.variation_hash_id,
                quantity: item.quantity,
                remarks: item.remarks,
                is_parcel: item.is_parcel,
            })
            .collect(),
    };
    create_order(
        State(state),
        headers,
        Extension(meta),
        Extension(auth),
        Json(request),
    )
    .await?;
    Ok(order_hash_id)
}

async fn update_offline_order(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    update: OfflineOrderUpdate,
) -> Result<Uuid, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&update, meta)?;
    if update.items.is_empty() || update.items.len() > 500 {
        return Err(ApiError::validation(
            meta,
            "An updated order must contain between 1 and 500 items.",
            "items",
        ));
    }
    let order_type = update.order_type.as_deref().unwrap_or("dine_in");
    if !matches!(order_type, "dine_in" | "takeaway" | "delivery") {
        return Err(ApiError::validation(
            meta,
            "order_type must be dine_in, takeaway, or delivery.",
            "order_type",
        ));
    }
    let request_hash = Sha256::digest(
        serde_json::to_vec(&update).map_err(|error| ApiError::internal(meta, error))?,
    )
    .to_vec();
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(record) =
        lookup_idempotency(&mut transaction, auth.cafe_id, update.idempotency_key, meta).await?
    {
        if record.request_hash != request_hash {
            return Err(ApiError::conflict(meta));
        }
        if record.state == "completed" {
            transaction
                .commit()
                .await
                .map_err(|error| ApiError::internal(meta, error))?;
            return Ok(update.hash_id);
        }
        return Err(ApiError::conflict(meta));
    }
    insert_idempotency(
        &mut transaction,
        auth.cafe_id,
        update.idempotency_key,
        "order.update",
        &request_hash,
        meta,
    )
    .await?;

    let order = sqlx::query(
        r#"
        SELECT id, status
        FROM orders
        WHERE cafe_id = $1 AND hash_id = $2 AND is_deleted = FALSE
        FOR UPDATE
        "#,
    )
    .bind(auth.cafe_id)
    .bind(update.hash_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let Some(order) = order else {
        return Err(ApiError::not_found(meta));
    };
    let order_id: i64 = order
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let status: String = order
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    if matches!(status.as_str(), "completed" | "cancelled") {
        return Err(ApiError::conflict(meta));
    }
    let has_invoice = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM invoices WHERE cafe_id = $1 AND order_id = $2 AND is_deleted = FALSE)",
    )
    .bind(auth.cafe_id)
    .bind(order_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if has_invoice {
        return Err(ApiError::conflict(meta));
    }
    let table_id = resolve_optional_id(
        &mut transaction,
        auth.cafe_id,
        "table_info",
        update.table_hash_id,
        "table_hash_id",
        meta,
    )
    .await?;
    let customer_id = resolve_optional_id(
        &mut transaction,
        auth.cafe_id,
        "customers",
        update.customer_hash_id,
        "customer_hash_id",
        meta,
    )
    .await?;
    let reservation_id = resolve_optional_id(
        &mut transaction,
        auth.cafe_id,
        "reservations",
        update.reservation_hash_id,
        "reservation_hash_id",
        meta,
    )
    .await?;
    restore_order_items_stock(&mut transaction, auth.cafe_id, order_id, true, meta).await?;
    let mut subtotal = Decimal::ZERO;
    let mut priced_items = Vec::with_capacity(update.items.len());
    for item in &update.items {
        if item.quantity < 1 || item.quantity > 100 {
            return Err(ApiError::validation(
                meta,
                "Order item quantity must be between 1 and 100.",
                "quantity",
            ));
        }
        let priced = lock_and_price_item(
            &mut transaction,
            auth.cafe_id,
            item.menu_item_hash_id,
            item.variation_hash_id,
            item.quantity,
            meta,
        )
        .await?;
        subtotal += priced.selling_price * Decimal::from(item.quantity);
        priced_items.push(priced);
    }
    sqlx::query(
        r#"
        UPDATE orders
        SET table_info_id = $1, table_name_text = $2, customer_id = $3,
            customer_name = $4, phone_number = $5, iso_code = $6,
            reservation_id = $7, order_type = $8, subtotal_amount = $9,
            grand_total = $9, updated_by = $10, updated_at = NOW()
        WHERE cafe_id = $11 AND id = $12
        "#,
    )
    .bind(table_id)
    .bind(&update.table_name)
    .bind(customer_id)
    .bind(&update.customer_name)
    .bind(&update.phone_number)
    .bind(&update.iso_code)
    .bind(reservation_id)
    .bind(order_type)
    .bind(subtotal)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .bind(order_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query("DELETE FROM order_items WHERE cafe_id = $1 AND order_id = $2")
        .bind(auth.cafe_id)
        .bind(order_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    for (item, priced) in update.items.iter().zip(priced_items) {
        sqlx::query(
            r#"
            INSERT INTO order_items
                (cafe_id, order_id, item_id, menu_item_id, selected_variation_id,
                 item_name, quantity, selling_price, cost_price, status,
                 is_menu_item, remarks, is_parcel, placed_at, created_by, updated_by)
            VALUES ($1, $2, $3, $3, $4, $5, $6, $7, $8, 'pending',
                    TRUE, $9, $10, NOW(), $11, $11)
            "#,
        )
        .bind(auth.cafe_id)
        .bind(order_id)
        .bind(priced.item_id)
        .bind(priced.variation_id)
        .bind(&priced.item_name)
        .bind(item.quantity)
        .bind(priced.selling_price)
        .bind(priced.cost_price)
        .bind(&item.remarks)
        .bind(item.is_parcel.unwrap_or(false))
        .bind(auth.user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "order.offline_updated",
        "order",
        Some(update.hash_id),
        meta,
    )
    .await?;
    complete_idempotency(
        &mut transaction,
        auth.cafe_id,
        update.idempotency_key,
        StatusCode::OK.as_u16(),
        &serde_json::json!({"hash_id": update.hash_id}),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    Ok(update.hash_id)
}

async fn delete_offline_order(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    hash_id: Uuid,
) -> Result<Uuid, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let order_row = sqlx::query(
        "SELECT id, is_deleted FROM orders WHERE cafe_id = $1 AND hash_id = $2 FOR UPDATE",
    )
    .bind(auth.cafe_id)
    .bind(hash_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let Some(order_row) = order_row else {
        transaction
            .commit()
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        return Ok(hash_id);
    };
    let order_id: i64 = order_row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let is_deleted: bool = order_row
        .try_get("is_deleted")
        .map_err(|error| ApiError::internal(meta, error))?;
    if is_deleted {
        transaction
            .commit()
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        return Ok(hash_id);
    }
    let has_invoice = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM invoices WHERE cafe_id = $1 AND order_id = $2 AND is_deleted = FALSE)",
    )
    .bind(auth.cafe_id)
    .bind(order_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if has_invoice {
        return Err(ApiError::conflict(meta));
    }
    restore_order_items_stock(&mut transaction, auth.cafe_id, order_id, false, meta).await?;
    sqlx::query(
        "UPDATE orders SET is_deleted = TRUE, updated_by = $1, updated_at = NOW() \
         WHERE cafe_id = $2 AND id = $3",
    )
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .bind(order_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, 'orders', $2) ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(auth.cafe_id)
    .bind(hash_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "order.offline_deleted",
        "order",
        Some(hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    Ok(hash_id)
}

async fn restore_order_items_stock(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    order_id: i64,
    reject_active_kitchen: bool,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT item_id, selected_variation_id, quantity, status
        FROM order_items
        WHERE cafe_id = $1 AND order_id = $2
        ORDER BY id ASC
        "#,
    )
    .bind(cafe_id)
    .bind(order_id)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    for row in rows {
        let status: String = row
            .try_get("status")
            .map_err(|error| ApiError::internal(meta, error))?;
        if reject_active_kitchen && matches!(status.as_str(), "preparing" | "ready" | "served") {
            return Err(ApiError::conflict(meta));
        }
        let item_id: Option<i64> = row
            .try_get("item_id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let variation_id: Option<i64> = row
            .try_get("selected_variation_id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let quantity: i32 = row
            .try_get("quantity")
            .map_err(|error| ApiError::internal(meta, error))?;
        if quantity <= 0 {
            continue;
        }
        let restore_qty = Decimal::from(quantity);
        if let Some(var_id) = variation_id {
            sqlx::query(
                "UPDATE menu_item_variations SET stock_quantity = stock_quantity + $1 \
                 WHERE cafe_id = $2 AND id = $3",
            )
            .bind(restore_qty)
            .bind(cafe_id)
            .bind(var_id)
            .execute(&mut **transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        } else if let Some(menu_id) = item_id {
            sqlx::query(
                "UPDATE menu_items SET stock_quantity = stock_quantity + $1 \
                 WHERE cafe_id = $2 AND id = $3",
            )
            .bind(restore_qty)
            .bind(cafe_id)
            .bind(menu_id)
            .execute(&mut **transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
    }
    Ok(())
}

async fn add_order_item(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(order_id): Path<Uuid>,
    Json(request): Json<AddOrderItemRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let order = sqlx::query(
        "SELECT id, status FROM orders \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(order_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let status: String = order
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    if matches!(status.as_str(), "completed" | "cancelled") {
        return Err(ApiError::conflict(meta));
    }
    let order_row_id: i64 = order
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let priced = lock_and_price_item(
        &mut transaction,
        auth.cafe_id,
        request.menu_item_hash_id,
        request.variation_hash_id,
        request.quantity,
        meta,
    )
    .await?;
    sqlx::query(
        r#"
        INSERT INTO order_items
            (cafe_id, order_id, item_id, menu_item_id, selected_variation_id,
             item_name, quantity, selling_price, cost_price, status,
             is_menu_item, remarks, is_parcel, placed_at, created_by, updated_by)
        VALUES ($1, $2, $3, $3, $4, $5, $6, $7, $8, 'pending',
                TRUE, $9, $10, NOW(), $11, $11)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(order_row_id)
    .bind(priced.item_id)
    .bind(priced.variation_id)
    .bind(&priced.item_name)
    .bind(request.quantity)
    .bind(priced.selling_price)
    .bind(priced.cost_price)
    .bind(&request.remarks)
    .bind(request.is_parcel.unwrap_or(false))
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        r#"
        UPDATE orders
        SET subtotal_amount = subtotal_amount + $1,
            grand_total = grand_total + $1,
            updated_by = $2,
            updated_at = NOW()
        WHERE id = $3
        "#,
    )
    .bind(priced.selling_price * Decimal::from(request.quantity))
    .bind(auth.user_id)
    .bind(order_row_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "order.item_added",
        "order",
        Some(order_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    let order = fetch_order(&state.pool, auth.cafe_id, order_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Order item added successfully.",
        order,
    ))
}

async fn update_kitchen_status(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<i64>,
    Json(request): Json<KitchenStatusRequest>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("kitchen:write") && !auth.has_permission("orders:write") {
        return Err(ApiError::forbidden(meta));
    }
    validate_payload(&request, meta)?;
    if !matches!(
        request.status.as_str(),
        "pending" | "preparing" | "ready" | "served" | "cancelled"
    ) {
        return Err(ApiError::validation(
            meta,
            "status is not a valid kitchen item state.",
            "status",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        SELECT oi.id
        FROM order_items oi
        JOIN orders o ON o.id = oi.order_id
        WHERE oi.id = $1 AND oi.cafe_id = $2 AND o.cafe_id = $2
        FOR UPDATE OF oi
        "#,
    )
    .bind(item_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let row_id: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let mut statement =
        String::from("UPDATE order_items SET status = $1, updated_by = $2, updated_at = NOW()");
    let timestamp_column = match request.status.as_str() {
        "preparing" => Some("preparation_started_at"),
        "ready" => Some("ready_at"),
        "served" => Some("served_at"),
        _ => None,
    };
    if let Some(column) = timestamp_column {
        statement.push_str(", ");
        statement.push_str(column);
        statement.push_str(" = NOW()");
    }
    statement.push_str(" WHERE id = $3");
    sqlx::query(&statement)
        .bind(&request.status)
        .bind(auth.user_id)
        .bind(row_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "kitchen.item_status_updated",
        "order_item",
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
        "Kitchen item status updated successfully.",
        Option::<()>::None,
    ))
}

async fn fetch_order(
    pool: &sqlx::PgPool,
    cafe_id: i64,
    order_id: Uuid,
    meta: RequestMeta,
) -> Result<OrderData, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT o.hash_id, t.hash_id AS table_hash_id, o.table_name_text,
               c.hash_id AS customer_hash_id, o.customer_name,
               o.order_type, o.status, o.subtotal_amount, o.discount_amount,
               o.tax_amount, o.other_charges_amount, o.grand_total,
               o.placed_at, o.created_at
        FROM orders o
        LEFT JOIN table_info t ON t.id = o.table_info_id
        LEFT JOIN customers c ON c.id = o.customer_id
        WHERE o.hash_id = $1 AND o.cafe_id = $2 AND o.is_deleted = FALSE
        "#,
    )
    .bind(order_id)
    .bind(cafe_id)
    .fetch_one(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    map_order(&row, meta)
}

fn map_order(row: &sqlx::postgres::PgRow, meta: RequestMeta) -> Result<OrderData, ApiError> {
    Ok(OrderData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        table_hash_id: row
            .try_get("table_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        table_name: row
            .try_get("table_name_text")
            .map_err(|error| ApiError::internal(meta, error))?,
        customer_hash_id: row
            .try_get("customer_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        customer_name: row
            .try_get("customer_name")
            .map_err(|error| ApiError::internal(meta, error))?,
        order_type: row
            .try_get("order_type")
            .map_err(|error| ApiError::internal(meta, error))?,
        status: row
            .try_get("status")
            .map_err(|error| ApiError::internal(meta, error))?,
        subtotal_amount: row
            .try_get("subtotal_amount")
            .map_err(|error| ApiError::internal(meta, error))?,
        discount_amount: row
            .try_get("discount_amount")
            .map_err(|error| ApiError::internal(meta, error))?,
        tax_amount: row
            .try_get("tax_amount")
            .map_err(|error| ApiError::internal(meta, error))?,
        other_charges_amount: row
            .try_get("other_charges_amount")
            .map_err(|error| ApiError::internal(meta, error))?,
        grand_total: row
            .try_get("grand_total")
            .map_err(|error| ApiError::internal(meta, error))?,
        placed_at: row
            .try_get("placed_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

async fn resolve_optional_id(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    table_name: &str,
    hash_id: Option<Uuid>,
    field_name: &'static str,
    meta: RequestMeta,
) -> Result<Option<i64>, ApiError> {
    let Some(hash_id) = hash_id else {
        return Ok(None);
    };
    let statement = format!("SELECT id FROM {table_name} WHERE hash_id = $1 AND cafe_id = $2");
    sqlx::query_scalar::<_, i64>(&statement)
        .bind(hash_id)
        .bind(cafe_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::validation(meta, "referenced UUID is not valid.", field_name))
        .map(Some)
}

async fn lock_and_price_item(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    item_hash_id: Uuid,
    variation_hash_id: Option<Uuid>,
    quantity: i32,
    meta: RequestMeta,
) -> Result<PricedItem, ApiError> {
    if let Some(variation_hash_id) = variation_hash_id {
        let row = sqlx::query(
            r#"
            SELECT v.id, v.menu_item_id, v.name, v.selling_price,
                   v.cost_price, v.stock_quantity, i.name AS item_name
            FROM menu_item_variations v
            JOIN menu_items i ON i.id = v.menu_item_id
            WHERE v.hash_id = $1 AND v.cafe_id = $2
              AND i.cafe_id = $2 AND i.is_today_available = TRUE
              AND v.is_today_available = TRUE
            FOR UPDATE OF v
            "#,
        )
        .bind(variation_hash_id)
        .bind(cafe_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::not_found(meta))?;
        let item_id: i64 = row
            .try_get("menu_item_id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let variation_id: i64 = row
            .try_get("id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let stock: Decimal = row
            .try_get("stock_quantity")
            .map_err(|error| ApiError::internal(meta, error))?;
        let requested = Decimal::from(quantity);
        if stock < requested {
            return Err(ApiError::insufficient_stock(meta));
        }
        let name: String = row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?;
        sqlx::query(
            "UPDATE menu_item_variations SET stock_quantity = stock_quantity - $1 WHERE id = $2",
        )
        .bind(requested)
        .bind(variation_id)
        .execute(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        return Ok(PricedItem {
            item_id,
            variation_id: Some(variation_id),
            item_name: name,
            selling_price: row
                .try_get("selling_price")
                .map_err(|error| ApiError::internal(meta, error))?,
            cost_price: row
                .try_get("cost_price")
                .map_err(|error| ApiError::internal(meta, error))?,
        });
    }
    let row = sqlx::query(
        r#"
        SELECT id, name, selling_price, cost_price, stock_quantity
        FROM menu_items
        WHERE hash_id = $1 AND cafe_id = $2 AND is_today_available = TRUE
        FOR UPDATE
        "#,
    )
    .bind(item_hash_id)
    .bind(cafe_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let item_id: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let stock: Decimal = row
        .try_get("stock_quantity")
        .map_err(|error| ApiError::internal(meta, error))?;
    let requested = Decimal::from(quantity);
    if stock < requested {
        return Err(ApiError::insufficient_stock(meta));
    }
    sqlx::query("UPDATE menu_items SET stock_quantity = stock_quantity - $1 WHERE id = $2")
        .bind(requested)
        .bind(item_id)
        .execute(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(PricedItem {
        item_id,
        variation_id: None,
        item_name: row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?,
        selling_price: row
            .try_get("selling_price")
            .map_err(|error| ApiError::internal(meta, error))?,
        cost_price: row
            .try_get("cost_price")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
}

pub(super) fn parse_idempotency_key(
    headers: &HeaderMap,
    meta: RequestMeta,
) -> Result<Option<Uuid>, ApiError> {
    let Some(value) = headers.get("x-idempotency-key") else {
        return Ok(None);
    };
    let text = value.to_str().map_err(|_| {
        ApiError::validation(
            meta,
            "X-Idempotency-Key must be a UUIDv4.",
            "X-Idempotency-Key",
        )
    })?;
    let key = Uuid::parse_str(text).map_err(|_| {
        ApiError::validation(
            meta,
            "X-Idempotency-Key must be a UUIDv4.",
            "X-Idempotency-Key",
        )
    })?;
    if key.get_version_num() != 4 {
        return Err(ApiError::validation(
            meta,
            "X-Idempotency-Key must be a UUIDv4.",
            "X-Idempotency-Key",
        ));
    }
    Ok(Some(key))
}

pub(super) struct IdempotencyRecord {
    pub(super) request_hash: Vec<u8>,
    pub(super) state: String,
    pub(super) response_body: Option<serde_json::Value>,
}

pub(super) async fn lookup_idempotency(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    key: Uuid,
    meta: RequestMeta,
) -> Result<Option<IdempotencyRecord>, ApiError> {
    let row = sqlx::query(
        "SELECT request_hash, state, response_body FROM idempotency_records \
         WHERE cafe_id = $1 AND idempotency_key = $2 AND expires_at > NOW()",
    )
    .bind(cafe_id)
    .bind(key)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    row.map(|row| {
        Ok(IdempotencyRecord {
            request_hash: row
                .try_get("request_hash")
                .map_err(|error| ApiError::internal(meta, error))?,
            state: row
                .try_get("state")
                .map_err(|error| ApiError::internal(meta, error))?,
            response_body: row
                .try_get("response_body")
                .map_err(|error| ApiError::internal(meta, error))?,
        })
    })
    .transpose()
}

pub(super) async fn insert_idempotency(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    key: Uuid,
    operation: &str,
    request_hash: &[u8],
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO idempotency_records \
         (cafe_id, idempotency_key, operation, request_hash, state, expires_at) \
         VALUES ($1, $2, $3, $4, 'processing', NOW() + INTERVAL '24 hours')",
    )
    .bind(cafe_id)
    .bind(key)
    .bind(operation)
    .bind(request_hash)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

pub(super) async fn complete_idempotency(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    key: Uuid,
    status: u16,
    response_body: &serde_json::Value,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE idempotency_records SET state = 'completed', response_status = $1, \
         response_body = $2 WHERE cafe_id = $3 AND idempotency_key = $4",
    )
    .bind(status as i16)
    .bind(response_body)
    .bind(cafe_id)
    .bind(key)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

#[allow(dead_code)]
fn sorted_lock_item_indices(keys: &[(Uuid, Option<Uuid>)]) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..keys.len()).collect();
    indices.sort_by_key(|&i| keys[i]);
    indices
}

#[cfg(test)]
mod order_hardening_tests {
    use super::sorted_lock_item_indices;
    use uuid::Uuid;

    #[test]
    fn sorted_lock_item_indices_orders_deterministically() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let order1 = vec![(b, None), (a, Some(b)), (a, None)];
        let idx = sorted_lock_item_indices(&order1);
        assert_eq!(idx, vec![2, 1, 0]);
    }
}
