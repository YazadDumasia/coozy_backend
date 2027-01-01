use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware,
    response::Response,
    routing::{delete, get, patch, post},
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
pub(super) struct OrderItemRequest {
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
pub(super) struct CreateOrderRequest {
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

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct OrderStatusRequest {
    status: String,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct CancelOrderRequest {
    #[validate(length(max = 80))]
    reason_code: Option<String>,
    #[validate(length(max = 200))]
    reason_label: Option<String>,
    #[validate(length(max = 2000))]
    notes: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct TransferTableRequest {
    table_hash_id: Uuid,
    #[validate(length(max = 100))]
    table_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OrderListQuery {
    status: Option<String>,
    include_items: Option<bool>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct KitchenItemsQuery {
    status: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct OrderItemData {
    id: i64,
    hash_id: Uuid,
    item_id: Option<i64>,
    menu_item_hash_id: Option<Uuid>,
    variation_hash_id: Option<Uuid>,
    item_name: String,
    quantity: i32,
    selling_price: Decimal,
    cost_price: Decimal,
    status: String,
    remarks: Option<String>,
    is_parcel: bool,
    placed_at: Option<DateTime<Utc>>,
    preparation_started_at: Option<DateTime<Utc>>,
    ready_at: Option<DateTime<Utc>>,
    served_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
pub(super) struct OrderData {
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
    sort_order_index: i32,
    placed_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<Vec<OrderItemData>>,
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
        .route("/api/v1/orders/{order_id}", get(get_order))
        .route(
            "/api/v1/orders/{order_id}/status",
            patch(update_order_status),
        )
        .route("/api/v1/orders/{order_id}/cancel", post(cancel_order))
        .route(
            "/api/v1/orders/{order_id}/transfer-table",
            post(transfer_order_table),
        )
        .route("/api/v1/orders/{order_id}/items", post(add_order_item))
        .route(
            "/api/v1/orders/{order_id}/items/{item_hash_id}",
            delete(void_order_item),
        )
        .route("/api/v1/kitchen/items", get(list_kitchen_items))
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
    Query(query): Query<OrderListQuery>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let status_filter = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let limit = query.limit.unwrap_or(500).clamp(1, 500);
    let rows = sqlx::query(
        r#"
        SELECT o.id, o.hash_id, t.hash_id AS table_hash_id, o.table_name_text,
               c.hash_id AS customer_hash_id, o.customer_name,
               o.order_type, o.status, o.subtotal_amount, o.discount_amount,
               o.tax_amount, o.other_charges_amount, o.grand_total,
               o.sort_order_index, o.placed_at, o.created_at
        FROM orders o
        LEFT JOIN table_info t ON t.id = o.table_info_id
        LEFT JOIN customers c ON c.id = o.customer_id
        WHERE o.cafe_id = $1 AND o.is_deleted = FALSE
          AND ($2::TEXT IS NULL OR o.status = $2)
        ORDER BY o.sort_order_index ASC, o.created_at DESC
        LIMIT $3
        "#,
    )
    .bind(auth.cafe_id)
    .bind(status_filter)
    .bind(limit)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let mut items_by_order: std::collections::HashMap<i64, Vec<OrderItemData>> =
        std::collections::HashMap::new();
    if query.include_items.unwrap_or(false) && !rows.is_empty() {
        let order_ids: Vec<i64> = rows
            .iter()
            .filter_map(|row| row.try_get::<i64, _>("id").ok())
            .collect();
        let item_rows = sqlx::query(
            r#"
            SELECT oi.order_id, oi.id, oi.hash_id, oi.item_id,
                   mi.hash_id AS menu_item_hash_id, mv.hash_id AS variation_hash_id,
                   oi.item_name, oi.quantity, oi.selling_price, oi.cost_price,
                   oi.status, oi.remarks, oi.is_parcel, oi.placed_at,
                   oi.preparation_started_at, oi.ready_at, oi.served_at
            FROM order_items oi
            LEFT JOIN menu_items mi ON mi.id = oi.menu_item_id
            LEFT JOIN menu_item_variations mv ON mv.id = oi.selected_variation_id
            WHERE oi.cafe_id = $1 AND oi.order_id = ANY($2)
            ORDER BY oi.id ASC
            "#,
        )
        .bind(auth.cafe_id)
        .bind(&order_ids)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        for r in &item_rows {
            let oid: i64 = r
                .try_get("order_id")
                .map_err(|error| ApiError::internal(meta, error))?;
            items_by_order
                .entry(oid)
                .or_default()
                .push(map_order_item(r, meta)?);
        }
    }

    let orders = rows
        .iter()
        .map(|row| {
            let oid: i64 = row
                .try_get("id")
                .map_err(|error| ApiError::internal(meta, error))?;
            let mut order = map_order(row, meta)?;
            if query.include_items.unwrap_or(false) {
                order.items = Some(items_by_order.remove(&oid).unwrap_or_default());
            }
            Ok(order)
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Orders retrieved successfully.",
        orders,
    ))
}

async fn get_order(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(order_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_read(&auth, meta)?;
    let order = fetch_order_with_items(&state.pool, auth.cafe_id, order_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Order retrieved successfully.",
        order,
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
    let order = execute_create_order(
        &state,
        &headers,
        auth.cafe_id,
        Some(auth.user_id),
        request,
        meta,
    )
    .await?;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Order created successfully.",
        order,
    ))
}

pub(super) async fn execute_create_order(
    state: &AppState,
    headers: &HeaderMap,
    cafe_id: i64,
    actor_user_id: Option<i64>,
    request: CreateOrderRequest,
    meta: RequestMeta,
) -> Result<OrderData, ApiError> {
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
    let idempotency_key = parse_idempotency_key(headers, meta)?;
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
        if let Some(record) = lookup_idempotency(&mut transaction, cafe_id, key, meta).await? {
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
                return fetch_order(&state.pool, cafe_id, order_hash_id, meta).await;
            }
            return Err(ApiError::conflict(meta));
        }
        insert_idempotency(
            &mut transaction,
            cafe_id,
            key,
            "order.create",
            &request_hash,
            meta,
        )
        .await?;
    }

    let table_id = resolve_optional_id(
        &mut transaction,
        cafe_id,
        "table_info",
        request.table_hash_id,
        "table_hash_id",
        meta,
    )
    .await?;
    let customer_id = resolve_optional_id(
        &mut transaction,
        cafe_id,
        "customers",
        request.customer_hash_id,
        "customer_hash_id",
        meta,
    )
    .await?;
    let reservation_id = resolve_optional_id(
        &mut transaction,
        cafe_id,
        "reservations",
        request.reservation_hash_id,
        "reservation_hash_id",
        meta,
    )
    .await?;
    let lock_keys: Vec<(Uuid, Option<Uuid>)> = request
        .items
        .iter()
        .map(|item| (item.menu_item_hash_id, item.variation_hash_id))
        .collect();
    let lock_order = sorted_lock_item_indices(&lock_keys);
    let mut priced_slots: Vec<Option<PricedItem>> =
        (0..request.items.len()).map(|_| None).collect();
    let mut subtotal = Decimal::ZERO;
    for idx in lock_order {
        let item = &request.items[idx];
        let priced = lock_and_price_item(
            &mut transaction,
            cafe_id,
            item.menu_item_hash_id,
            item.variation_hash_id,
            item.quantity,
            meta,
        )
        .await?;
        subtotal += priced.selling_price * Decimal::from(item.quantity);
        priced_slots[idx] = Some(priced);
    }
    let priced_items: Vec<PricedItem> = priced_slots.into_iter().flatten().collect();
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
    .bind(cafe_id)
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
    .bind(actor_user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let order_row_id: i64 = order_row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let order_hash_id: Uuid = order_row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    for (item, priced) in request.items.iter().zip(&priced_items) {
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
        .bind(cafe_id)
        .bind(order_row_id)
        .bind(priced.item_id)
        .bind(priced.variation_id)
        .bind(&priced.item_name)
        .bind(item.quantity)
        .bind(priced.selling_price)
        .bind(priced.cost_price)
        .bind(&item.remarks)
        .bind(item.is_parcel.unwrap_or(false))
        .bind(actor_user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        deduct_recipe_inventory_tx(
            &mut transaction,
            cafe_id,
            actor_user_id,
            order_row_id,
            priced,
            item.quantity,
            meta,
        )
        .await?;
    }
    insert_audit_event(
        &mut transaction,
        cafe_id,
        actor_user_id,
        "order.created",
        "order",
        Some(order_hash_id),
        meta,
    )
    .await?;
    notifications::notify_order_created(&mut transaction, cafe_id, order_hash_id, meta).await?;
    super::workers::enqueue_outbox_event(
        &mut transaction,
        cafe_id,
        "order.created",
        order_hash_id,
        serde_json::json!({
            "order_hash_id": order_hash_id,
            "order_type": order_type,
            "table_name": request.table_name,
            "customer_name": request.customer_name,
            "status": "placed",
            "item_count": request.items.len(),
        }),
        meta,
    )
    .await?;
    if let Some(key) = idempotency_key {
        complete_idempotency(
            &mut transaction,
            cafe_id,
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
    state.trigger_outbox_relay();
    cache::invalidate(&state.redis, cafe_id, "menu").await;
    fetch_order(&state.pool, cafe_id, order_hash_id, meta).await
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
    for item in &update.items {
        if item.quantity < 1 || item.quantity > 100 {
            return Err(ApiError::validation(
                meta,
                "Order item quantity must be between 1 and 100.",
                "quantity",
            ));
        }
    }
    let lock_keys: Vec<(Uuid, Option<Uuid>)> = update
        .items
        .iter()
        .map(|item| (item.menu_item_hash_id, item.variation_hash_id))
        .collect();
    let lock_order = sorted_lock_item_indices(&lock_keys);
    let mut priced_slots: Vec<Option<PricedItem>> = (0..update.items.len()).map(|_| None).collect();
    let mut subtotal = Decimal::ZERO;
    for idx in lock_order {
        let item = &update.items[idx];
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
        priced_slots[idx] = Some(priced);
    }
    let priced_items: Vec<PricedItem> = priced_slots.into_iter().flatten().collect();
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
    for (item, priced) in update.items.iter().zip(&priced_items) {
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
        deduct_recipe_inventory_tx(
            &mut transaction,
            auth.cafe_id,
            Some(auth.user_id),
            order_id,
            priced,
            item.quantity,
            meta,
        )
        .await?;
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
    super::workers::enqueue_outbox_event(
        &mut transaction,
        auth.cafe_id,
        "order.updated",
        update.hash_id,
        serde_json::json!({
            "order_hash_id": update.hash_id,
            "item_count": update.items.len(),
            "source": "offline_sync",
        }),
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
    state.trigger_outbox_relay();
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
    super::workers::enqueue_outbox_event(
        &mut transaction,
        auth.cafe_id,
        "order.cancelled",
        hash_id,
        serde_json::json!({
            "order_hash_id": hash_id,
            "source": "offline_sync",
        }),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    state.trigger_outbox_relay();
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    Ok(hash_id)
}

pub(super) async fn restore_order_items_stock(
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
    restore_recipe_inventory_tx(transaction, cafe_id, order_id, meta).await?;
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
    deduct_recipe_inventory_tx(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        order_row_id,
        &priced,
        request.quantity,
        meta,
    )
    .await?;
    super::workers::enqueue_outbox_event(
        &mut transaction,
        auth.cafe_id,
        "order.item_added",
        order_id,
        serde_json::json!({
            "order_hash_id": order_id,
            "item_name": priced.item_name,
            "quantity": request.quantity,
        }),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    state.trigger_outbox_relay();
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
    Path(item_id): Path<String>,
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
    let target = parse_kitchen_item_target(&item_id, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = match target {
        KitchenItemTarget::Hash(hash) => {
            sqlx::query(
                r#"
                SELECT oi.id, oi.hash_id AS item_hash_id, oi.item_name, o.id AS order_id,
                       o.hash_id AS order_hash_id, o.status AS order_status
                FROM order_items oi
                JOIN orders o ON o.id = oi.order_id
                WHERE oi.hash_id = $1 AND oi.cafe_id = $2 AND o.cafe_id = $2
                FOR UPDATE OF oi
                "#,
            )
            .bind(hash)
            .bind(auth.cafe_id)
            .fetch_optional(&mut *transaction)
            .await
        }
        KitchenItemTarget::Id(numeric_id) => {
            sqlx::query(
                r#"
                SELECT oi.id, oi.hash_id AS item_hash_id, oi.item_name, o.id AS order_id,
                       o.hash_id AS order_hash_id, o.status AS order_status
                FROM order_items oi
                JOIN orders o ON o.id = oi.order_id
                WHERE oi.id = $1 AND oi.cafe_id = $2 AND o.cafe_id = $2
                FOR UPDATE OF oi
                "#,
            )
            .bind(numeric_id)
            .bind(auth.cafe_id)
            .fetch_optional(&mut *transaction)
            .await
        }
    }
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let row_id: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let item_hash_id: Uuid = row
        .try_get("item_hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let item_name: String = row
        .try_get("item_name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let order_row_id: i64 = row
        .try_get("order_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let order_hash_id: Uuid = row
        .try_get("order_hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let current_order_status: String = row
        .try_get("order_status")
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

    let item_statuses = sqlx::query_scalar::<_, String>(
        "SELECT status FROM order_items WHERE cafe_id = $1 AND order_id = $2",
    )
    .bind(auth.cafe_id)
    .bind(order_row_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(next_order_status) = rollup_order_status(&current_order_status, &item_statuses) {
        let ts_col = match next_order_status {
            "inProgress" => Some("preparation_started_at"),
            "ready" => Some("ready_at"),
            "served" => Some("served_at"),
            _ => None,
        };
        let order_sql = if let Some(col) = ts_col {
            format!(
                "UPDATE orders SET status = $1, {col} = COALESCE({col}, NOW()), updated_by = $2, updated_at = NOW() WHERE id = $3"
            )
        } else {
            "UPDATE orders SET status = $1, updated_by = $2, updated_at = NOW() WHERE id = $3"
                .to_owned()
        };
        sqlx::query(&order_sql)
            .bind(next_order_status)
            .bind(auth.user_id)
            .bind(order_row_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
    }

    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "kitchen.item_status_updated",
        "order_item",
        Some(item_hash_id),
        meta,
    )
    .await?;
    super::workers::enqueue_outbox_event(
        &mut transaction,
        auth.cafe_id,
        "kitchen.item_status_updated",
        order_hash_id,
        serde_json::json!({
            "order_hash_id": order_hash_id,
            "order_item_id": row_id,
            "item_hash_id": item_hash_id,
            "item_name": item_name,
            "status": request.status,
            "order_id": order_row_id,
        }),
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
        "Kitchen item status updated successfully.",
        serde_json::json!({
            "id": row_id,
            "hash_id": item_hash_id,
            "status": request.status
        }),
    ))
}

async fn list_kitchen_items(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<KitchenItemsQuery>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("kitchen:read")
        && !auth.has_permission("kitchen:write")
        && !auth.has_permission("orders:read")
    {
        return Err(ApiError::forbidden(meta));
    }
    let status_filter = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(status) = status_filter
        && !matches!(
            status,
            "pending" | "preparing" | "ready" | "served" | "cancelled"
        )
    {
        return Err(ApiError::validation(
            meta,
            "status must be pending, preparing, ready, served, or cancelled.",
            "status",
        ));
    }
    let rows = sqlx::query(
        r#"
        SELECT oi.id, oi.hash_id, oi.item_name, oi.quantity, oi.status,
               oi.remarks, oi.is_parcel, oi.placed_at,
               oi.preparation_started_at, oi.ready_at, oi.served_at,
               o.hash_id AS order_hash_id, o.table_name_text, o.order_type,
               o.status AS order_status
        FROM order_items oi
        JOIN orders o ON o.id = oi.order_id
        WHERE oi.cafe_id = $1
          AND o.cafe_id = $1
          AND o.is_deleted = FALSE
          AND o.is_canceled = FALSE
          AND o.status NOT IN ('completed', 'cancelled')
          AND (
              ($2::TEXT IS NOT NULL AND oi.status = $2)
              OR ($2::TEXT IS NULL AND oi.status IN ('pending', 'preparing', 'ready'))
          )
        ORDER BY COALESCE(oi.placed_at, oi.created_at) ASC, oi.id ASC
        LIMIT 500
        "#,
    )
    .bind(auth.cafe_id)
    .bind(status_filter)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let items = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "id": row.try_get::<i64, _>("id")?,
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "order_hash_id": row.try_get::<Uuid, _>("order_hash_id")?,
                "order_status": row.try_get::<String, _>("order_status")?,
                "order_type": row.try_get::<String, _>("order_type")?,
                "table_name": row.try_get::<Option<String>, _>("table_name_text")?,
                "item_name": row.try_get::<String, _>("item_name")?,
                "quantity": row.try_get::<i32, _>("quantity")?,
                "status": row.try_get::<String, _>("status")?,
                "remarks": row.try_get::<Option<String>, _>("remarks")?,
                "is_parcel": row.try_get::<bool, _>("is_parcel")?,
                "placed_at": row.try_get::<Option<DateTime<Utc>>, _>("placed_at")?,
                "preparation_started_at": row.try_get::<Option<DateTime<Utc>>, _>("preparation_started_at")?,
                "ready_at": row.try_get::<Option<DateTime<Utc>>, _>("ready_at")?,
                "served_at": row.try_get::<Option<DateTime<Utc>>, _>("served_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Kitchen items retrieved successfully.",
        items,
    ))
}

async fn update_order_status(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(order_id): Path<Uuid>,
    Json(request): Json<OrderStatusRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        "SELECT id, status FROM orders WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(order_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let oid: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let current_status: String = row
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    validate_order_status_transition(&current_status, &request.status, meta)?;
    if request.status == "cancelled" {
        restore_order_items_stock(&mut transaction, auth.cafe_id, oid, false, meta).await?;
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
    }
    let ts_col = match request.status.as_str() {
        "inProgress" => Some("preparation_started_at"),
        "ready" => Some("ready_at"),
        "served" => Some("served_at"),
        _ => None,
    };
    let sql = if let Some(col) = ts_col {
        format!(
            "UPDATE orders SET status = $1, is_canceled = ($1 = 'cancelled'), {col} = COALESCE({col}, NOW()), \
             updated_by = $2, updated_at = NOW() WHERE id = $3"
        )
    } else {
        "UPDATE orders SET status = $1, is_canceled = ($1 = 'cancelled'), updated_by = $2, updated_at = NOW() WHERE id = $3"
            .to_owned()
    };
    sqlx::query(&sql)
        .bind(&request.status)
        .bind(auth.user_id)
        .bind(oid)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "order.status_updated",
        "order",
        Some(order_id),
        meta,
    )
    .await?;
    super::workers::enqueue_outbox_event(
        &mut transaction,
        auth.cafe_id,
        if request.status == "cancelled" {
            "order.cancelled"
        } else {
            "order.status_updated"
        },
        order_id,
        serde_json::json!({
            "order_hash_id": order_id,
            "previous_status": current_status,
            "status": request.status,
        }),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    state.trigger_outbox_relay();
    if request.status == "cancelled" {
        cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    }
    let order = fetch_order_with_items(&state.pool, auth.cafe_id, order_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Order status updated successfully.",
        order,
    ))
}

async fn cancel_order(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(order_id): Path<Uuid>,
    body: Option<Json<CancelOrderRequest>>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let req = match body {
        Some(Json(req)) => {
            validate_payload(&req, meta)?;
            req
        }
        None => CancelOrderRequest {
            reason_code: None,
            reason_label: None,
            notes: None,
        },
    };
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        "SELECT id, status, table_name_text, grand_total FROM orders \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(order_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let oid: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let status: String = row
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    let table_name: Option<String> = row
        .try_get("table_name_text")
        .map_err(|error| ApiError::internal(meta, error))?;
    let grand_total: Decimal = row
        .try_get("grand_total")
        .map_err(|error| ApiError::internal(meta, error))?;
    validate_order_status_transition(&status, "cancelled", meta)?;
    let has_invoice: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM invoices WHERE cafe_id = $1 AND order_id = $2 AND is_deleted = FALSE)",
    )
    .bind(auth.cafe_id)
    .bind(oid)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if has_invoice {
        return Err(ApiError::conflict(meta));
    }
    restore_order_items_stock(&mut transaction, auth.cafe_id, oid, false, meta).await?;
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
         updated_by = $1, updated_at = NOW() WHERE id = $2",
    )
    .bind(auth.user_id)
    .bind(oid)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        r#"
        INSERT INTO void_refund_logs
            (cafe_id, event_type, reference_type, reference_id, order_id,
             table_name, quantity, amount_affected, reason_code, reason_label,
             custom_notes, performed_by, created_by)
        VALUES ($1, 'order_cancel', 'order', $2, $2, $3, 1, $4, $5, $6, $7, $8, $9)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(oid)
    .bind(table_name)
    .bind(grand_total)
    .bind(req.reason_code.as_deref().unwrap_or("cancelled"))
    .bind(req.reason_label.as_deref().unwrap_or("Order cancelled"))
    .bind(&req.notes)
    .bind(auth.user_hash_id.to_string())
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "order.cancelled",
        "order",
        Some(order_id),
        meta,
    )
    .await?;
    super::workers::enqueue_outbox_event(
        &mut transaction,
        auth.cafe_id,
        "order.cancelled",
        order_id,
        serde_json::json!({
            "order_hash_id": order_id,
            "source": "rest_cancel",
        }),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    state.trigger_outbox_relay();
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    cache::invalidate(&state.redis, auth.cafe_id, "void_refund_logs").await;
    let order = fetch_order_with_items(&state.pool, auth.cafe_id, order_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Order cancelled successfully.",
        order,
    ))
}

async fn void_order_item(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path((order_id, item_hash_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let order = sqlx::query(
        "SELECT id, status, table_name_text FROM orders \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(order_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let oid: i64 = order
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let order_status: String = order
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    let table_name: Option<String> = order
        .try_get("table_name_text")
        .map_err(|error| ApiError::internal(meta, error))?;
    if matches!(order_status.as_str(), "completed" | "cancelled") {
        return Err(ApiError::conflict(meta));
    }
    let item = sqlx::query(
        r#"
        SELECT id, item_id, selected_variation_id, item_name, quantity, selling_price, status
        FROM order_items
        WHERE hash_id = $1 AND order_id = $2 AND cafe_id = $3
        FOR UPDATE
        "#,
    )
    .bind(item_hash_id)
    .bind(oid)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let oi_id: i64 = item
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let oi_status: String = item
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    if oi_status == "cancelled" {
        return Err(ApiError::conflict(meta));
    }
    let menu_item_id: Option<i64> = item
        .try_get("item_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let variation_id: Option<i64> = item
        .try_get("selected_variation_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let item_name: String = item
        .try_get("item_name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let quantity: i32 = item
        .try_get("quantity")
        .map_err(|error| ApiError::internal(meta, error))?;
    let selling_price: Decimal = item
        .try_get("selling_price")
        .map_err(|error| ApiError::internal(meta, error))?;
    let line_total = selling_price * Decimal::from(quantity);

    let restore_qty = Decimal::from(quantity);
    if let Some(var_id) = variation_id {
        sqlx::query(
            "UPDATE menu_item_variations SET stock_quantity = stock_quantity + $1 WHERE cafe_id = $2 AND id = $3",
        )
        .bind(restore_qty)
        .bind(auth.cafe_id)
        .bind(var_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    } else if let Some(mid) = menu_item_id {
        sqlx::query(
            "UPDATE menu_items SET stock_quantity = stock_quantity + $1 WHERE cafe_id = $2 AND id = $3",
        )
        .bind(restore_qty)
        .bind(auth.cafe_id)
        .bind(mid)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }

    sqlx::query(
        "UPDATE order_items SET status = 'cancelled', updated_by = $1, updated_at = NOW() WHERE id = $2",
    )
    .bind(auth.user_id)
    .bind(oi_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    sqlx::query(
        r#"
        UPDATE orders
        SET subtotal_amount = COALESCE((
                SELECT SUM(selling_price * quantity)
                FROM order_items
                WHERE cafe_id = $1 AND order_id = $2 AND status <> 'cancelled'
            ), 0),
            grand_total = COALESCE((
                SELECT SUM(selling_price * quantity)
                FROM order_items
                WHERE cafe_id = $1 AND order_id = $2 AND status <> 'cancelled'
            ), 0) - discount_amount + tax_amount + other_charges_amount,
            updated_by = $3,
            updated_at = NOW()
        WHERE id = $2
        "#,
    )
    .bind(auth.cafe_id)
    .bind(oid)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    sqlx::query(
        r#"
        INSERT INTO void_refund_logs
            (cafe_id, event_type, reference_type, reference_id, order_id,
             table_name, item_name, quantity, amount_affected,
             reason_code, reason_label, performed_by, created_by)
        VALUES ($1, 'item_void', 'order_item', $2, $3, $4, $5, $6, $7, 'item_void', 'Order item voided', $8, $9)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(oi_id)
    .bind(oid)
    .bind(table_name)
    .bind(&item_name)
    .bind(quantity)
    .bind(line_total)
    .bind(auth.user_hash_id.to_string())
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "order.item_voided",
        "order_item",
        Some(item_hash_id),
        meta,
    )
    .await?;
    super::workers::enqueue_outbox_event(
        &mut transaction,
        auth.cafe_id,
        "order.updated",
        order_id,
        serde_json::json!({
            "order_hash_id": order_id,
            "voided_item_hash_id": item_hash_id,
            "item_name": item_name,
        }),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    state.trigger_outbox_relay();
    cache::invalidate(&state.redis, auth.cafe_id, "menu").await;
    cache::invalidate(&state.redis, auth.cafe_id, "void_refund_logs").await;
    let updated = fetch_order_with_items(&state.pool, auth.cafe_id, order_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Order item voided successfully.",
        updated,
    ))
}

async fn transfer_order_table(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(order_id): Path<Uuid>,
    Json(request): Json<TransferTableRequest>,
) -> Result<Response, ApiError> {
    require_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let order = sqlx::query(
        "SELECT id, status FROM orders WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(order_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let oid: i64 = order
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let status: String = order
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    if matches!(status.as_str(), "completed" | "cancelled") {
        return Err(ApiError::conflict(meta));
    }
    let table = sqlx::query(
        "SELECT id, COALESCE(NULLIF(TRIM(table_label), ''), table_no) AS resolved_name \
         FROM table_info WHERE hash_id = $1 AND cafe_id = $2 AND is_active = TRUE",
    )
    .bind(request.table_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::validation(meta, "table_hash_id is not valid.", "table_hash_id"))?;
    let table_id: i64 = table
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let resolved_name: String = table
        .try_get("resolved_name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let target_table_name = request
        .table_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&resolved_name)
        .to_owned();

    sqlx::query(
        "UPDATE orders SET table_info_id = $1, table_name_text = $2, updated_by = $3, updated_at = NOW() \
         WHERE id = $4",
    )
    .bind(table_id)
    .bind(&target_table_name)
    .bind(auth.user_id)
    .bind(oid)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "order.table_transferred",
        "order",
        Some(order_id),
        meta,
    )
    .await?;
    super::workers::enqueue_outbox_event(
        &mut transaction,
        auth.cafe_id,
        "order.table_transferred",
        order_id,
        serde_json::json!({
            "order_hash_id": order_id,
            "table_hash_id": request.table_hash_id,
            "table_name": target_table_name,
        }),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    state.trigger_outbox_relay();
    let updated = fetch_order_with_items(&state.pool, auth.cafe_id, order_id, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Order transferred to table successfully.",
        updated,
    ))
}

async fn deduct_recipe_inventory_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    user_id: Option<i64>,
    order_id: i64,
    priced: &PricedItem,
    quantity: i32,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if quantity <= 0 {
        return Ok(());
    }
    let recipe_id = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT recipe_id
        FROM menu_recipes
        WHERE cafe_id = $1
          AND menu_item_id = $2
          AND (variation_id IS NOT DISTINCT FROM $3 OR variation_id IS NULL)
        ORDER BY CASE WHEN variation_id IS NOT DISTINCT FROM $3 THEN 0 ELSE 1 END ASC
        LIMIT 1
        "#,
    )
    .bind(cafe_id)
    .bind(priced.item_id)
    .bind(priced.variation_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let Some(recipe_id) = recipe_id else {
        return Ok(());
    };
    let ingredients = sqlx::query(
        r#"
        SELECT ri.inventory_id, ri.quantity_required,
               i.name AS inventory_name, i.current_stock
        FROM recipe_ingredients ri
        JOIN inventory i ON i.id = ri.inventory_id
        WHERE ri.recipe_id = $1 AND i.cafe_id = $2 AND i.is_enabled = TRUE
        ORDER BY ri.inventory_id ASC
        FOR UPDATE OF i
        "#,
    )
    .bind(recipe_id)
    .bind(cafe_id)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let reason = format!("order:{order_id}");
    for row in ingredients {
        let inventory_id: i64 = row
            .try_get("inventory_id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let inventory_name: String = row
            .try_get("inventory_name")
            .map_err(|error| ApiError::internal(meta, error))?;
        let per_unit: Decimal = row
            .try_get("quantity_required")
            .map_err(|error| ApiError::internal(meta, error))?;
        let current_stock: Decimal = row
            .try_get("current_stock")
            .map_err(|error| ApiError::internal(meta, error))?;
        let needed = (per_unit * Decimal::from(quantity)).round_dp(3);
        if needed <= Decimal::ZERO {
            continue;
        }
        if current_stock < needed {
            return Err(ApiError::insufficient_stock(meta));
        }
        let new_stock = current_stock - needed;
        sqlx::query(
            "UPDATE inventory SET current_stock = $1, updated_by = $2, updated_at = NOW() WHERE id = $3",
        )
        .bind(new_stock)
        .bind(user_id)
        .bind(inventory_id)
        .execute(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        sqlx::query(
            r#"
            INSERT INTO inventory_stock_adjustments
                (cafe_id, inventory_id, inventory_name, adjustment_type,
                 adjusted_qty, previous_stock, new_stock, reason, kind, created_by)
            VALUES ($1, $2, $3, 'remove', $4, $5, $6, $7, 'recipe', $8)
            "#,
        )
        .bind(cafe_id)
        .bind(inventory_id)
        .bind(&inventory_name)
        .bind(needed)
        .bind(current_stock)
        .bind(new_stock)
        .bind(&reason)
        .bind(user_id)
        .execute(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        super::inventory::sync_stock_alert_tx(transaction, cafe_id, inventory_id, meta).await?;
    }
    Ok(())
}

async fn restore_recipe_inventory_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    order_id: i64,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let reason = format!("order:{order_id}");
    let rows = sqlx::query(
        r#"
        SELECT inventory_id,
               SUM(CASE WHEN adjustment_type = 'remove' THEN adjusted_qty ELSE -adjusted_qty END) AS net_deducted
        FROM inventory_stock_adjustments
        WHERE cafe_id = $1 AND kind = 'recipe' AND reason = $2
        GROUP BY inventory_id
        HAVING SUM(CASE WHEN adjustment_type = 'remove' THEN adjusted_qty ELSE -adjusted_qty END) > 0
        ORDER BY inventory_id ASC
        "#,
    )
    .bind(cafe_id)
    .bind(&reason)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    for row in rows {
        let inventory_id: i64 = row
            .try_get("inventory_id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let restore_qty: Decimal = row
            .try_get("net_deducted")
            .map_err(|error| ApiError::internal(meta, error))?;
        let inv = sqlx::query(
            "SELECT name, current_stock FROM inventory WHERE id = $1 AND cafe_id = $2 FOR UPDATE",
        )
        .bind(inventory_id)
        .bind(cafe_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        let Some(inv) = inv else {
            continue;
        };
        let inv_name: String = inv
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?;
        let current_stock: Decimal = inv
            .try_get("current_stock")
            .map_err(|error| ApiError::internal(meta, error))?;
        let new_stock = current_stock + restore_qty;
        sqlx::query("UPDATE inventory SET current_stock = $1, updated_at = NOW() WHERE id = $2")
            .bind(new_stock)
            .bind(inventory_id)
            .execute(&mut **transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        sqlx::query(
            r#"
            INSERT INTO inventory_stock_adjustments
                (cafe_id, inventory_id, inventory_name, adjustment_type,
                 adjusted_qty, previous_stock, new_stock, reason, kind)
            VALUES ($1, $2, $3, 'add', $4, $5, $6, $7, 'recipe')
            "#,
        )
        .bind(cafe_id)
        .bind(inventory_id)
        .bind(inv_name)
        .bind(restore_qty)
        .bind(current_stock)
        .bind(new_stock)
        .bind(&reason)
        .execute(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        super::inventory::sync_stock_alert_tx(transaction, cafe_id, inventory_id, meta).await?;
    }
    Ok(())
}

async fn fetch_order(
    pool: &sqlx::PgPool,
    cafe_id: i64,
    order_id: Uuid,
    meta: RequestMeta,
) -> Result<OrderData, ApiError> {
    fetch_order_with_items(pool, cafe_id, order_id, meta).await
}

async fn fetch_order_with_items(
    pool: &sqlx::PgPool,
    cafe_id: i64,
    order_id: Uuid,
    meta: RequestMeta,
) -> Result<OrderData, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT o.id, o.hash_id, t.hash_id AS table_hash_id, o.table_name_text,
               c.hash_id AS customer_hash_id, o.customer_name,
               o.order_type, o.status, o.subtotal_amount, o.discount_amount,
               o.tax_amount, o.other_charges_amount, o.grand_total,
               o.sort_order_index, o.placed_at, o.created_at
        FROM orders o
        LEFT JOIN table_info t ON t.id = o.table_info_id
        LEFT JOIN customers c ON c.id = o.customer_id
        WHERE o.hash_id = $1 AND o.cafe_id = $2 AND o.is_deleted = FALSE
        "#,
    )
    .bind(order_id)
    .bind(cafe_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let oid: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let mut order = map_order(&row, meta)?;
    let item_rows = sqlx::query(
        r#"
        SELECT oi.id, oi.hash_id, oi.item_id,
               mi.hash_id AS menu_item_hash_id, mv.hash_id AS variation_hash_id,
               oi.item_name, oi.quantity, oi.selling_price, oi.cost_price,
               oi.status, oi.remarks, oi.is_parcel, oi.placed_at,
               oi.preparation_started_at, oi.ready_at, oi.served_at
        FROM order_items oi
        LEFT JOIN menu_items mi ON mi.id = oi.menu_item_id
        LEFT JOIN menu_item_variations mv ON mv.id = oi.selected_variation_id
        WHERE oi.cafe_id = $1 AND oi.order_id = $2
        ORDER BY oi.id ASC
        "#,
    )
    .bind(cafe_id)
    .bind(oid)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let items = item_rows
        .iter()
        .map(|r| map_order_item(r, meta))
        .collect::<Result<Vec<_>, _>>()?;
    order.items = Some(items);
    Ok(order)
}

fn map_order_item(
    row: &sqlx::postgres::PgRow,
    meta: RequestMeta,
) -> Result<OrderItemData, ApiError> {
    Ok(OrderItemData {
        id: row
            .try_get("id")
            .map_err(|error| ApiError::internal(meta, error))?,
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        item_id: row
            .try_get("item_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        menu_item_hash_id: row
            .try_get("menu_item_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        variation_hash_id: row
            .try_get("variation_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        item_name: row
            .try_get("item_name")
            .map_err(|error| ApiError::internal(meta, error))?,
        quantity: row
            .try_get("quantity")
            .map_err(|error| ApiError::internal(meta, error))?,
        selling_price: row
            .try_get("selling_price")
            .map_err(|error| ApiError::internal(meta, error))?,
        cost_price: row
            .try_get("cost_price")
            .map_err(|error| ApiError::internal(meta, error))?,
        status: row
            .try_get("status")
            .map_err(|error| ApiError::internal(meta, error))?,
        remarks: row
            .try_get("remarks")
            .map_err(|error| ApiError::internal(meta, error))?,
        is_parcel: row
            .try_get("is_parcel")
            .map_err(|error| ApiError::internal(meta, error))?,
        placed_at: row
            .try_get("placed_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        preparation_started_at: row
            .try_get("preparation_started_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        ready_at: row
            .try_get("ready_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        served_at: row
            .try_get("served_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    })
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
        sort_order_index: row.try_get("sort_order_index").unwrap_or(0),
        placed_at: row
            .try_get("placed_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
        items: None,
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
              AND i.is_deleted = FALSE AND v.is_deleted = FALSE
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
        let variation_name: Option<String> = row
            .try_get("name")
            .map_err(|error| ApiError::internal(meta, error))?;
        let item_name: String = row
            .try_get("item_name")
            .map_err(|error| ApiError::internal(meta, error))?;
        let resolved_name = variation_name
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .unwrap_or(item_name);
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
            item_name: resolved_name,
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
        WHERE hash_id = $1 AND cafe_id = $2 AND is_today_available = TRUE AND is_deleted = FALSE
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

enum KitchenItemTarget {
    Hash(Uuid),
    Id(i64),
}

fn parse_kitchen_item_target(raw: &str, meta: RequestMeta) -> Result<KitchenItemTarget, ApiError> {
    let trimmed = raw.trim();
    if let Ok(uuid) = Uuid::parse_str(trimmed) {
        return Ok(KitchenItemTarget::Hash(uuid));
    }
    if let Ok(id) = trimmed.parse::<i64>()
        && id > 0
    {
        return Ok(KitchenItemTarget::Id(id));
    }
    Err(ApiError::validation(
        meta,
        "item_id must be a UUID or positive integer.",
        "item_id",
    ))
}

fn rollup_order_status(current: &str, item_statuses: &[String]) -> Option<&'static str> {
    if matches!(current, "completed" | "cancelled") {
        return None;
    }
    let active: Vec<&str> = item_statuses
        .iter()
        .map(String::as_str)
        .filter(|s| *s != "cancelled")
        .collect();
    if active.is_empty() {
        return None;
    }
    let candidate = if active.iter().all(|s| *s == "served") {
        "served"
    } else if active.iter().all(|s| matches!(*s, "ready" | "served")) {
        "ready"
    } else if active
        .iter()
        .any(|s| matches!(*s, "preparing" | "ready" | "served"))
    {
        "inProgress"
    } else {
        "placed"
    };
    if candidate == current {
        None
    } else {
        Some(candidate)
    }
}

fn validate_order_status_transition(
    current: &str,
    next: &str,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if !matches!(
        next,
        "placed"
            | "inProgress"
            | "ready"
            | "served"
            | "pending_payment"
            | "completed"
            | "cancelled"
    ) {
        return Err(ApiError::validation(
            meta,
            "status must be placed, inProgress, ready, served, pending_payment, completed, or cancelled.",
            "status",
        ));
    }
    if current == next {
        return Ok(());
    }
    if matches!(current, "completed" | "cancelled") {
        return Err(ApiError::conflict(meta));
    }
    Ok(())
}

fn sorted_lock_item_indices(keys: &[(Uuid, Option<Uuid>)]) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..keys.len()).collect();
    indices.sort_by_key(|&i| keys[i]);
    indices
}

#[cfg(test)]
mod order_hardening_tests {
    use super::{
        KitchenItemTarget, parse_kitchen_item_target, rollup_order_status,
        sorted_lock_item_indices, validate_order_status_transition,
    };
    use crate::error::RequestMeta;
    use uuid::Uuid;

    #[test]
    fn sorted_lock_item_indices_orders_deterministically() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let order1 = vec![(b, None), (a, Some(b)), (a, None)];
        let idx = sorted_lock_item_indices(&order1);
        assert_eq!(idx, vec![2, 1, 0]);
    }

    #[test]
    fn kitchen_target_parser_accepts_uuid_and_positive_id() {
        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        let uuid = Uuid::new_v4();
        assert!(matches!(
            parse_kitchen_item_target(&uuid.to_string(), meta).unwrap(),
            KitchenItemTarget::Hash(_)
        ));
        assert!(matches!(
            parse_kitchen_item_target("42", meta).unwrap(),
            KitchenItemTarget::Id(42)
        ));
        assert!(parse_kitchen_item_target("0", meta).is_err());
        assert!(parse_kitchen_item_target("-5", meta).is_err());
        assert!(parse_kitchen_item_target("not-an-id", meta).is_err());
    }

    #[test]
    fn rollup_order_status_and_transitions_behave_cleanly() {
        assert_eq!(
            rollup_order_status("placed", &["preparing".to_owned(), "pending".to_owned()]),
            Some("inProgress")
        );
        assert_eq!(
            rollup_order_status("inProgress", &["ready".to_owned(), "cancelled".to_owned()]),
            Some("ready")
        );
        assert_eq!(
            rollup_order_status("ready", &["served".to_owned(), "served".to_owned()]),
            Some("served")
        );
        assert_eq!(
            rollup_order_status("completed", &["pending".to_owned()]),
            None
        );

        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        assert!(validate_order_status_transition("placed", "ready", meta).is_ok());
        assert!(validate_order_status_transition("completed", "cancelled", meta).is_err());
        assert!(validate_order_status_transition("placed", "bogus", meta).is_err());
    }
}
