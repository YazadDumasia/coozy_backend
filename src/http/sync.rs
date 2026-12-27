use axum::{
    Json, Router,
    extract::{Extension, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use super::{
    AppState,
    auth::{AuthContext, authenticate, insert_audit_event},
    success,
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeviceQuery {
    #[serde(alias = "device_id")]
    _device_id: Option<String>,
    #[serde(alias = "entity_type")]
    _entity_type: Option<String>,
    cursor: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PushRequest {
    #[serde(alias = "device_id")]
    device_id: String,
    mutations: Vec<Mutation>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Mutation {
    #[serde(alias = "entity_type")]
    entity_type: String,
    operation: String,
    #[serde(alias = "record_hash_id")]
    record_hash_id: Option<Uuid>,
    payload: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatchMutationsRequest {
    #[serde(alias = "cafe_id")]
    _cafe_id: Option<String>,
    #[serde(alias = "device_id")]
    device_id: String,
    #[serde(alias = "batch_id")]
    batch_id: String,
    #[serde(alias = "client_timestamp")]
    client_timestamp: chrono::DateTime<chrono::Utc>,
    mutations: Vec<ClientMutation>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClientMutation {
    #[serde(alias = "mutation_id")]
    mutation_id: i64,
    #[serde(alias = "entity_type")]
    entity_type: String,
    operation: String,
    #[serde(alias = "record_hash_id")]
    record_hash_id: Option<Uuid>,
    #[serde(alias = "created_at")]
    created_at: chrono::DateTime<chrono::Utc>,
    payload: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChunkBatchRequest {
    #[serde(alias = "cafe_id")]
    _cafe_id: Option<String>,
    #[serde(alias = "device_id")]
    device_id: String,
    #[serde(alias = "batch_session_id")]
    batch_session_id: String,
    #[serde(alias = "total_chunks")]
    total_chunks: i32,
    #[serde(alias = "chunk_index")]
    chunk_index: i32,
    #[serde(alias = "batch_size")]
    batch_size: usize,
    #[serde(alias = "is_last_batch")]
    is_last_batch: bool,
    #[serde(alias = "mutation_ids")]
    mutation_ids: Option<Vec<i64>>,
    orders: Option<Vec<Value>>,
    invoices: Option<Vec<Value>>,
}

#[derive(Debug)]
struct QueueMutation {
    mutation_id: Option<i64>,
    entity_type: String,
    operation: String,
    record_hash_id: Option<Uuid>,
    payload: Value,
}

struct BatchToPersist {
    device_name: String,
    batch_name: String,
    batch_type: &'static str,
    total_chunks: i32,
    chunk_index: i32,
    mutations: Vec<QueueMutation>,
}

async fn apply_generic_mutation(
    state: &AppState,
    meta: RequestMeta,
    auth: &AuthContext,
    entity_type: &str,
    operation: &str,
    record_hash_id: Option<Uuid>,
    payload: Value,
) -> Result<(), ApiError> {
    require_sync_permission(auth, "sync:write", meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    match (entity_type, operation) {
        ("categories", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = payload
                .get("hashId")
                .and_then(Value::as_str)
                .and_then(|value| value.parse::<Uuid>().ok())
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = payload
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty() && value.len() <= 200)
                .ok_or_else(|| {
                    ApiError::validation(meta, "name must contain 1 to 200 characters.", "name")
                })?;
            let is_active = payload
                .get("isActive")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let position = payload
                .get("position")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .clamp(0, i32::MAX as i64) as i32;
            sqlx::query(
                r#"
                INSERT INTO menu_categories
                    (cafe_id, hash_id, name, is_active, position, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $6)
                ON CONFLICT (cafe_id, name)
                DO UPDATE SET is_active = EXCLUDED.is_active,
                              position = EXCLUDED.position,
                              updated_by = EXCLUDED.updated_by,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(name)
            .bind(is_active)
            .bind(position)
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("categories", "DELETE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "UPDATE menu_categories SET is_active = FALSE, updated_by = $1, updated_at = NOW() \
                 WHERE cafe_id = $2 AND hash_id = $3",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            sqlx::query(
                "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
                 VALUES ($1, 'categories', $2) ON CONFLICT DO NOTHING",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("categories", "REORDER") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let items = payload
                .get("items")
                .and_then(Value::as_array)
                .ok_or_else(|| ApiError::validation(meta, "items are required.", "items"))?;
            if items.len() > 1_000 {
                return Err(ApiError::validation(
                    meta,
                    "Reorder payload exceeds 1000 items.",
                    "items",
                ));
            }
            for item in items {
                let hash_id = item
                    .get("hashId")
                    .and_then(Value::as_str)
                    .and_then(|value| value.parse::<Uuid>().ok())
                    .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "items"))?;
                let position = item
                    .get("position")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    .clamp(0, i32::MAX as i64) as i32;
                sqlx::query(
                    "UPDATE menu_categories SET position = $1, updated_by = $2, updated_at = NOW() \
                     WHERE cafe_id = $3 AND hash_id = $4",
                )
                .bind(position)
                .bind(auth.user_id)
                .bind(auth.cafe_id)
                .bind(hash_id)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?;
            }
        }
        ("table_info", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "tables:write", meta)?;
            let hash_id = payload
                .get("hashId")
                .and_then(Value::as_str)
                .and_then(|value| value.parse::<Uuid>().ok())
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let table_no = payload
                .get("tableNo")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty() && value.len() <= 100)
                .ok_or_else(|| {
                    ApiError::validation(
                        meta,
                        "tableNo must contain 1 to 100 characters.",
                        "tableNo",
                    )
                })?;
            let table_label = payload
                .get("tableLabel")
                .and_then(Value::as_str)
                .filter(|value| value.len() <= 100);
            let color = payload
                .get("colorValue")
                .and_then(Value::as_str)
                .filter(|value| value.len() <= 40);
            let position = payload
                .get("sortOrderIndex")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .clamp(0, i32::MAX as i64) as i32;
            let chairs = payload
                .get("nosOfChairs")
                .and_then(Value::as_i64)
                .unwrap_or(2)
                .clamp(1, i32::MAX as i64) as i32;
            let is_active = payload
                .get("isActive")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            sqlx::query(
                r#"
                INSERT INTO table_info
                    (cafe_id, hash_id, table_label, table_no, color_value,
                     sort_order_index, nos_of_chairs, is_active, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
                ON CONFLICT (cafe_id, table_no)
                DO UPDATE SET table_label = EXCLUDED.table_label,
                              color_value = EXCLUDED.color_value,
                              sort_order_index = EXCLUDED.sort_order_index,
                              nos_of_chairs = EXCLUDED.nos_of_chairs,
                              is_active = EXCLUDED.is_active,
                              updated_by = EXCLUDED.updated_by,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(table_label)
            .bind(table_no)
            .bind(color)
            .bind(position)
            .bind(chairs)
            .bind(is_active)
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("table_info", "DELETE") => {
            require_sync_permission(auth, "tables:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "UPDATE table_info SET is_active = FALSE, updated_by = $1, updated_at = NOW() \
                 WHERE cafe_id = $2 AND hash_id = $3",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            sqlx::query(
                "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
                 VALUES ($1, 'table_info', $2) ON CONFLICT DO NOTHING",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("customers", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "customers:write", meta)?;
            let hash_id = payload
                .get("hashId")
                .and_then(Value::as_str)
                .and_then(|value| value.parse::<Uuid>().ok())
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let phone = payload
                .get("phoneNumber")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty() && value.len() <= 30)
                .ok_or_else(|| {
                    ApiError::validation(
                        meta,
                        "phoneNumber must contain 1 to 30 characters.",
                        "phoneNumber",
                    )
                })?;
            let name = payload
                .get("name")
                .and_then(Value::as_str)
                .filter(|value| value.len() <= 150);
            let iso = payload
                .get("isoCode")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty() && value.len() <= 10)
                .unwrap_or("+91");
            let email = payload
                .get("email")
                .and_then(Value::as_str)
                .filter(|value| value.len() <= 200);
            sqlx::query(
                r#"
                INSERT INTO customers
                    (cafe_id, hash_id, name, phone_number, iso_code, email, created_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7)
                ON CONFLICT (cafe_id, phone_number, iso_code)
                DO UPDATE SET name = EXCLUDED.name,
                              email = EXCLUDED.email,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(name)
            .bind(phone)
            .bind(iso)
            .bind(email)
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("customers", "DELETE") => {
            require_sync_permission(auth, "customers:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
                 VALUES ($1, 'customers', $2) ON CONFLICT DO NOTHING",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        _ => {
            return Err(ApiError::conflict(meta));
        }
    }
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    match entity_type {
        "categories" => super::cache::invalidate(&state.redis, auth.cafe_id, "menu").await,
        "customers" => super::cache::invalidate(&state.redis, auth.cafe_id, "customers").await,
        _ => {}
    }
    Ok(())
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/sync/snapshot", get(snapshot))
        .route("/api/v1/sync/batch-mutations", post(batch_mutations))
        .route("/api/v1/sync/orders/batch", post(batch_orders))
        .route("/api/v1/sync/invoices/batch", post(batch_invoices))
        .route("/api/v1/sync/pull", get(pull))
        .route("/api/v1/sync/push", post(push))
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

async fn snapshot(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_sync_permission(&auth, "sync:read", meta)?;
    async fn json_array(
        pool: &sqlx::PgPool,
        cafe_id: i64,
        row_limit: i64,
        meta: RequestMeta,
        table_query: &str,
    ) -> Result<(Value, bool), ApiError> {
        let sql = format!(
            "SELECT COALESCE(json_agg(row_to_json(t)), '[]'::json)::jsonb FROM ({table_query} LIMIT $2) t"
        );
        let raw = sqlx::query_scalar::<_, Value>(&sql)
            .bind(cafe_id)
            .bind(row_limit.saturating_add(1))
            .fetch_one(pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        let mut items = match raw {
            Value::Array(items) => items,
            _ => Vec::new(),
        };
        let truncated = (items.len() as i64) > row_limit;
        if truncated {
            items.truncate(row_limit as usize);
        }
        let transformed = items
            .into_iter()
            .map(transform_snapshot_row)
            .collect::<Vec<_>>();
        Ok((Value::Array(transformed), truncated))
    }
    let row_limit = state.sync_snapshot_row_limit.max(100);
    let mut any_truncated = false;
    let (table_info, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, table_label, capacity, status, position, is_active, created_at, updated_at FROM table_info WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (categories, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, position, is_active, created_at, updated_at FROM menu_categories WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (subcategories, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT s.id, s.hash_id, s.category_id, s.name, s.position, s.is_active, s.created_at, s.updated_at FROM menu_subcategories s JOIN menu_categories c ON c.id = s.category_id WHERE c.cafe_id = $1 ORDER BY s.id ASC",
    )
    .await?;
    any_truncated |= t;
    let (menu_items, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, category_id, subcategory_id, name, description, cost_price, selling_price, is_today_available, is_active, created_at, updated_at FROM menu_items WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (menu_item_variations, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT v.id, v.hash_id, v.menu_item_id, v.name, v.cost_price, v.selling_price, v.is_active, v.created_at, v.updated_at FROM menu_item_variations v JOIN menu_items i ON i.id = v.menu_item_id WHERE i.cafe_id = $1 ORDER BY v.id ASC",
    )
    .await?;
    any_truncated |= t;
    let (customers, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, phone, email, notes, is_active, created_at, updated_at FROM customers WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (inventory, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, item_name, unit, quantity, min_threshold, cost_per_unit, purchase_price, supplier_name, is_active, created_at, updated_at FROM inventory WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (orders, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, order_number, table_id, customer_id, order_type, order_status, subtotal, tax_amount, discount_amount, total_amount, notes, created_at, updated_at FROM orders WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY created_at DESC, id DESC",
    )
    .await?;
    any_truncated |= t;
    let (order_items, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT oi.id, oi.hash_id, oi.order_id, oi.menu_item_id, oi.variation_id, oi.item_name, oi.quantity, oi.unit_price, oi.total_price, oi.notes, oi.created_at, oi.updated_at FROM order_items oi JOIN orders o ON o.id = oi.order_id WHERE oi.cafe_id = $1 AND o.is_deleted = FALSE ORDER BY oi.id ASC",
    )
    .await?;
    any_truncated |= t;
    let (invoices, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, invoice_number, order_id, customer_id, subtotal, tax_amount, discount_amount, total_amount, amount_paid, payment_status, status, created_at, updated_at FROM invoices WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY created_at DESC, id DESC",
    )
    .await?;
    any_truncated |= t;
    let (invoice_items, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT ii.id, ii.hash_id, ii.invoice_id, ii.menu_item_id, ii.item_name, ii.quantity, ii.unit_price, ii.total_price, ii.created_at, ii.updated_at FROM invoice_items ii JOIN invoices i ON i.id = ii.invoice_id WHERE ii.cafe_id = $1 AND i.is_deleted = FALSE ORDER BY ii.id ASC",
    )
    .await?;
    any_truncated |= t;
    let (payment_methods, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, is_active, created_at, updated_at FROM payment_methods WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (payment_modes, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, is_active, created_at, updated_at FROM payment_modes WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (waitlist, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, party_name, party_size, phone, status, notes, created_at, updated_at FROM walk_in_waitlist WHERE cafe_id = $1 ORDER BY created_at DESC, id DESC",
    )
    .await?;
    any_truncated |= t;
    let now = chrono::Utc::now();
    let array_len = |value: &Value| value.as_array().map_or(0, Vec::len);
    Ok(success(
        meta,
        StatusCode::OK,
        "Synchronization snapshot retrieved successfully.",
        serde_json::json!({
            "version": 1,
            "snapshotVersion": "1.0.0",
            "exportedAt": now,
            "serverTimestamp": now,
            "truncated": any_truncated,
            "table_info": table_info,
            "categories": categories,
            "subcategories": subcategories,
            "menu_items": menu_items,
            "menu_item_variations": menu_item_variations,
            "customers": customers,
            "inventory": inventory,
            "orders": orders,
            "order_items": order_items,
            "invoices": invoices,
            "invoice_items": invoice_items,
            "payment_methods": payment_methods,
            "payment_modes": payment_modes,
            "waitlist": waitlist,
            "counts": {
                "tables": array_len(&table_info),
                "menu_items": array_len(&menu_items),
                "customers": array_len(&customers),
                "orders": array_len(&orders),
                "inventory": array_len(&inventory),
                "waitlist": array_len(&waitlist),
            },
            "server_time": now
        }),
    ))
}

async fn batch_mutations(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<BatchMutationsRequest>,
) -> Result<Response, ApiError> {
    require_sync_permission(&auth, "sync:write", meta)?;
    validate_batch_identity(&request.device_id, &request.batch_id, meta)?;
    if request.mutations.is_empty() || request.mutations.len() > 50 {
        return Err(ApiError::validation(
            meta,
            "mutations must contain between 1 and 50 entries.",
            "mutations",
        ));
    }

    let mutation_ids = request
        .mutations
        .iter()
        .map(|mutation| mutation.mutation_id)
        .collect::<Vec<_>>();
    if mutation_ids.iter().any(|id| *id <= 0)
        || mutation_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != mutation_ids.len()
        || request
            .mutations
            .iter()
            .any(|mutation| mutation.entity_type.is_empty() || mutation.entity_type.len() > 80)
    {
        return Err(ApiError::validation(
            meta,
            "Each mutation requires a positive ID and a valid entity type.",
            "mutations",
        ));
    }

    let client_timestamp = request.client_timestamp.to_rfc3339();
    let device_name = request.device_id.clone();
    let batch_id = request.batch_id.clone();
    let mutations_to_apply = request
        .mutations
        .iter()
        .map(|mutation| {
            (
                mutation.mutation_id,
                mutation.entity_type.clone(),
                mutation.operation.clone(),
                mutation.record_hash_id,
                mutation.payload.clone(),
            )
        })
        .collect::<Vec<_>>();
    let mutations = request
        .mutations
        .iter()
        .map(|mutation| {
            let payload = serde_json::json!({
                "mutationId": mutation.mutation_id,
                "createdAt": mutation.created_at,
                "clientTimestamp": client_timestamp,
                "payload": mutation.payload.clone()
            });
            QueueMutation {
                mutation_id: Some(mutation.mutation_id),
                entity_type: mutation.entity_type.clone(),
                operation: mutation.operation.clone(),
                record_hash_id: mutation.record_hash_id,
                payload,
            }
        })
        .collect();
    let is_new_chunk = batch_request(
        state.clone(),
        meta,
        auth.clone(),
        BatchToPersist {
            device_name: device_name.clone(),
            batch_name: batch_id.clone(),
            batch_type: "mutations",
            total_chunks: 1,
            chunk_index: 1,
            mutations,
        },
    )
    .await?;
    let device_row_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM sync_devices WHERE cafe_id = $1 AND device_id = $2",
    )
    .bind(auth.cafe_id)
    .bind(&device_name)
    .fetch_one(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mut processed_mutation_ids = Vec::new();
    let mut failures = Vec::new();
    if is_new_chunk {
        for (mutation_id, entity_type, operation, record_hash_id, payload) in mutations_to_apply {
            match apply_generic_mutation(
                &state,
                meta,
                &auth,
                &entity_type,
                &operation,
                record_hash_id,
                payload,
            )
            .await
            {
                Ok(()) => {
                    processed_mutation_ids.push(mutation_id);
                    update_sync_queue_item(
                        &state,
                        auth.cafe_id,
                        auth.user_id,
                        device_row_id,
                        Some(mutation_id),
                        &batch_id,
                        1,
                        record_hash_id,
                        "COMPLETED",
                        None,
                        meta,
                    )
                    .await?;
                }
                Err(error) => {
                    let (code, message) = error.sync_failure();
                    failures.push(serde_json::json!({
                        "mutationId": mutation_id,
                        "recordHashId": record_hash_id,
                        "code": code,
                        "message": message
                    }));
                    update_sync_queue_item(
                        &state,
                        auth.cafe_id,
                        auth.user_id,
                        device_row_id,
                        Some(mutation_id),
                        &batch_id,
                        1,
                        record_hash_id,
                        "FAILED",
                        Some(message),
                        meta,
                    )
                    .await?;
                }
            }
        }
    } else {
        (processed_mutation_ids, failures, _) =
            load_existing_chunk_results(&state, auth.cafe_id, device_row_id, &batch_id, 1, meta)
                .await?;
    }

    Ok(success(
        meta,
        StatusCode::OK,
        "Synchronization mutations accepted.",
        serde_json::json!({
            "batchId": request.batch_id,
            "totalCount": mutation_ids.len(),
            "successCount": processed_mutation_ids.len(),
            "failureCount": failures.len(),
            "processedMutationIds": processed_mutation_ids,
            "failures": failures
        }),
    ))
}

async fn batch_orders(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ChunkBatchRequest>,
) -> Result<Response, ApiError> {
    batch_chunk(state, meta, auth, request, "orders").await
}

async fn batch_invoices(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ChunkBatchRequest>,
) -> Result<Response, ApiError> {
    batch_chunk(state, meta, auth, request, "invoices").await
}

async fn batch_chunk(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    request: ChunkBatchRequest,
    batch_type: &'static str,
) -> Result<Response, ApiError> {
    require_sync_permission(&auth, "sync:write", meta)?;
    validate_batch_identity(&request.device_id, &request.batch_session_id, meta)?;
    let records = match (batch_type, request.orders, request.invoices) {
        ("orders", Some(records), None) => records,
        ("invoices", None, Some(records)) => records,
        _ => {
            return Err(ApiError::validation(
                meta,
                "The request must contain only the payload array for this batch endpoint.",
                batch_type,
            ));
        }
    };
    if !(1..=1_000).contains(&request.total_chunks)
        || !(1..=request.total_chunks).contains(&request.chunk_index)
        || !(1..=20).contains(&request.batch_size)
        || records.is_empty()
        || records.len() > request.batch_size
        || request.is_last_batch != (request.chunk_index == request.total_chunks)
        || request.mutation_ids.as_ref().is_some_and(|ids| {
            ids.len() != records.len()
                || ids.iter().any(|id| *id <= 0)
                || ids.iter().collect::<std::collections::HashSet<_>>().len() != ids.len()
        })
    {
        return Err(ApiError::validation(
            meta,
            "Chunk metadata or payload count is out of range.",
            "chunkIndex",
        ));
    }

    let mutations = records
        .iter()
        .enumerate()
        .map(|(index, payload)| {
            let record_hash_id = payload
                .get("hashId")
                .and_then(Value::as_str)
                .map(str::parse::<Uuid>)
                .transpose()
                .map_err(|_| {
                    ApiError::validation(meta, "hashId must be a UUID when provided.", "hashId")
                })?;
            if !payload.is_object() {
                return Err(ApiError::validation(
                    meta,
                    "Each batch record must be a JSON object.",
                    batch_type,
                ));
            }
            Ok(QueueMutation {
                mutation_id: request
                    .mutation_ids
                    .as_ref()
                    .and_then(|ids| ids.get(index))
                    .copied(),
                entity_type: batch_type.to_owned(),
                operation: payload
                    .get("syncOperation")
                    .and_then(Value::as_str)
                    .unwrap_or("CREATE")
                    .to_owned(),
                record_hash_id,
                payload: payload.clone(),
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    let batch_session_id = request.batch_session_id.clone();
    let device_name = request.device_id.clone();
    let chunk_index = request.chunk_index;
    let mutation_ids = request.mutation_ids.clone();
    let is_new_chunk = batch_request(
        state.clone(),
        meta,
        auth.clone(),
        BatchToPersist {
            device_name: device_name.clone(),
            batch_name: batch_session_id.clone(),
            batch_type,
            total_chunks: request.total_chunks,
            chunk_index,
            mutations,
        },
    )
    .await?;

    let device_row_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM sync_devices WHERE cafe_id = $1 AND device_id = $2",
    )
    .bind(auth.cafe_id)
    .bind(&device_name)
    .fetch_one(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mut processed_mutation_ids = Vec::new();
    let mut failures = Vec::new();
    let mut processed_record_hash_ids = Vec::new();
    if is_new_chunk {
        for (index, payload) in records.iter().enumerate() {
            let mutation_id = mutation_ids
                .as_ref()
                .and_then(|ids| ids.get(index))
                .copied();
            let record_hash_id = payload
                .get("hashId")
                .and_then(Value::as_str)
                .and_then(|value| value.parse::<Uuid>().ok());
            let operation = payload
                .get("syncOperation")
                .and_then(Value::as_str)
                .unwrap_or("CREATE");
            let result = if batch_type == "orders" {
                let mut order_payload = payload.clone();
                if let Some(object) = order_payload.as_object_mut() {
                    object.remove("syncOperation");
                }
                super::orders::apply_offline_order(
                    state.clone(),
                    meta,
                    auth.clone(),
                    operation,
                    order_payload,
                )
                .await
                .map(Some)
            } else {
                let mut invoice_payload = payload.clone();
                if let Some(object) = invoice_payload.as_object_mut() {
                    object.remove("syncOperation");
                }
                super::financial::apply_offline_invoice(
                    state.clone(),
                    meta,
                    auth.clone(),
                    operation,
                    invoice_payload,
                )
                .await
                .map(Some)
            };
            match result {
                Ok(hash_id) => {
                    if let Some(hash_id) = hash_id {
                        processed_record_hash_ids.push(hash_id);
                    }
                    if let Some(mutation_id) = mutation_id {
                        processed_mutation_ids.push(mutation_id);
                    }
                    update_sync_queue_item(
                        &state,
                        auth.cafe_id,
                        auth.user_id,
                        device_row_id,
                        mutation_id,
                        &batch_session_id,
                        chunk_index,
                        record_hash_id,
                        "COMPLETED",
                        None,
                        meta,
                    )
                    .await?;
                }
                Err(error) => {
                    let (code, message) = error.sync_failure();
                    failures.push(build_batch_failure_entry(
                        mutation_id,
                        index,
                        record_hash_id,
                        code,
                        message,
                    ));
                    update_sync_queue_item(
                        &state,
                        auth.cafe_id,
                        auth.user_id,
                        device_row_id,
                        mutation_id,
                        &batch_session_id,
                        chunk_index,
                        record_hash_id,
                        "FAILED",
                        Some(message),
                        meta,
                    )
                    .await?;
                }
            }
        }
    } else {
        (processed_mutation_ids, failures, processed_record_hash_ids) =
            load_existing_chunk_results(
                &state,
                auth.cafe_id,
                device_row_id,
                &batch_session_id,
                chunk_index,
                meta,
            )
            .await?;
    }

    let mut response_data = serde_json::json!({
        "statusCode": 200,
        "batchSessionId": batch_session_id,
        "chunkIndex": chunk_index,
        "committedCount": records.len(),
        "successCount": processed_mutation_ids.len(),
        "failureCount": failures.len(),
        "processedMutationIds": processed_mutation_ids,
        "failures": failures,
    });
    response_data[if batch_type == "orders" {
        "processedOrderHashIds"
    } else {
        "processedInvoiceHashIds"
    }] = serde_json::to_value(processed_record_hash_ids)
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Synchronization chunk accepted.",
        response_data,
    ))
}

async fn batch_request(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    batch: BatchToPersist,
) -> Result<bool, ApiError> {
    let BatchToPersist {
        device_name,
        batch_name,
        batch_type,
        total_chunks,
        chunk_index,
        mutations,
    } = batch;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let device_id = sqlx::query_scalar::<_, i64>(
        r#"
        INSERT INTO sync_devices (cafe_id, device_id, user_id, last_seen_at)
        VALUES ($1, $2, $3, NOW())
        ON CONFLICT (cafe_id, device_id)
        DO UPDATE SET last_seen_at = NOW(), user_id = EXCLUDED.user_id
        RETURNING id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&device_name)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        r#"
        INSERT INTO sync_batches
            (cafe_id, device_id, batch_id, batch_type, total_chunks, received_chunks)
        VALUES ($1, $2, $3, $4, $5, '{}')
        ON CONFLICT (cafe_id, device_id, batch_id) DO NOTHING
        "#,
    )
    .bind(auth.cafe_id)
    .bind(device_id)
    .bind(&batch_name)
    .bind(batch_type)
    .bind(total_chunks)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let (batch_row_id, saved_type, saved_total_chunks, received_chunks) =
        sqlx::query_as::<_, (i64, String, i32, Vec<i32>)>(
            r#"
            SELECT id, batch_type, total_chunks, received_chunks
            FROM sync_batches
            WHERE cafe_id = $1 AND device_id = $2 AND batch_id = $3
            FOR UPDATE
            "#,
        )
        .bind(auth.cafe_id)
        .bind(device_id)
        .bind(&batch_name)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    if saved_type != batch_type || saved_total_chunks != total_chunks {
        return Err(ApiError::conflict(meta));
    }
    let is_new_chunk = !received_chunks.contains(&chunk_index);
    if is_new_chunk {
        let mut updated_chunks = received_chunks;
        updated_chunks.push(chunk_index);
        for mutation in mutations {
            let allowed_op = matches!(
                mutation.operation.as_str(),
                "CREATE" | "UPDATE" | "DELETE" | "REORDER"
            ) || (mutation.entity_type == "invoices"
                && matches!(mutation.operation.as_str(), "VOID" | "REFUND"));
            if !allowed_op {
                return Err(ApiError::validation(
                    meta,
                    "operation must be CREATE, UPDATE, DELETE, REORDER, or VOID/REFUND for invoices.",
                    "operation",
                ));
            }
            sqlx::query(
                r#"
                INSERT INTO sync_queue
                    (cafe_id, entity_type, operation, record_hash_id, payload,
                     source_device_id, source_batch_id, source_chunk_index,
                     source_mutation_id, status, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9,
                        'PENDING', $10, $10)
                ON CONFLICT DO NOTHING
                "#,
            )
            .bind(auth.cafe_id)
            .bind(mutation.entity_type)
            .bind(mutation.operation)
            .bind(mutation.record_hash_id)
            .bind(mutation.payload)
            .bind(device_id)
            .bind(&batch_name)
            .bind(chunk_index)
            .bind(mutation.mutation_id)
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        let completed = updated_chunks.len() >= total_chunks as usize;
        sqlx::query(
            r#"
            UPDATE sync_batches
            SET received_chunks = $2,
                state = CASE WHEN $3 THEN 'completed' ELSE 'processing' END,
                updated_at = NOW()
            WHERE id = $1
            "#,
        )
        .bind(batch_row_id)
        .bind(updated_chunks)
        .bind(completed)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        insert_audit_event(
            &mut transaction,
            auth.cafe_id,
            Some(auth.user_id),
            "sync.batch_received",
            "sync_batch",
            None,
            meta,
        )
        .await?;
    }
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(is_new_chunk)
}

async fn load_existing_chunk_results(
    state: &AppState,
    cafe_id: i64,
    device_row_id: i64,
    batch_id: &str,
    chunk_index: i32,
    meta: RequestMeta,
) -> Result<(Vec<i64>, Vec<Value>, Vec<Uuid>), ApiError> {
    let rows = sqlx::query_as::<_, (Option<i64>, Option<Uuid>, String, Option<String>)>(
        r#"
        SELECT source_mutation_id, record_hash_id, status, last_error
        FROM sync_queue
        WHERE cafe_id = $1
          AND source_device_id = $2
          AND source_batch_id = $3
          AND source_chunk_index = $4
        ORDER BY id ASC
        "#,
    )
    .bind(cafe_id)
    .bind(device_row_id)
    .bind(batch_id)
    .bind(chunk_index)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mut processed_mutation_ids = Vec::new();
    let mut failures = Vec::new();
    let mut processed_record_hash_ids = Vec::new();
    for (mutation_id, record_hash_id, status, last_error) in rows {
        if status == "COMPLETED" {
            if let Some(id) = mutation_id {
                processed_mutation_ids.push(id);
            }
            if let Some(hash_id) = record_hash_id {
                processed_record_hash_ids.push(hash_id);
            }
        } else if status == "FAILED"
            && let Some(id) = mutation_id
        {
            failures.push(serde_json::json!({
                "mutationId": id,
                "recordHashId": record_hash_id,
                "code": "SYNC_APPLY_FAILED",
                "message": last_error.unwrap_or_else(|| "Mutation failed.".to_owned()),
            }));
        }
    }
    Ok((processed_mutation_ids, failures, processed_record_hash_ids))
}

#[allow(clippy::too_many_arguments)]
async fn update_sync_queue_item(
    state: &AppState,
    cafe_id: i64,
    user_id: i64,
    device_id: i64,
    mutation_id: Option<i64>,
    batch_id: &str,
    chunk_index: i32,
    record_hash_id: Option<Uuid>,
    status: &str,
    last_error: Option<&str>,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let result = sqlx::query(
        r#"
        UPDATE sync_queue
        SET status = $6,
            last_error = $7,
            last_attempt_at = NOW(),
            retry_count = retry_count + CASE WHEN $6 = 'FAILED' THEN 1 ELSE 0 END,
            updated_by = $2
        WHERE cafe_id = $1 AND source_device_id = $3
          AND (
              source_mutation_id = $4
              OR (
                  $4::BIGINT IS NULL
                  AND source_batch_id = $5
                  AND source_chunk_index = $8
                  AND record_hash_id IS NOT DISTINCT FROM $9
              )
          )
        "#,
    )
    .bind(cafe_id)
    .bind(user_id)
    .bind(device_id)
    .bind(mutation_id)
    .bind(batch_id)
    .bind(status)
    .bind(last_error)
    .bind(chunk_index)
    .bind(record_hash_id)
    .execute(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if result.rows_affected() == 0 {
        return Err(ApiError::internal(
            meta,
            std::io::Error::other("sync queue receipt was not persisted"),
        ));
    }
    Ok(())
}

async fn pull(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<DeviceQuery>,
) -> Result<Response, ApiError> {
    require_sync_permission(&auth, "sync:read", meta)?;
    let cursor = query.cursor.unwrap_or_else(|| {
        chrono::DateTime::<chrono::Utc>::from_timestamp(-1, 0).unwrap_or_else(chrono::Utc::now)
    });
    let rows = if let Some(entity_type) = &query._entity_type {
        sqlx::query(
            r#"
            SELECT id, entity_type, operation, record_hash_id, payload,
                   created_at, retry_count, status
            FROM sync_queue
            WHERE cafe_id = $1 AND created_at > $2 AND entity_type = $3
            ORDER BY created_at ASC
            LIMIT 500
            "#,
        )
        .bind(auth.cafe_id)
        .bind(cursor)
        .bind(entity_type)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
    } else {
        sqlx::query(
            r#"
            SELECT id, entity_type, operation, record_hash_id, payload,
                   created_at, retry_count, status
            FROM sync_queue
            WHERE cafe_id = $1 AND created_at > $2
            ORDER BY created_at ASC
            LIMIT 500
            "#,
        )
        .bind(auth.cafe_id)
        .bind(cursor)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
    };
    let items = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "id": row.try_get::<i64, _>("id")?,
                "entity_type": row.try_get::<String, _>("entity_type")?,
                "operation": row.try_get::<String, _>("operation")?,
                "record_hash_id": row.try_get::<Option<Uuid>, _>("record_hash_id")?,
                "payload": row.try_get::<Value, _>("payload")?,
                "created_at": row.try_get::<chrono::DateTime<chrono::Utc>, _>("created_at")?,
                "status": row.try_get::<String, _>("status")?
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    let tombstones = if let Some(entity_type) = &query._entity_type {
        sqlx::query(
            r#"
            SELECT entity_type, record_hash_id, deleted_at
            FROM sync_tombstones
            WHERE cafe_id = $1 AND deleted_at > $2 AND entity_type = $3
            ORDER BY deleted_at ASC
            LIMIT 500
            "#,
        )
        .bind(auth.cafe_id)
        .bind(cursor)
        .bind(entity_type)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
    } else {
        sqlx::query(
            r#"
            SELECT entity_type, record_hash_id, deleted_at
            FROM sync_tombstones
            WHERE cafe_id = $1 AND deleted_at > $2
            ORDER BY deleted_at ASC
            LIMIT 500
            "#,
        )
        .bind(auth.cafe_id)
        .bind(cursor)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
    };
    let tombstone_items = tombstones
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "entity_type": row.try_get::<String, _>("entity_type")?,
                "record_hash_id": row.try_get::<Uuid, _>("record_hash_id")?,
                "deleted_at": row.try_get::<chrono::DateTime<chrono::Utc>, _>("deleted_at")?
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Incremental synchronization data retrieved successfully.",
        serde_json::json!({
            "items": items,
            "tombstones": tombstone_items,
            "cursor": chrono::Utc::now(),
            "server_time": chrono::Utc::now()
        }),
    ))
}

async fn push(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<PushRequest>,
) -> Result<Response, ApiError> {
    require_sync_permission(&auth, "sync:write", meta)?;
    if request.device_id.is_empty() || request.device_id.len() > 160 {
        return Err(ApiError::validation(
            meta,
            "device_id must contain 1 to 160 characters.",
            "device_id",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let device_id = sqlx::query_scalar::<_, i64>(
        r#"
        INSERT INTO sync_devices (cafe_id, device_id, user_id, last_seen_at)
        VALUES ($1, $2, $3, NOW())
        ON CONFLICT (cafe_id, device_id)
        DO UPDATE SET last_seen_at = NOW()
        RETURNING id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.device_id)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    for mutation in request.mutations {
        let allowed_op = matches!(
            mutation.operation.as_str(),
            "CREATE" | "UPDATE" | "DELETE" | "REORDER"
        ) || (mutation.entity_type == "invoices"
            && matches!(mutation.operation.as_str(), "VOID" | "REFUND"));
        if !allowed_op {
            return Err(ApiError::validation(
                meta,
                "operation must be CREATE, UPDATE, DELETE, REORDER, or VOID/REFUND for invoices.",
                "operation",
            ));
        }
        sqlx::query(
            r#"
            INSERT INTO sync_queue
                (cafe_id, entity_type, operation, record_hash_id, payload,
                 status, created_by, updated_by)
            VALUES ($1, $2, $3, $4, $5, 'PENDING', $6, $6)
            "#,
        )
        .bind(auth.cafe_id)
        .bind(mutation.entity_type)
        .bind(mutation.operation)
        .bind(mutation.record_hash_id)
        .bind(mutation.payload)
        .bind(auth.user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "sync.push_received",
        "sync_device",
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
        StatusCode::ACCEPTED,
        "Offline mutations queued for synchronization.",
        serde_json::json!({"device_row_id": device_id}),
    ))
}

fn validate_batch_identity(
    device_id: &str,
    batch_id: &str,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if device_id.trim().is_empty() || device_id.len() > 160 {
        return Err(ApiError::validation(
            meta,
            "deviceId must contain 1 to 160 characters.",
            "deviceId",
        ));
    }
    if batch_id.trim().is_empty() || batch_id.len() > 160 {
        return Err(ApiError::validation(
            meta,
            "The batch identifier must contain 1 to 160 characters.",
            "batchId",
        ));
    }
    Ok(())
}

fn require_sync_permission(
    auth: &AuthContext,
    permission: &str,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if auth.has_permission(permission) {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

#[cfg(test)]
mod tests {
    use super::{BatchMutationsRequest, ChunkBatchRequest};

    #[test]
    fn deserializes_flutter_batch_mutation_contract() {
        let request: BatchMutationsRequest = serde_json::from_value(serde_json::json!({
            "cafeId": "coozy_cafe_main",
            "deviceId": "pos_terminal_01",
            "batchId": "batch_123",
            "clientTimestamp": "2025-01-01T12:00:00Z",
            "mutations": [{
                "mutationId": 42,
                "entityType": "categories",
                "operation": "CREATE",
                "recordHashId": "b9ac86ed-28ee-4a0b-bca3-641f0a8f48f0",
                "createdAt": "2025-01-01T11:59:00Z",
                "payload": {"name": "Drinks"}
            }]
        }))
        .expect("Flutter batch mutation JSON should deserialize");

        assert_eq!(request.device_id, "pos_terminal_01");
        assert_eq!(request.mutations[0].mutation_id, 42);
        assert_eq!(request.mutations[0].entity_type, "categories");
    }

    #[test]
    fn deserializes_flutter_order_chunk_contract() {
        let request: ChunkBatchRequest = serde_json::from_value(serde_json::json!({
            "cafeId": "coozy_cafe_main",
            "deviceId": "pos_terminal_01",
            "batchSessionId": "ord_sync_123",
            "chunkIndex": 1,
            "totalChunks": 1,
            "batchSize": 20,
            "isLastBatch": true,
            "orders": [{"hashId": "b9ac86ed-28ee-4a0b-bca3-641f0a8f48f0"}]
        }))
        .expect("Flutter order chunk JSON should deserialize");

        assert_eq!(request.batch_session_id, "ord_sync_123");
        assert_eq!(request.chunk_index, 1);
        assert_eq!(request.total_chunks, 1);
        assert_eq!(request.orders.expect("orders should be present").len(), 1);
    }
}

fn transform_snapshot_row(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (key, val) in map {
                if matches!(key.as_str(), "cafe_id" | "created_by" | "updated_by") {
                    continue;
                }
                out.insert(super::validation::snake_to_camel_key(&key), val);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn build_batch_failure_entry(
    mutation_id: Option<i64>,
    index: usize,
    record_hash_id: Option<Uuid>,
    code: &'static str,
    message: &'static str,
) -> Value {
    serde_json::json!({
        "mutationId": mutation_id,
        "index": index,
        "recordHashId": record_hash_id,
        "code": code,
        "message": message,
    })
}

#[cfg(test)]
mod sync_hardening_tests {
    use super::{build_batch_failure_entry, transform_snapshot_row};
    use uuid::Uuid;

    #[test]
    fn transform_snapshot_row_strips_audit_cols_and_camel_cases() {
        let input = serde_json::json!({
            "id": 7,
            "hash_id": "00000000-0000-4000-8000-000000000001",
            "cafe_id": 99,
            "created_by": 1,
            "updated_by": 2,
            "table_label": "T1",
            "category_id": 3
        });
        let output = transform_snapshot_row(input);
        let obj = output.as_object().expect("transformed row is object");
        assert!(obj.get("cafe_id").is_none());
        assert!(obj.get("cafeId").is_none());
        assert!(obj.get("createdBy").is_none());
        assert!(obj.get("updatedBy").is_none());
        assert_eq!(obj.get("id").and_then(|v| v.as_i64()), Some(7));
        assert!(obj.get("hashId").is_some());
        assert_eq!(obj.get("tableLabel").and_then(|v| v.as_str()), Some("T1"));
        assert_eq!(obj.get("categoryId").and_then(|v| v.as_i64()), Some(3));
    }

    #[test]
    fn build_batch_failure_entry_works_without_mutation_id() {
        let hash = Uuid::new_v4();
        let entry = build_batch_failure_entry(None, 3, Some(hash), "VALIDATION_ERROR", "bad row");
        assert_eq!(entry.get("index").and_then(|v| v.as_u64()), Some(3));
        assert!(entry.get("mutationId").is_some_and(|v| v.is_null()));
        assert_eq!(
            entry.get("code").and_then(|v| v.as_str()),
            Some("VALIDATION_ERROR")
        );
    }
}
