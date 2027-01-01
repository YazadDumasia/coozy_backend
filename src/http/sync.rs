use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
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
#[serde(rename_all = "camelCase")]
struct DeviceQuery {
    #[serde(alias = "device_id", alias = "deviceId")]
    _device_id: Option<String>,
    #[serde(alias = "entity_type", alias = "entityType")]
    _entity_type: Option<String>,
    #[serde(alias = "entity_types", alias = "entityTypes")]
    entity_types: Option<String>,
    #[serde(alias = "since")]
    cursor: Option<DateTime<Utc>>,
    #[serde(alias = "cursor_id")]
    cursor_id: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConflictsQuery {
    state: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolveConflictRequest {
    resolution: String,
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
    #[serde(alias = "activityLogs", alias = "user_activity_logs")]
    activity_logs: Option<Vec<Value>>,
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

pub(super) fn normalize_entity_type(raw: &str) -> &str {
    match raw.trim() {
        "categories" | "menuCategories" | "menu_categories" => "categories",
        "subcategories" | "menuSubcategories" | "menu_subcategories" => "subcategories",
        "menu_items" | "menuItems" => "menu_items",
        "menu_item_variations" | "menuItemVariations" => "menu_item_variations",
        "table_info" | "tables" | "tableInfo" => "table_info",
        "customers" => "customers",
        "inventory" => "inventory",
        "waitlist" | "walkInWaitlist" | "walk_in_waitlist" => "waitlist",
        "reservations" => "reservations",
        "employees" => "employees",
        "attendance" => "attendance",
        "leaves" => "leaves",
        "expenditure_categories" | "expenditureCategories" => "expenditure_categories",
        "expenditures" => "expenditures",
        "recipes" => "recipes",
        "menu_recipes" | "menuRecipes" => "menu_recipes",
        "combos" => "combos",
        "combo_items" | "comboItems" => "combo_items",
        "taxes" => "taxes",
        "discounts" => "discounts",
        "extra_charges" | "extraCharges" => "extra_charges",
        "payment_modes" | "paymentModes" => "payment_modes",
        "payment_methods" | "paymentMethods" => "payment_methods",
        "stock_thresholds" | "stockThresholds" => "stock_thresholds",
        "stock_alerts" | "stockAlerts" => "stock_alerts",
        "customer_loyalty" | "customerLoyalty" => "customer_loyalty",
        "app_settings" | "appSettings" => "app_settings",
        "business_profiles" | "businessProfiles" => "business_profiles",
        "orders" => "orders",
        "order_items" | "orderItems" => "order_items",
        "invoices" => "invoices",
        "invoice_items" | "invoiceItems" => "invoice_items",
        "user_activity_logs" | "userActivityLogs" | "activity_logs" => "user_activity_logs",
        other => other,
    }
}

fn json_uuid(payload: &Value, keys: &[&str]) -> Option<Uuid> {
    keys.iter()
        .find_map(|key| payload.get(*key).and_then(Value::as_str))
        .and_then(|s| s.parse::<Uuid>().ok())
}

fn json_str<'a>(payload: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| payload.get(*key).and_then(Value::as_str))
        .map(str::trim)
}

fn json_bool(payload: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| payload.get(*key).and_then(Value::as_bool))
}

fn json_i32(payload: &Value, keys: &[&str]) -> Option<i32> {
    keys.iter()
        .find_map(|key| payload.get(*key).and_then(Value::as_i64))
        .and_then(|v| i32::try_from(v).ok())
}

fn json_decimal(payload: &Value, keys: &[&str]) -> Option<Decimal> {
    keys.iter().find_map(|key| {
        payload
            .get(*key)
            .and_then(|v| serde_json::from_value::<Decimal>(v.clone()).ok())
    })
}

fn json_datetime(payload: &Value, keys: &[&str]) -> Option<DateTime<Utc>> {
    keys.iter()
        .find_map(|key| payload.get(*key).and_then(Value::as_str))
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn is_stale_client_update(client_base_ts: Option<DateTime<Utc>>, server_ts: DateTime<Utc>) -> bool {
    client_base_ts.is_some_and(|client_ts| server_ts > client_ts)
}

async fn check_optimistic_conflict(
    state: &AppState,
    cafe_id: i64,
    device_id: Option<i64>,
    entity_type: &str,
    record_hash_id: Option<Uuid>,
    payload: &Value,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let Some(base_ts) = json_datetime(payload, &["baseUpdatedAt", "clientUpdatedAt", "updatedAt"])
    else {
        return Ok(());
    };
    let Some(hash_id) = record_hash_id.or_else(|| json_uuid(payload, &["hashId", "hash_id"]))
    else {
        return Ok(());
    };
    let (table_name, ts_col): (&str, &str) = match entity_type {
        "categories" => ("menu_categories", "updated_at"),
        "subcategories" => ("menu_subcategories", "updated_at"),
        "menu_items" => ("menu_items", "updated_at"),
        "menu_item_variations" => ("menu_item_variations", "updated_at"),
        "table_info" => ("table_info", "updated_at"),
        "customers" => ("customers", "updated_at"),
        "inventory" => ("inventory", "updated_at"),
        "reservations" => ("reservations", "updated_at"),
        "employees" => ("employees", "updated_at"),
        "expenditure_categories" => ("expenditure_categories", "updated_at"),
        "expenditures" => ("expenditures", "updated_at"),
        "recipes" => ("recipes", "updated_at"),
        "combos" => ("combos", "modification_date"),
        "taxes" => ("taxes", "updated_at"),
        "discounts" => ("discounts", "updated_at"),
        "extra_charges" => ("extra_charges", "updated_at"),
        "payment_modes" => ("payment_modes", "updated_at"),
        "payment_methods" => ("payment_methods", "updated_at"),
        "stock_thresholds" => ("stock_thresholds", "modified_date"),
        "app_settings" => ("app_settings", "updated_at"),
        _ => return Ok(()),
    };
    let sql = format!(
        "SELECT {ts_col} AS server_ts, row_to_json(t)::jsonb AS row_json \
         FROM {table_name} t WHERE t.cafe_id = $1 AND t.hash_id = $2"
    );
    let existing = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(hash_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(row) = existing {
        let server_ts: DateTime<Utc> = row
            .try_get("server_ts")
            .map_err(|error| ApiError::internal(meta, error))?;
        if is_stale_client_update(Some(base_ts), server_ts) {
            let server_payload: Value = row
                .try_get("row_json")
                .map_err(|error| ApiError::internal(meta, error))?;
            let _ = sqlx::query(
                r#"
                INSERT INTO sync_conflicts
                    (cafe_id, device_id, entity_type, record_hash_id,
                     client_payload, server_payload, conflict_state)
                VALUES ($1, $2, $3, $4, $5, $6, 'open')
                "#,
            )
            .bind(cafe_id)
            .bind(device_id)
            .bind(entity_type)
            .bind(hash_id)
            .bind(payload)
            .bind(transform_snapshot_row(server_payload))
            .execute(&state.pool)
            .await;
            return Err(ApiError::conflict(meta));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn apply_generic_mutation_inner(
    state: &AppState,
    meta: RequestMeta,
    auth: &AuthContext,
    device_id: Option<i64>,
    force_overwrite: bool,
    entity_type: &str,
    operation: &str,
    record_hash_id: Option<Uuid>,
    payload: Value,
) -> Result<(), ApiError> {
    require_sync_permission(auth, "sync:write", meta)?;
    let entity = normalize_entity_type(entity_type);
    if matches!(entity, "orders" | "invoices") {
        if entity == "orders" {
            super::orders::apply_offline_order(
                state.clone(),
                meta,
                auth.clone(),
                operation,
                payload,
            )
            .await?;
        } else {
            super::financial::apply_offline_invoice(
                state.clone(),
                meta,
                auth.clone(),
                operation,
                payload,
            )
            .await?;
        }
        return Ok(());
    }

    if !force_overwrite && matches!(operation, "CREATE" | "UPDATE") {
        check_optimistic_conflict(
            state,
            auth.cafe_id,
            device_id,
            entity,
            record_hash_id,
            &payload,
            meta,
        )
        .await?;
    }

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    match (entity, operation) {
        ("categories", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = json_str(&payload, &["name"])
                .filter(|v| !v.is_empty() && v.len() <= 150)
                .ok_or_else(|| {
                    ApiError::validation(meta, "name must contain 1 to 150 characters.", "name")
                })?;
            let is_active = json_bool(&payload, &["isActive", "is_active"]).unwrap_or(true);
            let requested_position = json_i32(&payload, &["position"]).map(|v| v.max(0));
            let existing_position = sqlx::query_scalar::<_, i32>(
                "SELECT position FROM menu_categories \
                 WHERE cafe_id = $1 AND is_deleted = FALSE AND (hash_id = $2 OR name = $3) \
                 ORDER BY (hash_id = $2) DESC LIMIT 1 FOR UPDATE",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(name)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            let position = match (existing_position, requested_position) {
                (_, Some(v)) => v,
                (Some(existing), None) => existing,
                (None, None) => {
                    super::menu::normalize_and_next_category_position(
                        &mut transaction,
                        auth.cafe_id,
                        auth.user_id,
                        meta,
                    )
                    .await?
                }
            };
            let updated = sqlx::query(
                "UPDATE menu_categories SET name = $1, is_active = $2, position = $3, is_deleted = FALSE, updated_by = $4, updated_at = NOW() \
                 WHERE cafe_id = $5 AND hash_id = $6",
            )
            .bind(name)
            .bind(is_active)
            .bind(position)
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if updated.rows_affected() == 0 {
                sqlx::query(
                    r#"
                    INSERT INTO menu_categories
                        (cafe_id, hash_id, name, is_active, position, is_deleted, created_by, updated_by)
                    VALUES ($1, $2, $3, $4, $5, FALSE, $6, $6)
                    ON CONFLICT (cafe_id, name) WHERE is_deleted = FALSE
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
        }
        ("categories", "DELETE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            let deleted = sqlx::query(
                "UPDATE menu_categories SET is_active = FALSE, is_deleted = TRUE, updated_by = $1, updated_at = NOW() \
                 WHERE cafe_id = $2 AND hash_id = $3 AND is_deleted = FALSE \
                 RETURNING position",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if let Some(row) = deleted {
                let removed_position: i32 = row
                    .try_get("position")
                    .map_err(|error| ApiError::internal(meta, error))?;
                super::menu::compact_category_scope_after_removal(
                    &mut transaction,
                    auth.cafe_id,
                    removed_position,
                    auth.user_id,
                    meta,
                )
                .await?;
            }
            record_tombstone_tx(&mut transaction, auth.cafe_id, "categories", hash_id, meta)
                .await?;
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
            for (idx, item) in items.iter().enumerate() {
                let hash_id = json_uuid(item, &["hashId", "hash_id"])
                    .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "items"))?;
                let position = json_i32(item, &["position"]).unwrap_or(idx as i32).max(0);
                sqlx::query(
                    "UPDATE menu_categories SET position = $1, updated_by = $2, updated_at = NOW() \
                     WHERE cafe_id = $3 AND hash_id = $4 AND is_deleted = FALSE",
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
        ("subcategories", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = json_str(&payload, &["name"])
                .filter(|v| !v.is_empty() && v.len() <= 150)
                .ok_or_else(|| {
                    ApiError::validation(meta, "name must contain 1 to 150 characters.", "name")
                })?;
            let category_id = if let Some(cat_hash) =
                json_uuid(&payload, &["categoryHashId", "category_hash_id"])
            {
                sqlx::query_scalar::<_, i64>(
                    "SELECT id FROM menu_categories WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
                )
                .bind(cat_hash)
                .bind(auth.cafe_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?
                .ok_or_else(|| ApiError::validation(meta, "categoryHashId is not valid.", "categoryHashId"))?
            } else if let Some(cid) = payload
                .get("categoryId")
                .or_else(|| payload.get("category_id"))
                .and_then(Value::as_i64)
            {
                sqlx::query_scalar::<_, i64>(
                    "SELECT id FROM menu_categories WHERE id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
                )
                .bind(cid)
                .bind(auth.cafe_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?
                .ok_or_else(|| ApiError::validation(meta, "categoryId is not valid.", "categoryId"))?
            } else {
                return Err(ApiError::validation(
                    meta,
                    "categoryHashId or categoryId is required.",
                    "categoryHashId",
                ));
            };
            let is_active = json_bool(&payload, &["isActive", "is_active"]).unwrap_or(true);
            let requested_position = json_i32(&payload, &["position"]).map(|v| v.max(0));
            let existing_sub = sqlx::query(
                "SELECT category_id, position FROM menu_subcategories \
                 WHERE cafe_id = $1 AND is_deleted = FALSE AND (hash_id = $2 OR (category_id = $3 AND name = $4)) \
                 ORDER BY (hash_id = $2) DESC LIMIT 1 FOR UPDATE",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(category_id)
            .bind(name)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            let position = if let Some(existing_row) = existing_sub {
                let existing_cat: i64 = existing_row
                    .try_get("category_id")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let existing_pos: i32 = existing_row
                    .try_get("position")
                    .map_err(|error| ApiError::internal(meta, error))?;
                if existing_cat != category_id {
                    super::menu::compact_subcategory_scope_after_removal(
                        &mut transaction,
                        auth.cafe_id,
                        existing_cat,
                        existing_pos,
                        auth.user_id,
                        meta,
                    )
                    .await?;
                    match requested_position {
                        Some(v) => v,
                        None => {
                            super::menu::normalize_and_next_subcategory_position(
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
                    requested_position.unwrap_or(existing_pos)
                }
            } else {
                match requested_position {
                    Some(v) => v,
                    None => {
                        super::menu::normalize_and_next_subcategory_position(
                            &mut transaction,
                            auth.cafe_id,
                            category_id,
                            auth.user_id,
                            meta,
                        )
                        .await?
                    }
                }
            };
            let updated = sqlx::query(
                "UPDATE menu_subcategories SET name = $1, category_id = $2, is_active = $3, position = $4, is_deleted = FALSE, updated_by = $5, updated_at = NOW() \
                 WHERE cafe_id = $6 AND hash_id = $7",
            )
            .bind(name)
            .bind(category_id)
            .bind(is_active)
            .bind(position)
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if updated.rows_affected() == 0 {
                sqlx::query(
                    r#"
                    INSERT INTO menu_subcategories
                        (cafe_id, hash_id, category_id, name, is_active, position, is_deleted, created_by, updated_by)
                    VALUES ($1, $2, $3, $4, $5, $6, FALSE, $7, $7)
                    ON CONFLICT (category_id, name) WHERE is_deleted = FALSE
                    DO UPDATE SET is_active = EXCLUDED.is_active,
                                  position = EXCLUDED.position,
                                  updated_by = EXCLUDED.updated_by,
                                  updated_at = NOW()
                    "#,
                )
                .bind(auth.cafe_id)
                .bind(hash_id)
                .bind(category_id)
                .bind(name)
                .bind(is_active)
                .bind(position)
                .bind(auth.user_id)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?;
            }
        }
        ("subcategories", "DELETE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            let deleted = sqlx::query(
                "UPDATE menu_subcategories SET is_active = FALSE, is_deleted = TRUE, updated_by = $1, updated_at = NOW() \
                 WHERE cafe_id = $2 AND hash_id = $3 AND is_deleted = FALSE \
                 RETURNING category_id, position",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if let Some(row) = deleted {
                let category_id: i64 = row
                    .try_get("category_id")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let removed_position: i32 = row
                    .try_get("position")
                    .map_err(|error| ApiError::internal(meta, error))?;
                super::menu::compact_subcategory_scope_after_removal(
                    &mut transaction,
                    auth.cafe_id,
                    category_id,
                    removed_position,
                    auth.user_id,
                    meta,
                )
                .await?;
            }
            record_tombstone_tx(
                &mut transaction,
                auth.cafe_id,
                "subcategories",
                hash_id,
                meta,
            )
            .await?;
        }
        ("subcategories", "REORDER") => {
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
            for (idx, item) in items.iter().enumerate() {
                let hash_id = json_uuid(item, &["hashId", "hash_id"])
                    .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "items"))?;
                let position = json_i32(item, &["position"]).unwrap_or(idx as i32).max(0);
                sqlx::query(
                    "UPDATE menu_subcategories SET position = $1, updated_by = $2, updated_at = NOW() \
                     WHERE cafe_id = $3 AND hash_id = $4 AND is_deleted = FALSE",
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
        ("menu_items", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = json_str(&payload, &["name"])
                .filter(|v| !v.is_empty() && v.len() <= 255)
                .ok_or_else(|| {
                    ApiError::validation(meta, "name must contain 1 to 255 characters.", "name")
                })?;
            let food_type = json_str(&payload, &["foodType", "food_type"])
                .filter(|v| !v.is_empty())
                .unwrap_or("veg");
            if food_type.chars().count() > 50 {
                return Err(ApiError::validation(
                    meta,
                    "foodType must contain at most 50 characters.",
                    "foodType",
                ));
            }
            let selling_price = json_decimal(&payload, &["sellingPrice", "selling_price"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let cost_price = json_decimal(&payload, &["costPrice", "cost_price"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let stock_quantity = json_decimal(&payload, &["stockQuantity", "stock_quantity"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let duration = json_i32(&payload, &["duration"]).unwrap_or(15).max(0);
            let duration_seconds = json_i32(&payload, &["durationSeconds", "duration_seconds"])
                .map(|s| s.clamp(0, 59));
            let purchase_unit = json_str(&payload, &["purchaseUnit", "purchase_unit"])
                .filter(|v| !v.is_empty() && v.chars().count() <= 50);
            let quantity = super::validation::resolve_quantity_with_unit(
                super::validation::json_quantity_text(&payload, &["quantity"]),
                purchase_unit,
            );
            let is_today_available =
                json_bool(&payload, &["isTodayAvailable", "is_today_available"]).unwrap_or(true);
            let is_simple_variation =
                json_bool(&payload, &["isSimpleVariation", "is_simple_variation"]).unwrap_or(true);
            let requested_sort_order =
                json_i32(&payload, &["sortOrderIndex", "sort_order_index"]).map(|v| v.max(0));
            let category_id = if let Some(h) =
                json_uuid(&payload, &["categoryHashId", "category_hash_id"])
            {
                sqlx::query_scalar::<_, i64>(
                    "SELECT id FROM menu_categories WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
                )
                .bind(h)
                .bind(auth.cafe_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?
            } else {
                payload
                    .get("categoryId")
                    .or_else(|| payload.get("category_id"))
                    .and_then(Value::as_i64)
            };
            let clear_subcategory =
                json_bool(&payload, &["clearSubcategory", "clear_subcategory"]).unwrap_or(false);
            let subcategory_id = if clear_subcategory {
                None
            } else if let Some(h) =
                json_uuid(&payload, &["subcategoryHashId", "subcategory_hash_id"])
            {
                sqlx::query_scalar::<_, i64>(
                    "SELECT id FROM menu_subcategories WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
                )
                .bind(h)
                .bind(auth.cafe_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?
            } else {
                payload
                    .get("subcategoryId")
                    .or_else(|| payload.get("subcategory_id"))
                    .and_then(Value::as_i64)
            };
            let existing_item = sqlx::query(
                "SELECT category_id, subcategory_id, sort_order_index \
                 FROM menu_items WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
            )
            .bind(hash_id)
            .bind(auth.cafe_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            let sort_order = if let Some(existing_row) = existing_item {
                let existing_cat: Option<i64> = existing_row
                    .try_get("category_id")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let existing_sub: Option<i64> = existing_row
                    .try_get("subcategory_id")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let existing_sort: i32 = existing_row
                    .try_get("sort_order_index")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let effective_cat = category_id.or(existing_cat);
                let effective_sub = if clear_subcategory {
                    None
                } else {
                    subcategory_id.or(existing_sub)
                };
                if effective_cat != existing_cat || effective_sub != existing_sub {
                    super::menu::compact_menu_item_scope_after_removal(
                        &mut transaction,
                        auth.cafe_id,
                        existing_cat,
                        existing_sub,
                        existing_sort,
                        auth.user_id,
                        meta,
                    )
                    .await?;
                    match requested_sort_order {
                        Some(v) => v,
                        None => {
                            super::menu::normalize_and_next_menu_item_sort_order(
                                &mut transaction,
                                auth.cafe_id,
                                effective_cat,
                                effective_sub,
                                auth.user_id,
                                meta,
                            )
                            .await?
                        }
                    }
                } else {
                    requested_sort_order.unwrap_or(existing_sort)
                }
            } else {
                match requested_sort_order {
                    Some(v) => v,
                    None => {
                        super::menu::normalize_and_next_menu_item_sort_order(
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
            };
            sqlx::query(
                r#"
                INSERT INTO menu_items
                    (cafe_id, hash_id, name, description, food_type, duration, duration_seconds,
                     category_id, subcategory_id, is_today_available, is_simple_variation,
                     cost_price, selling_price, stock_quantity, quantity, purchase_unit,
                     sort_order_index, is_deleted, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, FALSE, $18, $18)
                ON CONFLICT (hash_id)
                DO UPDATE SET name = EXCLUDED.name,
                              description = EXCLUDED.description,
                              food_type = EXCLUDED.food_type,
                              duration = EXCLUDED.duration,
                              duration_seconds = EXCLUDED.duration_seconds,
                              category_id = COALESCE(EXCLUDED.category_id, menu_items.category_id),
                              subcategory_id = CASE
                                  WHEN $19 THEN NULL
                                  ELSE COALESCE(EXCLUDED.subcategory_id, menu_items.subcategory_id)
                              END,
                              is_today_available = EXCLUDED.is_today_available,
                              is_simple_variation = EXCLUDED.is_simple_variation,
                              cost_price = EXCLUDED.cost_price,
                              selling_price = EXCLUDED.selling_price,
                              stock_quantity = EXCLUDED.stock_quantity,
                              quantity = EXCLUDED.quantity,
                              purchase_unit = EXCLUDED.purchase_unit,
                              sort_order_index = EXCLUDED.sort_order_index,
                              is_deleted = FALSE,
                              updated_by = EXCLUDED.updated_by,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(name)
            .bind(json_str(&payload, &["description"]))
            .bind(food_type)
            .bind(duration)
            .bind(duration_seconds)
            .bind(category_id)
            .bind(subcategory_id)
            .bind(is_today_available)
            .bind(is_simple_variation)
            .bind(cost_price)
            .bind(selling_price)
            .bind(stock_quantity)
            .bind(&quantity)
            .bind(purchase_unit)
            .bind(sort_order)
            .bind(auth.user_id)
            .bind(clear_subcategory)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("menu_items", "DELETE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            let deleted = sqlx::query(
                "UPDATE menu_items SET is_deleted = TRUE, is_today_available = FALSE, updated_by = $1, updated_at = NOW() \
                 WHERE cafe_id = $2 AND hash_id = $3 AND is_deleted = FALSE \
                 RETURNING category_id, subcategory_id, sort_order_index",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if let Some(row) = deleted {
                let category_id: Option<i64> = row
                    .try_get("category_id")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let subcategory_id: Option<i64> = row
                    .try_get("subcategory_id")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let removed_sort_order: i32 = row
                    .try_get("sort_order_index")
                    .map_err(|error| ApiError::internal(meta, error))?;
                super::menu::compact_menu_item_scope_after_removal(
                    &mut transaction,
                    auth.cafe_id,
                    category_id,
                    subcategory_id,
                    removed_sort_order,
                    auth.user_id,
                    meta,
                )
                .await?;
            }
            record_tombstone_tx(&mut transaction, auth.cafe_id, "menu_items", hash_id, meta)
                .await?;
        }
        ("menu_items", "REORDER") => {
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
            for (idx, item) in items.iter().enumerate() {
                let hash_id = json_uuid(item, &["hashId", "hash_id"])
                    .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "items"))?;
                let sort_order = json_i32(item, &["sortOrderIndex", "sort_order_index"])
                    .unwrap_or(idx as i32)
                    .max(0);
                sqlx::query(
                    "UPDATE menu_items SET sort_order_index = $1, updated_by = $2, updated_at = NOW() \
                     WHERE cafe_id = $3 AND hash_id = $4 AND is_deleted = FALSE",
                )
                .bind(sort_order)
                .bind(auth.user_id)
                .bind(auth.cafe_id)
                .bind(hash_id)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?;
            }
        }
        ("menu_item_variations", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = json_str(&payload, &["name"]).filter(|v| !v.is_empty());
            if name.is_some_and(|v| v.chars().count() > 150) {
                return Err(ApiError::validation(
                    meta,
                    "name must contain at most 150 characters.",
                    "name",
                ));
            }
            let menu_item_id = if let Some(item_hash) =
                json_uuid(&payload, &["menuItemHashId", "menu_item_hash_id"])
            {
                sqlx::query_scalar::<_, i64>(
                    "SELECT id FROM menu_items WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
                )
                .bind(item_hash)
                .bind(auth.cafe_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?
                .ok_or_else(|| ApiError::validation(meta, "menuItemHashId is not valid.", "menuItemHashId"))?
            } else if let Some(id) = payload
                .get("menuItemId")
                .or_else(|| payload.get("menu_item_id"))
                .and_then(Value::as_i64)
            {
                sqlx::query_scalar::<_, i64>(
                    "SELECT id FROM menu_items WHERE id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
                )
                .bind(id)
                .bind(auth.cafe_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?
                .ok_or_else(|| ApiError::validation(meta, "menuItemId is not valid.", "menuItemId"))?
            } else {
                return Err(ApiError::validation(
                    meta,
                    "menuItemHashId or menuItemId is required.",
                    "menuItemHashId",
                ));
            };
            let purchase_unit = json_str(&payload, &["purchaseUnit", "purchase_unit"])
                .filter(|v| !v.is_empty() && v.chars().count() <= 50);
            let quantity = super::validation::resolve_quantity_with_unit(
                super::validation::json_quantity_text(&payload, &["quantity"]),
                purchase_unit,
            );
            let selling_price = json_decimal(&payload, &["sellingPrice", "selling_price"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let cost_price = json_decimal(&payload, &["costPrice", "cost_price"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let stock_quantity = json_decimal(&payload, &["stockQuantity", "stock_quantity"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let is_today_available =
                json_bool(&payload, &["isTodayAvailable", "is_today_available"]).unwrap_or(true);
            let requested_sort_order =
                json_i32(&payload, &["sortOrderIndex", "sort_order_index"]).map(|v| v.max(0));
            let existing_var = sqlx::query(
                "SELECT menu_item_id, sort_order_index \
                 FROM menu_item_variations WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
            )
            .bind(hash_id)
            .bind(auth.cafe_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            let sort_order = if let Some(existing_row) = existing_var {
                let existing_menu_item_id: i64 = existing_row
                    .try_get("menu_item_id")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let existing_sort: i32 = existing_row
                    .try_get("sort_order_index")
                    .map_err(|error| ApiError::internal(meta, error))?;
                if existing_menu_item_id != menu_item_id {
                    super::menu_extras::compact_variation_scope_after_removal(
                        &mut transaction,
                        auth.cafe_id,
                        existing_menu_item_id,
                        existing_sort,
                        auth.user_id,
                        meta,
                    )
                    .await?;
                    match requested_sort_order {
                        Some(v) => v,
                        None => {
                            super::menu_extras::normalize_and_next_variation_sort_order(
                                &mut transaction,
                                auth.cafe_id,
                                menu_item_id,
                                auth.user_id,
                                meta,
                            )
                            .await?
                        }
                    }
                } else {
                    requested_sort_order.unwrap_or(existing_sort)
                }
            } else {
                match requested_sort_order {
                    Some(v) => v,
                    None => {
                        super::menu_extras::normalize_and_next_variation_sort_order(
                            &mut transaction,
                            auth.cafe_id,
                            menu_item_id,
                            auth.user_id,
                            meta,
                        )
                        .await?
                    }
                }
            };
            let duration = json_i32(&payload, &["duration"]).unwrap_or(15).max(0);
            let duration_seconds = json_i32(&payload, &["durationSeconds", "duration_seconds"])
                .map(|s| s.clamp(0, 59));
            sqlx::query(
                r#"
                INSERT INTO menu_item_variations
                    (cafe_id, hash_id, menu_item_id, name, quantity, purchase_unit,
                     is_today_available, cost_price, selling_price, stock_quantity,
                     sort_order_index, duration, duration_seconds, is_deleted, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, FALSE, $14, $14)
                ON CONFLICT (hash_id)
                DO UPDATE SET menu_item_id = EXCLUDED.menu_item_id,
                              name = EXCLUDED.name,
                              quantity = EXCLUDED.quantity,
                              purchase_unit = EXCLUDED.purchase_unit,
                              is_today_available = EXCLUDED.is_today_available,
                              cost_price = EXCLUDED.cost_price,
                              selling_price = EXCLUDED.selling_price,
                              stock_quantity = EXCLUDED.stock_quantity,
                              sort_order_index = EXCLUDED.sort_order_index,
                              duration = EXCLUDED.duration,
                              duration_seconds = EXCLUDED.duration_seconds,
                              is_deleted = FALSE,
                              updated_by = EXCLUDED.updated_by,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(menu_item_id)
            .bind(name)
            .bind(&quantity)
            .bind(purchase_unit)
            .bind(is_today_available)
            .bind(cost_price)
            .bind(selling_price)
            .bind(stock_quantity)
            .bind(sort_order)
            .bind(duration)
            .bind(duration_seconds)
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            super::menu_extras::sync_item_simple_variation_flag(
                &mut transaction,
                auth.cafe_id,
                menu_item_id,
                auth.user_id,
                meta,
            )
            .await?;
        }
        ("menu_item_variations", "DELETE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            let deleted = sqlx::query(
                "UPDATE menu_item_variations SET is_deleted = TRUE, is_today_available = FALSE, updated_by = $1, updated_at = NOW() \
                 WHERE cafe_id = $2 AND hash_id = $3 AND is_deleted = FALSE \
                 RETURNING menu_item_id, sort_order_index",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if let Some(row) = deleted {
                let menu_item_row_id: i64 = row
                    .try_get("menu_item_id")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let removed_sort_order: i32 = row
                    .try_get("sort_order_index")
                    .map_err(|error| ApiError::internal(meta, error))?;
                super::menu_extras::compact_variation_scope_after_removal(
                    &mut transaction,
                    auth.cafe_id,
                    menu_item_row_id,
                    removed_sort_order,
                    auth.user_id,
                    meta,
                )
                .await?;
                super::menu_extras::sync_item_simple_variation_flag(
                    &mut transaction,
                    auth.cafe_id,
                    menu_item_row_id,
                    auth.user_id,
                    meta,
                )
                .await?;
            }
            record_tombstone_tx(
                &mut transaction,
                auth.cafe_id,
                "menu_item_variations",
                hash_id,
                meta,
            )
            .await?;
        }
        ("menu_item_variations", "REORDER") => {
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
            for (idx, item) in items.iter().enumerate() {
                let hash_id = json_uuid(item, &["hashId", "hash_id"])
                    .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "items"))?;
                let sort_order = json_i32(item, &["sortOrderIndex", "sort_order_index"])
                    .unwrap_or(idx as i32)
                    .max(0);
                sqlx::query(
                    "UPDATE menu_item_variations SET sort_order_index = $1, updated_by = $2, updated_at = NOW() \
                     WHERE cafe_id = $3 AND hash_id = $4 AND is_deleted = FALSE",
                )
                .bind(sort_order)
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
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let table_no = json_str(&payload, &["tableNo", "table_no"])
                .filter(|value| !value.is_empty() && value.len() <= 50)
                .ok_or_else(|| {
                    ApiError::validation(
                        meta,
                        "tableNo must contain 1 to 50 characters.",
                        "tableNo",
                    )
                })?;
            let table_label =
                json_str(&payload, &["tableLabel", "table_label"]).filter(|v| v.len() <= 100);
            let color =
                json_str(&payload, &["colorValue", "color_value"]).filter(|v| v.len() <= 20);
            let requested_position = json_i32(
                &payload,
                &["sortOrderIndex", "sort_order_index", "position"],
            )
            .map(|v| v.max(0));
            let existing_position = sqlx::query_scalar::<_, i32>(
                "SELECT sort_order_index FROM table_info \
                 WHERE cafe_id = $1 AND (hash_id = $2 OR table_no = $3) \
                 ORDER BY (hash_id = $2) DESC LIMIT 1 FOR UPDATE",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(table_no)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            let position = match (existing_position, requested_position) {
                (_, Some(v)) => v,
                (Some(existing), None) => existing,
                (None, None) => {
                    super::tables::normalize_and_next_table_sort_order(
                        &mut transaction,
                        auth.cafe_id,
                        auth.user_id,
                        meta,
                    )
                    .await?
                }
            };
            let chairs = json_i32(&payload, &["nosOfChairs", "nos_of_chairs"])
                .unwrap_or(2)
                .max(1);
            let is_active = json_bool(&payload, &["isActive", "is_active"]).unwrap_or(true);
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
            let deleted = sqlx::query(
                "UPDATE table_info SET is_active = FALSE, updated_by = $1, updated_at = NOW() \
                 WHERE cafe_id = $2 AND hash_id = $3 \
                 RETURNING sort_order_index",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if let Some(row) = deleted {
                let removed_sort_order: i32 = row
                    .try_get("sort_order_index")
                    .map_err(|error| ApiError::internal(meta, error))?;
                super::tables::compact_table_scope_after_removal(
                    &mut transaction,
                    auth.cafe_id,
                    removed_sort_order,
                    auth.user_id,
                    meta,
                )
                .await?;
            }
            record_tombstone_tx(&mut transaction, auth.cafe_id, "table_info", hash_id, meta)
                .await?;
        }
        ("table_info", "REORDER") => {
            require_sync_permission(auth, "tables:write", meta)?;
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
            for (idx, item) in items.iter().enumerate() {
                let hash_id = json_uuid(item, &["hashId", "hash_id"])
                    .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "items"))?;
                let sort_order = json_i32(item, &["sortOrderIndex", "sort_order_index"])
                    .unwrap_or(idx as i32)
                    .max(0);
                sqlx::query(
                    "UPDATE table_info SET sort_order_index = $1, updated_by = $2, updated_at = NOW() \
                     WHERE cafe_id = $3 AND hash_id = $4",
                )
                .bind(sort_order)
                .bind(auth.user_id)
                .bind(auth.cafe_id)
                .bind(hash_id)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?;
            }
        }
        ("customers", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "customers:write", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let phone = json_str(&payload, &["phoneNumber", "phone_number"])
                .filter(|value| !value.is_empty() && value.len() <= 30)
                .ok_or_else(|| {
                    ApiError::validation(
                        meta,
                        "phoneNumber must contain 1 to 30 characters.",
                        "phoneNumber",
                    )
                })?;
            let name = json_str(&payload, &["name"]).filter(|v| v.len() <= 150);
            let iso = json_str(&payload, &["isoCode", "iso_code"])
                .filter(|v| !v.is_empty() && v.len() <= 10)
                .unwrap_or("+91");
            let email = json_str(&payload, &["email"]).filter(|v| v.len() <= 255);
            let updated = sqlx::query(
                "UPDATE customers SET name = $1, phone_number = $2, iso_code = $3, email = $4, is_deleted = FALSE, updated_at = NOW() \
                 WHERE cafe_id = $5 AND hash_id = $6",
            )
            .bind(name)
            .bind(phone)
            .bind(iso)
            .bind(email)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if updated.rows_affected() == 0 {
                sqlx::query(
                    r#"
                    INSERT INTO customers
                        (cafe_id, hash_id, name, phone_number, iso_code, email, is_deleted, created_by)
                    VALUES ($1, $2, $3, $4, $5, $6, FALSE, $7)
                    ON CONFLICT (cafe_id, phone_number, iso_code) WHERE is_deleted = FALSE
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
        }
        ("customers", "DELETE") => {
            require_sync_permission(auth, "customers:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "UPDATE customers SET is_deleted = TRUE, updated_at = NOW() WHERE cafe_id = $1 AND hash_id = $2",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            record_tombstone_tx(&mut transaction, auth.cafe_id, "customers", hash_id, meta).await?;
        }
        ("inventory", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "inventory:write", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = json_str(&payload, &["name"])
                .filter(|v| !v.is_empty() && v.len() <= 200)
                .ok_or_else(|| {
                    ApiError::validation(meta, "name must contain 1 to 200 characters.", "name")
                })?;
            let unit = json_str(&payload, &["purchaseUnit", "purchase_unit"])
                .filter(|v| !v.is_empty() && v.len() <= 50)
                .unwrap_or("unit");
            let current_stock = json_decimal(&payload, &["currentStock", "current_stock"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let cost_per_unit = json_decimal(&payload, &["costPerUnit", "cost_per_unit"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let is_enabled = json_bool(&payload, &["isEnabled", "is_enabled"]).unwrap_or(true);
            sqlx::query(
                r#"
                INSERT INTO inventory
                    (cafe_id, hash_id, name, short_description, purchase_unit,
                     current_stock, cost_per_unit, is_enabled, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
                ON CONFLICT (hash_id)
                DO UPDATE SET name = EXCLUDED.name,
                              short_description = EXCLUDED.short_description,
                              purchase_unit = EXCLUDED.purchase_unit,
                              current_stock = EXCLUDED.current_stock,
                              cost_per_unit = EXCLUDED.cost_per_unit,
                              is_enabled = EXCLUDED.is_enabled,
                              updated_by = EXCLUDED.updated_by,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(name)
            .bind(json_str(
                &payload,
                &["shortDescription", "short_description"],
            ))
            .bind(unit)
            .bind(current_stock)
            .bind(cost_per_unit)
            .bind(is_enabled)
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("inventory", "DELETE") => {
            require_sync_permission(auth, "inventory:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "UPDATE inventory SET is_enabled = FALSE, updated_by = $1, updated_at = NOW() WHERE cafe_id = $2 AND hash_id = $3",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            record_tombstone_tx(&mut transaction, auth.cafe_id, "inventory", hash_id, meta).await?;
        }
        ("waitlist", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "waitlist:write", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let guest_name = json_str(&payload, &["guestName", "guest_name"])
                .filter(|v| !v.is_empty() && v.len() <= 150)
                .ok_or_else(|| ApiError::validation(meta, "guestName is required.", "guestName"))?;
            let party_size = json_i32(&payload, &["partySize", "party_size"])
                .unwrap_or(2)
                .max(1);
            let seating = json_str(&payload, &["seatingPreference", "seating_preference"])
                .filter(|s| matches!(*s, "any" | "indoor" | "outdoor" | "window" | "quiet"))
                .unwrap_or("any");
            let status = json_str(&payload, &["status"])
                .filter(|s| {
                    matches!(
                        *s,
                        "waiting" | "notified" | "seated" | "completed" | "cancelled" | "no_show"
                    )
                })
                .unwrap_or("waiting");
            sqlx::query(
                r#"
                INSERT INTO walk_in_waitlist
                    (cafe_id, hash_id, guest_name, party_size, phone_number,
                     seating_preference, notes, status, assigned_table_name,
                     modification_date, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NOW(), $10, $10)
                ON CONFLICT (hash_id)
                DO UPDATE SET guest_name = EXCLUDED.guest_name,
                              party_size = EXCLUDED.party_size,
                              phone_number = EXCLUDED.phone_number,
                              seating_preference = EXCLUDED.seating_preference,
                              notes = EXCLUDED.notes,
                              status = EXCLUDED.status,
                              assigned_table_name = EXCLUDED.assigned_table_name,
                              modification_date = NOW(),
                              updated_by = EXCLUDED.updated_by
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(guest_name)
            .bind(party_size)
            .bind(json_str(&payload, &["phoneNumber", "phone_number"]))
            .bind(seating)
            .bind(json_str(&payload, &["notes"]))
            .bind(status)
            .bind(json_str(
                &payload,
                &["assignedTableName", "assigned_table_name"],
            ))
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("waitlist", "DELETE") => {
            require_sync_permission(auth, "waitlist:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "UPDATE walk_in_waitlist SET status = 'cancelled', modification_date = NOW(), updated_by = $1 WHERE cafe_id = $2 AND hash_id = $3",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            record_tombstone_tx(&mut transaction, auth.cafe_id, "waitlist", hash_id, meta).await?;
        }
        ("reservations", "CREATE" | "UPDATE") => {
            require_any_sync_permission(auth, &["tables:write", "reservations:write"], meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let dt = json_datetime(&payload, &["reservationDateTime", "reservation_date_time"])
                .ok_or_else(|| {
                    ApiError::validation(
                        meta,
                        "reservationDateTime is required (RFC3339).",
                        "reservationDateTime",
                    )
                })?;
            let people = json_i32(&payload, &["numberOfPeople", "number_of_people"])
                .unwrap_or(2)
                .max(1);
            let status = json_i32(&payload, &["status"]).unwrap_or(0).clamp(0, 4) as i16;
            let table_id = if let Some(th) = json_uuid(&payload, &["tableHashId", "table_hash_id"])
            {
                sqlx::query_scalar::<_, i64>(
                    "SELECT id FROM table_info WHERE hash_id = $1 AND cafe_id = $2",
                )
                .bind(th)
                .bind(auth.cafe_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?
            } else {
                payload
                    .get("tableId")
                    .or_else(|| payload.get("table_id"))
                    .and_then(Value::as_i64)
            };
            sqlx::query(
                r#"
                INSERT INTO reservations
                    (cafe_id, hash_id, customer_name, phone_number, iso_code, table_id,
                     table_name, reservation_date_time, number_of_people, status,
                     occasion, notes, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13)
                ON CONFLICT (hash_id)
                DO UPDATE SET customer_name = EXCLUDED.customer_name,
                              phone_number = EXCLUDED.phone_number,
                              iso_code = EXCLUDED.iso_code,
                              table_id = COALESCE(EXCLUDED.table_id, reservations.table_id),
                              table_name = EXCLUDED.table_name,
                              reservation_date_time = EXCLUDED.reservation_date_time,
                              number_of_people = EXCLUDED.number_of_people,
                              status = EXCLUDED.status,
                              occasion = EXCLUDED.occasion,
                              notes = EXCLUDED.notes,
                              updated_by = EXCLUDED.updated_by,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(json_str(&payload, &["customerName", "customer_name"]))
            .bind(json_str(&payload, &["phoneNumber", "phone_number"]))
            .bind(json_str(&payload, &["isoCode", "iso_code"]))
            .bind(table_id)
            .bind(json_str(&payload, &["tableName", "table_name"]))
            .bind(dt)
            .bind(people)
            .bind(status)
            .bind(json_str(&payload, &["occasion"]))
            .bind(json_str(&payload, &["notes"]))
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("reservations", "DELETE") => {
            require_any_sync_permission(auth, &["tables:write", "reservations:write"], meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "UPDATE reservations SET status = 3, updated_by = $1, updated_at = NOW() WHERE cafe_id = $2 AND hash_id = $3",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            record_tombstone_tx(
                &mut transaction,
                auth.cafe_id,
                "reservations",
                hash_id,
                meta,
            )
            .await?;
        }
        ("combos", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = json_str(&payload, &["name"])
                .filter(|v| !v.is_empty() && v.len() <= 255)
                .ok_or_else(|| ApiError::validation(meta, "name is required.", "name"))?;
            let orig = json_decimal(&payload, &["originalPrice", "original_price"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let sell = json_decimal(&payload, &["sellingPrice", "selling_price"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let is_active = json_bool(&payload, &["isActive", "is_active"]).unwrap_or(true);
            let requested_sort =
                json_i32(&payload, &["sortOrderIndex", "sort_order_index"]).map(|v| v.max(0));
            let existing_sort = sqlx::query_scalar::<_, i32>(
                "SELECT sort_order_index FROM combos WHERE cafe_id = $1 AND hash_id = $2 AND is_deleted = FALSE FOR UPDATE",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            let sort = match (existing_sort, requested_sort) {
                (_, Some(v)) => v,
                (Some(existing), None) => existing,
                (None, None) => {
                    super::menu_extras::normalize_and_next_combo_sort_order(
                        &mut transaction,
                        auth.cafe_id,
                        auth.user_id,
                        meta,
                    )
                    .await?
                }
            };
            sqlx::query(
                r#"
                INSERT INTO combos
                    (cafe_id, hash_id, name, description, original_price, selling_price,
                     duration, is_active, sort_order_index, is_deleted, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, FALSE, $10, $10)
                ON CONFLICT (hash_id)
                DO UPDATE SET name = EXCLUDED.name,
                              description = EXCLUDED.description,
                              original_price = EXCLUDED.original_price,
                              selling_price = EXCLUDED.selling_price,
                              duration = EXCLUDED.duration,
                              is_active = EXCLUDED.is_active,
                              sort_order_index = EXCLUDED.sort_order_index,
                              is_deleted = FALSE,
                              modification_date = NOW(),
                              updated_by = EXCLUDED.updated_by
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(name)
            .bind(json_str(&payload, &["description"]))
            .bind(orig)
            .bind(sell)
            .bind(json_i32(&payload, &["duration"]).map(|d| d.max(0)))
            .bind(is_active)
            .bind(sort)
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("combos", "DELETE") => {
            require_sync_permission(auth, "menu:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            let deleted = sqlx::query(
                "UPDATE combos SET is_deleted = TRUE, is_active = FALSE, modification_date = NOW(), updated_by = $1 \
                 WHERE cafe_id = $2 AND hash_id = $3 AND is_deleted = FALSE \
                 RETURNING sort_order_index",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if let Some(row) = deleted {
                let removed_sort_order: i32 = row
                    .try_get("sort_order_index")
                    .map_err(|error| ApiError::internal(meta, error))?;
                super::menu_extras::compact_combo_scope_after_removal(
                    &mut transaction,
                    auth.cafe_id,
                    removed_sort_order,
                    auth.user_id,
                    meta,
                )
                .await?;
            }
            record_tombstone_tx(&mut transaction, auth.cafe_id, "combos", hash_id, meta).await?;
        }
        ("combos", "REORDER") => {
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
            for (idx, item) in items.iter().enumerate() {
                let hash_id = json_uuid(item, &["hashId", "hash_id"])
                    .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "items"))?;
                let sort_order = json_i32(item, &["sortOrderIndex", "sort_order_index"])
                    .unwrap_or(idx as i32)
                    .max(0);
                sqlx::query(
                    "UPDATE combos SET sort_order_index = $1, updated_by = $2, modification_date = NOW() \
                     WHERE cafe_id = $3 AND hash_id = $4 AND is_deleted = FALSE",
                )
                .bind(sort_order)
                .bind(auth.user_id)
                .bind(auth.cafe_id)
                .bind(hash_id)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?;
            }
        }
        ("taxes", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "settings:write", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = json_str(&payload, &["name"])
                .filter(|v| !v.is_empty() && v.len() <= 100)
                .ok_or_else(|| ApiError::validation(meta, "name is required.", "name"))?;
            let rate = json_decimal(&payload, &["ratePercent", "rate_percent"])
                .unwrap_or(Decimal::ZERO)
                .clamp(Decimal::ZERO, Decimal::from(100));
            let is_default_add =
                json_bool(&payload, &["isDefaultAdd", "is_default_add"]).unwrap_or(false);
            let is_enabled = json_bool(&payload, &["isEnabled", "is_enabled"]).unwrap_or(true);
            sqlx::query(
                r#"
                INSERT INTO taxes (cafe_id, hash_id, name, rate_percent, is_default_add, is_enabled, created_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7)
                ON CONFLICT (hash_id)
                DO UPDATE SET name = EXCLUDED.name,
                              rate_percent = EXCLUDED.rate_percent,
                              is_default_add = EXCLUDED.is_default_add,
                              is_enabled = EXCLUDED.is_enabled,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(name)
            .bind(rate)
            .bind(is_default_add)
            .bind(is_enabled)
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("taxes", "DELETE") => {
            require_sync_permission(auth, "settings:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "UPDATE taxes SET is_enabled = FALSE, updated_at = NOW() WHERE cafe_id = $1 AND hash_id = $2",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            record_tombstone_tx(&mut transaction, auth.cafe_id, "taxes", hash_id, meta).await?;
        }
        ("discounts" | "extra_charges", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "settings:write", meta)?;
            let table = if entity == "discounts" {
                "discounts"
            } else {
                "extra_charges"
            };
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = json_str(&payload, &["name"])
                .filter(|v| !v.is_empty() && v.len() <= 100)
                .ok_or_else(|| ApiError::validation(meta, "name is required.", "name"))?;
            let is_percentage =
                json_bool(&payload, &["isPercentage", "is_percentage"]).unwrap_or(false);
            let raw_value = json_decimal(&payload, &["value"]).unwrap_or(Decimal::ZERO);
            let value = if is_percentage {
                raw_value.clamp(Decimal::ZERO, Decimal::from(100))
            } else {
                raw_value.max(Decimal::ZERO)
            };
            let is_default_add =
                json_bool(&payload, &["isDefaultAdd", "is_default_add"]).unwrap_or(false);
            let is_enabled = json_bool(&payload, &["isEnabled", "is_enabled"]).unwrap_or(true);
            let sql = format!(
                "INSERT INTO {table} (cafe_id, hash_id, name, value, is_percentage, is_default_add, is_enabled, created_by) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                 ON CONFLICT (hash_id) \
                 DO UPDATE SET name = EXCLUDED.name, value = EXCLUDED.value, is_percentage = EXCLUDED.is_percentage, \
                               is_default_add = EXCLUDED.is_default_add, is_enabled = EXCLUDED.is_enabled, updated_at = NOW()"
            );
            sqlx::query(&sql)
                .bind(auth.cafe_id)
                .bind(hash_id)
                .bind(name)
                .bind(value)
                .bind(is_percentage)
                .bind(is_default_add)
                .bind(is_enabled)
                .bind(auth.user_id)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("discounts" | "extra_charges", "DELETE") => {
            require_sync_permission(auth, "settings:write", meta)?;
            let table = if entity == "discounts" {
                "discounts"
            } else {
                "extra_charges"
            };
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(&format!(
                "UPDATE {table} SET is_enabled = FALSE, updated_at = NOW() WHERE cafe_id = $1 AND hash_id = $2"
            ))
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            record_tombstone_tx(&mut transaction, auth.cafe_id, entity, hash_id, meta).await?;
        }
        ("payment_modes", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "settings:write", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = json_str(
                &payload,
                &["paymentMethodName", "payment_method_name", "name"],
            )
            .filter(|v| !v.is_empty() && v.len() <= 100)
            .ok_or_else(|| {
                ApiError::validation(meta, "paymentMethodName is required.", "paymentMethodName")
            })?;
            let is_enabled = json_bool(&payload, &["isEnabled", "is_enabled"]).unwrap_or(true);
            sqlx::query(
                r#"
                INSERT INTO payment_modes
                    (cafe_id, hash_id, payment_method_name, icon_code_point, icon_font_family, is_enabled, created_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7)
                ON CONFLICT (hash_id)
                DO UPDATE SET payment_method_name = EXCLUDED.payment_method_name,
                              icon_code_point = EXCLUDED.icon_code_point,
                              icon_font_family = EXCLUDED.icon_font_family,
                              is_enabled = EXCLUDED.is_enabled,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(name)
            .bind(json_i32(&payload, &["iconCodePoint", "icon_code_point"]))
            .bind(json_str(&payload, &["iconFontFamily", "icon_font_family"]))
            .bind(is_enabled)
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("payment_modes", "DELETE") => {
            require_sync_permission(auth, "settings:write", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "UPDATE payment_modes SET is_enabled = FALSE, updated_at = NOW() WHERE cafe_id = $1 AND hash_id = $2",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            record_tombstone_tx(
                &mut transaction,
                auth.cafe_id,
                "payment_modes",
                hash_id,
                meta,
            )
            .await?;
        }
        ("app_settings", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "settings:write", meta)?;
            let key = json_str(&payload, &["settingKey", "setting_key"])
                .filter(|v| !v.is_empty() && v.len() <= 100)
                .ok_or_else(|| {
                    ApiError::validation(meta, "settingKey is required.", "settingKey")
                })?;
            let val = json_str(&payload, &["settingValue", "setting_value"]).ok_or_else(|| {
                ApiError::validation(meta, "settingValue is required.", "settingValue")
            })?;
            let typ = json_str(&payload, &["settingType", "setting_type"])
                .filter(|s| matches!(*s, "string" | "boolean" | "integer" | "json"))
                .unwrap_or("string");
            sqlx::query(
                r#"
                INSERT INTO app_settings
                    (cafe_id, setting_key, setting_value, setting_type, description, is_public, updated_by, updated_at)
                VALUES ($1, $2, $3, $4, $5, $6, $7, NOW())
                ON CONFLICT (cafe_id, setting_key)
                DO UPDATE SET setting_value = EXCLUDED.setting_value,
                              setting_type = EXCLUDED.setting_type,
                              description = EXCLUDED.description,
                              is_public = EXCLUDED.is_public,
                              updated_by = EXCLUDED.updated_by,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(key)
            .bind(val)
            .bind(typ)
            .bind(json_str(&payload, &["description"]))
            .bind(json_bool(&payload, &["isPublic", "is_public"]).unwrap_or(false))
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("employees", "CREATE" | "UPDATE") => {
            require_sync_permission(auth, "staff:manage", meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let name = json_str(&payload, &["name"])
                .filter(|v| !v.is_empty() && v.len() <= 150)
                .ok_or_else(|| ApiError::validation(meta, "name is required.", "name"))?;
            let phone = json_str(&payload, &["phoneNumber", "phone_number"])
                .filter(|v| !v.is_empty() && v.len() <= 30)
                .ok_or_else(|| {
                    ApiError::validation(meta, "phoneNumber is required.", "phoneNumber")
                })?;
            let iso = json_str(&payload, &["isoCode", "iso_code"]).unwrap_or("+91");
            sqlx::query(
                r#"
                INSERT INTO employees
                    (cafe_id, hash_id, name, phone_number, iso_code, position, email, salary, is_deleted, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, FALSE, $9, $9)
                ON CONFLICT (hash_id)
                DO UPDATE SET name = EXCLUDED.name,
                              phone_number = EXCLUDED.phone_number,
                              iso_code = EXCLUDED.iso_code,
                              position = EXCLUDED.position,
                              email = EXCLUDED.email,
                              salary = EXCLUDED.salary,
                              is_deleted = FALSE,
                              updated_by = EXCLUDED.updated_by,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(name)
            .bind(phone)
            .bind(iso)
            .bind(json_str(&payload, &["position"]))
            .bind(json_str(&payload, &["email"]))
            .bind(json_decimal(&payload, &["salary"]).map(|s| s.max(Decimal::ZERO)))
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("employees", "DELETE") => {
            require_sync_permission(auth, "staff:manage", meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "UPDATE employees SET is_deleted = TRUE, updated_by = $1, updated_at = NOW() WHERE cafe_id = $2 AND hash_id = $3",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            record_tombstone_tx(&mut transaction, auth.cafe_id, "employees", hash_id, meta).await?;
        }
        ("expenditures", "CREATE" | "UPDATE") => {
            require_any_sync_permission(auth, &["staff:manage", "expenditure:write"], meta)?;
            let hash_id = json_uuid(&payload, &["hashId", "hash_id"])
                .or(record_hash_id)
                .ok_or_else(|| ApiError::validation(meta, "hashId is required.", "hashId"))?;
            let exp_type = json_str(&payload, &["type"])
                .filter(|s| matches!(*s, "EXPENSE" | "INCOME"))
                .unwrap_or("EXPENSE");
            let category_name = json_str(&payload, &["categoryName", "category_name"])
                .filter(|v| !v.is_empty() && v.len() <= 150)
                .ok_or_else(|| {
                    ApiError::validation(meta, "categoryName is required.", "categoryName")
                })?;
            let amount = json_decimal(&payload, &["amount"])
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            let date = json_datetime(&payload, &["date"]).unwrap_or_else(Utc::now);
            sqlx::query(
                r#"
                INSERT INTO expenditures
                    (cafe_id, hash_id, type, category_name, amount, party_name, date,
                     payment_method, notes, is_deleted, created_by, updated_by)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, FALSE, $10, $10)
                ON CONFLICT (hash_id)
                DO UPDATE SET type = EXCLUDED.type,
                              category_name = EXCLUDED.category_name,
                              amount = EXCLUDED.amount,
                              party_name = EXCLUDED.party_name,
                              date = EXCLUDED.date,
                              payment_method = EXCLUDED.payment_method,
                              notes = EXCLUDED.notes,
                              is_deleted = FALSE,
                              updated_by = EXCLUDED.updated_by,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .bind(exp_type)
            .bind(category_name)
            .bind(amount)
            .bind(json_str(&payload, &["partyName", "party_name"]))
            .bind(date)
            .bind(json_str(&payload, &["paymentMethod", "payment_method"]))
            .bind(json_str(&payload, &["notes"]))
            .bind(auth.user_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        ("expenditures", "DELETE") => {
            require_any_sync_permission(auth, &["staff:manage", "expenditure:write"], meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            sqlx::query(
                "UPDATE expenditures SET is_deleted = TRUE, updated_by = $1, updated_at = NOW() WHERE cafe_id = $2 AND hash_id = $3",
            )
            .bind(auth.user_id)
            .bind(auth.cafe_id)
            .bind(hash_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            record_tombstone_tx(
                &mut transaction,
                auth.cafe_id,
                "expenditures",
                hash_id,
                meta,
            )
            .await?;
        }
        ("user_activity_logs", "CREATE") | ("user_activity_logs", "UPDATE") => {
            require_sync_permission(auth, "sync:write", meta)?;
            super::activity_logs::upsert_sync_activity_log_tx(
                &mut transaction,
                auth.cafe_id,
                record_hash_id,
                &payload,
                meta,
            )
            .await?;
        }
        ("user_activity_logs", "DELETE") => {
            require_sync_permission(auth, "sync:write", meta)?;
            super::activity_logs::require_owner_or_superuser(auth, meta)?;
            let hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(meta, "recordHashId is required.", "recordHashId")
            })?;
            let deleted = sqlx::query_scalar::<_, Uuid>(
                "DELETE FROM user_activity_logs WHERE cafe_id = $1 AND hash_id = $2 RETURNING hash_id",
            )
            .bind(auth.cafe_id)
            .bind(hash_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            if let Some(deleted_hash) = deleted {
                record_tombstone_tx(
                    &mut transaction,
                    auth.cafe_id,
                    "user_activity_logs",
                    deleted_hash,
                    meta,
                )
                .await?;
                insert_audit_event(
                    &mut transaction,
                    auth.cafe_id,
                    Some(auth.user_id),
                    "user_activity_log.deleted",
                    "user_activity_log",
                    Some(deleted_hash),
                    meta,
                )
                .await?;
            }
        }
        _ => {
            return Err(ApiError::conflict(meta));
        }
    }
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    match entity {
        "categories" | "subcategories" | "menu_items" | "menu_item_variations" | "combos" => {
            super::cache::invalidate(&state.redis, auth.cafe_id, "menu").await
        }
        "customers" => super::cache::invalidate(&state.redis, auth.cafe_id, "customers").await,
        "taxes" | "discounts" | "extra_charges" | "payment_modes" | "payment_methods"
        | "app_settings" => {
            super::cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await
        }
        _ => {}
    }
    Ok(())
}

async fn record_tombstone_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    entity_type: &str,
    record_hash_id: Uuid,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, $2, $3) ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(cafe_id)
    .bind(entity_type)
    .bind(record_hash_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

pub(super) async fn drain_pending_sync_queue(state: &AppState) -> usize {
    let mut tx = match state.pool.begin().await {
        Ok(tx) => tx,
        Err(error) => {
            tracing::warn!(%error, "sync queue drain failed to begin claim transaction");
            return 0;
        }
    };
    let claimed = match sqlx::query(
        r#"
        WITH next_rows AS (
            SELECT id
            FROM sync_queue
            WHERE status = 'PENDING'
               OR (
                   status = 'FAILED'
                   AND retry_count < 5
                   AND (
                       last_attempt_at IS NULL
                       OR last_attempt_at <= NOW() - make_interval(
                           secs => LEAST(300, 5 * (1 << LEAST(retry_count, 5)))
                       )
                   )
               )
            ORDER BY created_at ASC, id ASC
            LIMIT 25
            FOR UPDATE SKIP LOCKED
        )
        UPDATE sync_queue sq
        SET status = 'PROCESSING',
            last_attempt_at = NOW()
        FROM next_rows
        WHERE sq.id = next_rows.id
        RETURNING sq.id, sq.cafe_id, sq.entity_type, sq.operation,
                  sq.record_hash_id, sq.payload, sq.source_device_id, sq.created_by
        "#,
    )
    .fetch_all(&mut *tx)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "sync queue claim query failed");
            return 0;
        }
    };
    if let Err(error) = tx.commit().await {
        tracing::warn!(%error, "sync queue claim commit failed");
        return 0;
    }

    let mut processed = 0usize;
    for row in claimed {
        let Ok(queue_id) = row.try_get::<i64, _>("id") else {
            continue;
        };
        let Ok(cafe_id) = row.try_get::<i64, _>("cafe_id") else {
            continue;
        };
        let Ok(entity_type) = row.try_get::<String, _>("entity_type") else {
            continue;
        };
        let Ok(operation) = row.try_get::<String, _>("operation") else {
            continue;
        };
        let record_hash_id: Option<Uuid> = row.try_get("record_hash_id").unwrap_or(None);
        let Ok(payload) = row.try_get::<Value, _>("payload") else {
            continue;
        };
        let source_device_id: Option<i64> = row.try_get("source_device_id").unwrap_or(None);
        let created_by: Option<i64> = row.try_get("created_by").unwrap_or(None);
        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };

        let Some(actor_id) = created_by else {
            let _ = sqlx::query(
                "UPDATE sync_queue SET status = 'FAILED', retry_count = retry_count + 1, \
                 last_error = 'Queue item missing created_by actor', last_attempt_at = NOW() WHERE id = $1",
            )
            .bind(queue_id)
            .execute(&state.pool)
            .await;
            continue;
        };

        let auth = match super::auth::load_context_for_user_id(state, cafe_id, actor_id, meta).await
        {
            Ok(Some(ctx)) => ctx,
            _ => {
                let _ = sqlx::query(
                    "UPDATE sync_queue SET status = 'FAILED', retry_count = retry_count + 1, \
                     last_error = 'Actor inactive or missing', last_attempt_at = NOW() WHERE id = $1",
                )
                .bind(queue_id)
                .execute(&state.pool)
                .await;
                continue;
            }
        };

        let actual_payload = payload.get("payload").cloned().unwrap_or(payload);
        let result = apply_generic_mutation_inner(
            state,
            meta,
            &auth,
            source_device_id,
            false,
            &entity_type,
            &operation,
            record_hash_id,
            actual_payload,
        )
        .await;
        match result {
            Ok(()) => {
                let _ = sqlx::query(
                    "UPDATE sync_queue SET status = 'COMPLETED', last_error = NULL, last_attempt_at = NOW() WHERE id = $1",
                )
                .bind(queue_id)
                .execute(&state.pool)
                .await;
                processed += 1;
            }
            Err(error) => {
                let (_, msg) = error.sync_failure();
                let _ = sqlx::query(
                    "UPDATE sync_queue SET status = 'FAILED', retry_count = retry_count + 1, \
                     last_error = $1, last_attempt_at = NOW() WHERE id = $2",
                )
                .bind(msg)
                .bind(queue_id)
                .execute(&state.pool)
                .await;
            }
        }
    }
    processed
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/sync/snapshot", get(snapshot))
        .route("/api/v1/sync/batch-mutations", post(batch_mutations))
        .route("/api/v1/sync/orders/batch", post(batch_orders))
        .route("/api/v1/sync/invoices/batch", post(batch_invoices))
        .route(
            "/api/v1/sync/activity-logs/batch",
            post(batch_activity_logs),
        )
        .route("/api/v1/sync/pull", get(pull))
        .route("/api/v1/sync/push", post(push))
        .route("/api/v1/sync/conflicts", get(list_conflicts))
        .route(
            "/api/v1/sync/conflicts/{conflict_id}/resolve",
            post(resolve_conflict),
        )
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
        "SELECT id, hash_id, table_label, table_no, color_value, sort_order_index, nos_of_chairs, is_active, created_at, updated_at FROM table_info WHERE cafe_id = $1 ORDER BY sort_order_index ASC, id ASC",
    )
    .await?;
    any_truncated |= t;
    let (categories, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, is_active, position, created_at, updated_at FROM menu_categories WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY position ASC, id ASC",
    )
    .await?;
    any_truncated |= t;
    let (subcategories, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT s.id, s.hash_id, s.category_id, s.name, s.is_active, s.position, s.created_at, s.updated_at FROM menu_subcategories s JOIN menu_categories c ON c.id = s.category_id WHERE s.cafe_id = $1 AND s.is_deleted = FALSE AND c.is_deleted = FALSE ORDER BY s.position ASC, s.id ASC",
    )
    .await?;
    any_truncated |= t;
    let (menu_items, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, category_id, subcategory_id, name, description, food_type, duration, duration_seconds, is_today_available, is_simple_variation, cost_price, selling_price, stock_quantity, quantity, purchase_unit, sort_order_index, created_at, updated_at FROM menu_items WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY sort_order_index ASC, id ASC",
    )
    .await?;
    any_truncated |= t;
    let (menu_item_variations, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT v.id, v.hash_id, v.menu_item_id, v.name, v.quantity, v.purchase_unit, v.is_today_available, v.cost_price, v.selling_price, v.stock_quantity, v.sort_order_index, v.duration, v.duration_seconds, v.created_at, v.updated_at FROM menu_item_variations v JOIN menu_items i ON i.id = v.menu_item_id WHERE v.cafe_id = $1 AND v.is_deleted = FALSE AND i.is_deleted = FALSE ORDER BY v.sort_order_index ASC, v.id ASC",
    )
    .await?;
    any_truncated |= t;
    let (customers, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, phone_number, iso_code, email, created_at, updated_at FROM customers WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (inventory, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT i.id, i.hash_id, i.name, i.short_description, i.purchase_unit, i.current_stock, i.cost_per_unit, COALESCE(st.min_threshold, 5) AS min_threshold, i.is_enabled, i.created_at, i.updated_at FROM inventory i LEFT JOIN stock_thresholds st ON st.inventory_id = i.id AND st.cafe_id = i.cafe_id WHERE i.cafe_id = $1 ORDER BY i.id ASC",
    )
    .await?;
    any_truncated |= t;
    let (orders, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, table_info_id, table_name_text, customer_id, customer_name, phone_number, iso_code, reservation_id, order_type, status, payment_method_name, payment_method_details, cash_received, change_amount, subtotal_amount, discount_amount, tax_amount, other_charges_amount, grand_total, delivery_address, placed_at, preparation_started_at, ready_at, served_at, is_canceled, sort_order_index, created_at, updated_at FROM orders WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY created_at DESC, id DESC",
    )
    .await?;
    any_truncated |= t;
    let (order_items, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT oi.id, oi.hash_id, oi.order_id, oi.item_id, oi.menu_item_id, oi.selected_variation_id, oi.item_name, oi.quantity, oi.selling_price, oi.cost_price, oi.status, oi.is_menu_item, oi.remarks, oi.is_parcel, oi.placed_at, oi.preparation_started_at, oi.ready_at, oi.served_at, oi.created_at, oi.updated_at FROM order_items oi JOIN orders o ON o.id = oi.order_id WHERE oi.cafe_id = $1 AND o.is_deleted = FALSE ORDER BY oi.id ASC",
    )
    .await?;
    any_truncated |= t;
    let (invoices, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, invoice_number, order_id, customer_id, customer_name, phone_number, iso_code, payment_mode_id, payment_method_name, payment_method_details, tax_percentage, taxable_amount, tax_cost, discount_type, discount_amount, total_cost, net_payment_amount, record_amount_paid, tip_amount, tip_percentage, cash_received, change_amount, created_at, updated_at FROM invoices WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY created_at DESC, id DESC",
    )
    .await?;
    any_truncated |= t;
    let (invoice_items, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT ii.id, ii.invoice_id, ii.order_item_id, ii.item_id, ii.item_name, ii.quantity, ii.selling_price, ii.total_price, ii.tax_percentage, ii.tax_amount, ii.discount_amount, ii.created_at FROM invoice_items ii JOIN invoices i ON i.id = ii.invoice_id WHERE ii.cafe_id = $1 AND i.is_deleted = FALSE ORDER BY ii.id ASC",
    )
    .await?;
    any_truncated |= t;
    let (payment_methods, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, icon_code_point, icon_font_family, icon_font_package, is_enabled, created_at, updated_at FROM payment_methods WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (payment_modes, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, payment_method_name, icon_code_point, icon_font_family, is_enabled, created_at, updated_at FROM payment_modes WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (waitlist, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, guest_name, party_size, phone_number, seating_preference, notes, status, assigned_table_id, assigned_table_name, joined_at, seated_at, COALESCE(modification_date, joined_at) AS updated_at FROM walk_in_waitlist WHERE cafe_id = $1 ORDER BY joined_at DESC, id DESC",
    )
    .await?;
    any_truncated |= t;
    let (reservations, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, customer_id, customer_name, phone_number, iso_code, table_id, table_name, reservation_date_time, number_of_people, status, occasion, notes, created_at, updated_at FROM reservations WHERE cafe_id = $1 ORDER BY reservation_date_time DESC, id DESC",
    )
    .await?;
    any_truncated |= t;
    let (employees, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, phone_number, iso_code, position, joining_date, leaving_date, email, salary, total_leaves, created_at, updated_at FROM employees WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (attendance, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, employee_id, employee_name, employee_position, current_status, check_in, check_out, employee_working_durations, working_time_durations, created_at, updated_at FROM attendance WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY id DESC",
    )
    .await?;
    any_truncated |= t;
    let (leaves, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, employee_id, employee_name, employee_position, current_status, start_date, end_date, reason, created_at, updated_at FROM leaves WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY id DESC",
    )
    .await?;
    any_truncated |= t;
    let (expenditure_categories, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, type, icon_code_point, icon_font_family, color_hex, is_custom, is_enabled, created_at, updated_at FROM expenditure_categories WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (expenditures, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, type, category_id, category_name, amount, party_name, date, payment_method, notes, created_at, updated_at FROM expenditures WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY date DESC, id DESC",
    )
    .await?;
    any_truncated |= t;
    let (recipes, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, recipe_original_name, translated_recipe_name, recipe_preparation_time_in_mins, recipe_cooking_time_in_mins, recipe_total_time_in_mins, recipe_servings, recipe_cuisine, recipe_course, recipe_diet, is_bookmark, created_at, updated_at FROM recipes WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (menu_recipes, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, recipe_id, menu_item_id, variation_id, instructions, prep_time_minutes, updated_at FROM menu_recipes WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (combos, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, description, original_price, selling_price, duration, is_active, sort_order_index, creation_date, modification_date FROM combos WHERE cafe_id = $1 AND is_deleted = FALSE ORDER BY sort_order_index ASC, id ASC",
    )
    .await?;
    any_truncated |= t;
    let (combo_items, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT ci.id, ci.hash_id, ci.combo_id, ci.menu_item_id, ci.variation_id, ci.quantity, ci.created_at, ci.updated_at FROM combo_items ci JOIN combos c ON c.id = ci.combo_id WHERE c.cafe_id = $1 AND c.is_deleted = FALSE ORDER BY ci.id ASC",
    )
    .await?;
    any_truncated |= t;
    let (taxes, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, rate_percent, is_default_add, is_enabled, created_at, updated_at FROM taxes WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (discounts, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, value, is_percentage, is_default_add, is_enabled, created_at, updated_at FROM discounts WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (extra_charges, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, name, value, is_percentage, is_default_add, is_enabled, created_at, updated_at FROM extra_charges WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (stock_thresholds, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, inventory_id, min_threshold, reorder_quantity, is_auto_reorder_enabled, preferred_supplier, preferred_unit_cost, created_date, modified_date FROM stock_thresholds WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (stock_alerts, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, inventory_id, inventory_name, current_stock, min_threshold, purchase_unit, severity, status, created_date, resolved_date, remarks FROM stock_alerts WHERE cafe_id = $1 ORDER BY created_date DESC, id DESC",
    )
    .await?;
    any_truncated |= t;
    let (customer_loyalty, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, customer_id, points_balance, lifetime_points_earned, lifetime_points_redeemed, tier, total_spent, total_visits, last_visit_date, created_at, modified_at FROM customer_loyalty WHERE cafe_id = $1 ORDER BY id ASC",
    )
    .await?;
    any_truncated |= t;
    let (business_profiles, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, cafe_name, address_line1, city, state, pincode, phone, gst_number, fssai_license, updated_at FROM business_profiles WHERE cafe_id = $1",
    )
    .await?;
    any_truncated |= t;
    let (app_settings, t) = json_array(
        &state.pool,
        auth.cafe_id,
        row_limit,
        meta,
        "SELECT id, hash_id, setting_key, setting_value, setting_type, description, is_public, updated_at FROM app_settings WHERE cafe_id = $1 ORDER BY setting_key ASC",
    )
    .await?;
    any_truncated |= t;
    let user_activity_logs = match super::activity_logs::caller_visibility(&auth, meta) {
        Ok(super::activity_logs::ViewerVisibility::All) => {
            let (rows, trunc) = json_array(
                &state.pool,
                auth.cafe_id,
                row_limit,
                meta,
                "SELECT id, hash_id, actor_user_id, actor_user_hash_id, actor_username, actor_display_name, actor_role_name, actor_tier, target_user_id, target_user_hash_id, target_username, target_tier, operation_type, module, entity_type, entity_id, title, summary, before_after, day_key, created_at_ms, created_at, updated_at FROM user_activity_logs WHERE cafe_id = $1 ORDER BY created_at_ms DESC, id DESC",
            )
            .await?;
            any_truncated |= trunc;
            rows
        }
        Ok(super::activity_logs::ViewerVisibility::BelowOwner) => {
            let (rows, trunc) = json_array(
                &state.pool,
                auth.cafe_id,
                row_limit,
                meta,
                "SELECT id, hash_id, actor_user_id, actor_user_hash_id, actor_username, actor_display_name, actor_role_name, actor_tier, target_user_id, target_user_hash_id, target_username, target_tier, operation_type, module, entity_type, entity_id, title, summary, before_after, day_key, created_at_ms, created_at, updated_at FROM user_activity_logs WHERE cafe_id = $1 AND actor_tier > 1 AND (target_tier IS NULL OR target_tier > 1) ORDER BY created_at_ms DESC, id DESC",
            )
            .await?;
            any_truncated |= trunc;
            rows
        }
        Err(_) => Value::Array(Vec::new()),
    };
    let now = chrono::Utc::now();
    let array_len = |value: &Value| value.as_array().map_or(0, Vec::len);
    let counts = serde_json::json!({
        "tables": array_len(&table_info),
        "menu_items": array_len(&menu_items),
        "customers": array_len(&customers),
        "orders": array_len(&orders),
        "inventory": array_len(&inventory),
        "waitlist": array_len(&waitlist),
        "reservations": array_len(&reservations),
        "employees": array_len(&employees),
        "recipes": array_len(&recipes),
        "combos": array_len(&combos),
    });
    let mut snapshot_map = serde_json::Map::new();
    for (k, v) in [
        ("version", serde_json::json!(1)),
        ("snapshotVersion", serde_json::json!("1.0.0")),
        ("exportedAt", serde_json::json!(now)),
        ("serverTimestamp", serde_json::json!(now)),
        ("truncated", serde_json::json!(any_truncated)),
        ("table_info", table_info),
        ("categories", categories),
        ("subcategories", subcategories),
        ("menu_items", menu_items),
        ("menu_item_variations", menu_item_variations),
        ("customers", customers),
        ("inventory", inventory),
        ("orders", orders),
        ("order_items", order_items),
        ("invoices", invoices),
        ("invoice_items", invoice_items),
        ("payment_methods", payment_methods),
        ("payment_modes", payment_modes),
        ("waitlist", waitlist),
        ("reservations", reservations),
        ("employees", employees),
        ("attendance", attendance),
        ("leaves", leaves),
        ("expenditure_categories", expenditure_categories),
        ("expenditures", expenditures),
        ("recipes", recipes),
        ("menu_recipes", menu_recipes),
        ("combos", combos),
        ("combo_items", combo_items),
        ("taxes", taxes),
        ("discounts", discounts),
        ("extra_charges", extra_charges),
        ("stock_thresholds", stock_thresholds),
        ("stock_alerts", stock_alerts),
        ("customer_loyalty", customer_loyalty),
        ("business_profiles", business_profiles),
        ("app_settings", app_settings),
        ("user_activity_logs", user_activity_logs),
        ("counts", counts),
        ("server_time", serde_json::json!(now)),
    ] {
        snapshot_map.insert(k.to_owned(), v);
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Synchronization snapshot retrieved successfully.",
        Value::Object(snapshot_map),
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
            match apply_generic_mutation_inner(
                &state,
                meta,
                &auth,
                Some(device_row_id),
                false,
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

async fn batch_activity_logs(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ChunkBatchRequest>,
) -> Result<Response, ApiError> {
    batch_chunk(state, meta, auth, request, "user_activity_logs").await
}

async fn apply_offline_activity_log(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    operation: &str,
    record_hash_id: Option<Uuid>,
    mut payload: Value,
) -> Result<Option<Uuid>, ApiError> {
    if let Some(object) = payload.as_object_mut() {
        object.remove("syncOperation");
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let affected = match operation {
        "CREATE" | "UPDATE" => {
            super::activity_logs::upsert_sync_activity_log_tx(
                &mut transaction,
                auth.cafe_id,
                record_hash_id,
                &payload,
                meta,
            )
            .await?
        }
        "DELETE" => {
            let target_hash_id = record_hash_id.ok_or_else(|| {
                ApiError::validation(
                    meta,
                    "hashId is required when deleting a user_activity_logs record.",
                    "hashId",
                )
            })?;
            super::activity_logs::delete_sync_activity_log_tx(
                &mut transaction,
                auth.cafe_id,
                &auth,
                target_hash_id,
                meta,
            )
            .await?
        }
        _ => {
            return Err(ApiError::validation(
                meta,
                "operation must be CREATE, UPDATE, or DELETE for user_activity_logs.",
                "operation",
            ));
        }
    };
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(Some(affected))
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
    let records = match (
        batch_type,
        request.orders,
        request.invoices,
        request.activity_logs,
    ) {
        ("orders", Some(records), None, None) => records,
        ("invoices", None, Some(records), None) => records,
        ("user_activity_logs", None, None, Some(records)) => records,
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
                .or_else(|| payload.get("hash_id"))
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
                .or_else(|| payload.get("hash_id"))
                .and_then(Value::as_str)
                .and_then(|value| value.parse::<Uuid>().ok());
            let operation = payload
                .get("syncOperation")
                .and_then(Value::as_str)
                .unwrap_or("CREATE");
            let result = match batch_type {
                "orders" => {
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
                }
                "invoices" => {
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
                }
                "user_activity_logs" => {
                    apply_offline_activity_log(
                        state.clone(),
                        meta,
                        auth.clone(),
                        operation,
                        record_hash_id,
                        payload.clone(),
                    )
                    .await
                }
                _ => unreachable!("unexpected batch_type"),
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
    let processed_key = match batch_type {
        "orders" => "processedOrderHashIds",
        "invoices" => "processedInvoiceHashIds",
        "user_activity_logs" => "processedActivityLogHashIds",
        _ => "processedHashIds",
    };
    response_data[processed_key] = serde_json::to_value(processed_record_hash_ids)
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

pub(super) struct PullEntitySpec {
    pub(super) entity_type: &'static str,
    pub(super) permission: &'static str,
    pub(super) hash_select: &'static str,
    pub(super) ts_expr: &'static str,
    pub(super) from_clause: &'static str,
    pub(super) select_cols: &'static str,
}

pub(super) const PULL_ENTITY_SPECS: &[PullEntitySpec] = &[
    PullEntitySpec {
        entity_type: "table_info",
        permission: "tables:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "table_info t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.table_label, t.table_no, t.color_value, t.sort_order_index, t.nos_of_chairs, t.is_active, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "categories",
        permission: "menu:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "menu_categories t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.name, t.is_active, t.position, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "subcategories",
        permission: "menu:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "menu_subcategories t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.category_id, t.name, t.is_active, t.position, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "menu_items",
        permission: "menu:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "menu_items t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.category_id, t.subcategory_id, t.name, t.description, t.food_type, t.duration, t.duration_seconds, t.is_today_available, t.is_simple_variation, t.cost_price, t.selling_price, t.stock_quantity, t.quantity, t.purchase_unit, t.sort_order_index, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "menu_item_variations",
        permission: "menu:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "menu_item_variations t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.menu_item_id, t.name, t.quantity, t.purchase_unit, t.is_today_available, t.cost_price, t.selling_price, t.stock_quantity, t.sort_order_index, t.duration, t.duration_seconds, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "customers",
        permission: "customers:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "customers t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.name, t.phone_number, t.iso_code, t.email, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "inventory",
        permission: "inventory:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "inventory t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.name, t.short_description, t.purchase_unit, t.current_stock, t.cost_per_unit, t.is_enabled, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "orders",
        permission: "orders:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "orders t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.table_info_id, t.table_name_text, t.customer_id, t.customer_name, t.phone_number, t.iso_code, t.reservation_id, t.order_type, t.status, t.subtotal_amount, t.discount_amount, t.tax_amount, t.other_charges_amount, t.grand_total, t.sort_order_index, t.placed_at, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "order_items",
        permission: "orders:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "order_items t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.order_id, t.item_id, t.menu_item_id, t.selected_variation_id, t.item_name, t.quantity, t.selling_price, t.cost_price, t.status, t.remarks, t.is_parcel, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "invoices",
        permission: "invoices:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "invoices t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.invoice_number, t.order_id, t.customer_id, t.customer_name, t.phone_number, t.payment_mode_id, t.payment_method_name, t.tax_percentage, t.taxable_amount, t.tax_cost, t.discount_amount, t.net_payment_amount, t.record_amount_paid, t.tip_amount, t.cash_received, t.change_amount, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "invoice_items",
        permission: "invoices:read",
        hash_select: "NULL::uuid",
        ts_expr: "t.created_at",
        from_clause: "invoice_items t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.invoice_id, t.order_item_id, t.item_id, t.item_name, t.quantity, t.selling_price, t.total_price, t.created_at",
    },
    PullEntitySpec {
        entity_type: "payment_modes",
        permission: "settings:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "payment_modes t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.payment_method_name, t.icon_code_point, t.icon_font_family, t.is_enabled, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "payment_methods",
        permission: "settings:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "payment_methods t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.name, t.icon_code_point, t.icon_font_family, t.icon_font_package, t.is_enabled, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "waitlist",
        permission: "tables:read",
        hash_select: "t.hash_id",
        ts_expr: "COALESCE(t.modification_date, t.joined_at)",
        from_clause: "walk_in_waitlist t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.guest_name, t.party_size, t.phone_number, t.seating_preference, t.notes, t.status, t.assigned_table_id, t.assigned_table_name, t.joined_at, t.seated_at, COALESCE(t.modification_date, t.joined_at) AS updated_at",
    },
    PullEntitySpec {
        entity_type: "reservations",
        permission: "tables:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "reservations t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.customer_id, t.customer_name, t.phone_number, t.iso_code, t.table_id, t.table_name, t.reservation_date_time, t.number_of_people, t.status, t.occasion, t.notes, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "employees",
        permission: "staff:manage",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "employees t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.name, t.phone_number, t.iso_code, t.position, t.joining_date, t.leaving_date, t.email, t.salary, t.total_leaves, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "attendance",
        permission: "staff:manage",
        hash_select: "NULL::uuid",
        ts_expr: "t.updated_at",
        from_clause: "attendance t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.employee_id, t.employee_name, t.employee_position, t.current_status, t.check_in, t.check_out, t.employee_working_durations, t.working_time_durations, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "leaves",
        permission: "staff:manage",
        hash_select: "NULL::uuid",
        ts_expr: "t.updated_at",
        from_clause: "leaves t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.employee_id, t.employee_name, t.employee_position, t.current_status, t.start_date, t.end_date, t.reason, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "expenditure_categories",
        permission: "staff:manage",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "expenditure_categories t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.name, t.type, t.icon_code_point, t.icon_font_family, t.color_hex, t.is_custom, t.is_enabled, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "expenditures",
        permission: "staff:manage",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "expenditures t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.type, t.category_id, t.category_name, t.amount, t.party_name, t.date, t.payment_method, t.notes, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "recipes",
        permission: "menu:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "recipes t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.recipe_original_name, t.translated_recipe_name, t.recipe_preparation_time_in_mins, t.recipe_cooking_time_in_mins, t.recipe_total_time_in_mins, t.recipe_servings, t.recipe_cuisine, t.recipe_course, t.recipe_diet, t.is_bookmark, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "menu_recipes",
        permission: "menu:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "menu_recipes t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.recipe_id, t.menu_item_id, t.variation_id, t.instructions, t.prep_time_minutes, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "combos",
        permission: "menu:read",
        hash_select: "t.hash_id",
        ts_expr: "t.modification_date",
        from_clause: "combos t WHERE t.cafe_id = $1 AND t.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.name, t.description, t.original_price, t.selling_price, t.duration, t.is_active, t.sort_order_index, t.creation_date, t.modification_date",
    },
    PullEntitySpec {
        entity_type: "combo_items",
        permission: "menu:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "combo_items t JOIN combos c ON c.id = t.combo_id WHERE c.cafe_id = $1 AND c.is_deleted = FALSE",
        select_cols: "t.id, t.hash_id, t.combo_id, t.menu_item_id, t.variation_id, t.quantity, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "taxes",
        permission: "settings:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "taxes t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.name, t.rate_percent, t.is_default_add, t.is_enabled, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "discounts",
        permission: "settings:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "discounts t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.name, t.value, t.is_percentage, t.is_default_add, t.is_enabled, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "extra_charges",
        permission: "settings:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "extra_charges t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.name, t.value, t.is_percentage, t.is_default_add, t.is_enabled, t.created_at, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "stock_thresholds",
        permission: "inventory:read",
        hash_select: "t.hash_id",
        ts_expr: "t.modified_date",
        from_clause: "stock_thresholds t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.inventory_id, t.min_threshold, t.reorder_quantity, t.is_auto_reorder_enabled, t.preferred_supplier, t.preferred_unit_cost, t.created_date, t.modified_date",
    },
    PullEntitySpec {
        entity_type: "stock_alerts",
        permission: "inventory:read",
        hash_select: "t.hash_id",
        ts_expr: "COALESCE(t.resolved_date, t.created_date)",
        from_clause: "stock_alerts t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.inventory_id, t.inventory_name, t.current_stock, t.min_threshold, t.purchase_unit, t.severity, t.status, t.created_date, t.resolved_date, t.remarks",
    },
    PullEntitySpec {
        entity_type: "customer_loyalty",
        permission: "customers:read",
        hash_select: "t.hash_id",
        ts_expr: "t.modified_at",
        from_clause: "customer_loyalty t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.customer_id, t.points_balance, t.lifetime_points_earned, t.lifetime_points_redeemed, t.tier, t.total_spent, t.total_visits, t.last_visit_date, t.created_at, t.modified_at",
    },
    PullEntitySpec {
        entity_type: "business_profiles",
        permission: "settings:read",
        hash_select: "NULL::uuid",
        ts_expr: "t.updated_at",
        from_clause: "business_profiles t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.cafe_name, t.address_line1, t.city, t.state, t.pincode, t.phone, t.gst_number, t.fssai_license, t.updated_at",
    },
    PullEntitySpec {
        entity_type: "app_settings",
        permission: "settings:read",
        hash_select: "t.hash_id",
        ts_expr: "t.updated_at",
        from_clause: "app_settings t WHERE t.cafe_id = $1",
        select_cols: "t.id, t.hash_id, t.setting_key, t.setting_value, t.setting_type, t.description, t.is_public, t.updated_at",
    },
];

pub(super) fn has_pull_permission(auth: &AuthContext, required: &str) -> bool {
    auth.has_permission(required) || auth.has_permission("sync:read")
}

struct PullChangeRow {
    id: i64,
    entity_type: &'static str,
    cursor_key: &'static str,
    record_hash_id: Option<Uuid>,
    payload: Value,
    sync_ts: DateTime<Utc>,
}

async fn pull(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<DeviceQuery>,
) -> Result<Response, ApiError> {
    require_sync_permission(&auth, "sync:read", meta)?;
    let limit = query.limit.unwrap_or(200).clamp(1, 500);
    let epoch = DateTime::<Utc>::from_timestamp(0, 0).unwrap_or_else(Utc::now);

    let mut requested: Vec<String> = Vec::new();
    if let Some(ref single) = query._entity_type
        && !single.trim().is_empty()
    {
        requested.push(normalize_entity_type(single).to_owned());
    }
    if let Some(ref multi) = query.entity_types {
        for raw in multi.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            requested.push(normalize_entity_type(raw).to_owned());
        }
    }

    let specs: Vec<&PullEntitySpec> = PULL_ENTITY_SPECS
        .iter()
        .filter(|spec| {
            has_pull_permission(&auth, spec.permission)
                && (requested.is_empty() || requested.iter().any(|r| r == spec.entity_type))
        })
        .collect();

    let device_row_id = if let Some(raw_device) = query
        ._device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if raw_device.len() > 160 {
            return Err(ApiError::validation(
                meta,
                "device_id must not exceed 160 characters.",
                "device_id",
            ));
        }
        let id = sqlx::query_scalar::<_, i64>(
            r#"
            INSERT INTO sync_devices (cafe_id, device_id, user_id, last_seen_at)
            VALUES ($1, $2, $3, NOW())
            ON CONFLICT (cafe_id, device_id)
            DO UPDATE SET last_seen_at = NOW(), user_id = EXCLUDED.user_id
            RETURNING id
            "#,
        )
        .bind(auth.cafe_id)
        .bind(raw_device)
        .bind(auth.user_id)
        .fetch_one(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        Some(id)
    } else {
        None
    };

    let mut saved_cursors: std::collections::HashMap<String, (DateTime<Utc>, i64)> =
        std::collections::HashMap::new();
    if let Some(dev_id) = device_row_id
        && query.cursor.is_none()
    {
        let rows = sqlx::query(
            "SELECT entity_type, last_synced_at, last_synced_id \
             FROM sync_cursors WHERE cafe_id = $1 AND device_id = $2",
        )
        .bind(auth.cafe_id)
        .bind(dev_id)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        for row in rows {
            let et: String = row
                .try_get("entity_type")
                .map_err(|error| ApiError::internal(meta, error))?;
            let at: DateTime<Utc> = row
                .try_get("last_synced_at")
                .map_err(|error| ApiError::internal(meta, error))?;
            let id: i64 = row
                .try_get("last_synced_id")
                .map_err(|error| ApiError::internal(meta, error))?;
            saved_cursors.insert(et, (at, id));
        }
    }

    let mut all_changes: Vec<PullChangeRow> = Vec::new();
    let per_table_fetch = limit + 1;
    let mut min_since_for_tombstones: Option<DateTime<Utc>> = None;

    for spec in &specs {
        let (since_ts, since_id) = if let Some(explicit) = query.cursor {
            (explicit, query.cursor_id.unwrap_or(0))
        } else if let Some(&(ts, id)) = saved_cursors.get(spec.entity_type) {
            (ts, id)
        } else {
            (epoch, 0)
        };
        min_since_for_tombstones = Some(match min_since_for_tombstones {
            Some(prev) => prev.min(since_ts),
            None => since_ts,
        });

        let sql = format!(
            r#"
            SELECT id, record_hash_id, _sync_ts, row_to_json(row_data)::jsonb AS row_json
            FROM (
                SELECT {hash_select} AS record_hash_id, {ts_expr} AS _sync_ts, {select_cols}
                FROM {from_clause}
            ) row_data
            WHERE _sync_ts > $2 OR (_sync_ts = $2 AND id > $3)
            ORDER BY _sync_ts ASC, id ASC
            LIMIT $4
            "#,
            hash_select = spec.hash_select,
            ts_expr = spec.ts_expr,
            select_cols = spec.select_cols,
            from_clause = spec.from_clause,
        );
        let rows = sqlx::query(&sql)
            .bind(auth.cafe_id)
            .bind(since_ts)
            .bind(since_id)
            .bind(per_table_fetch)
            .fetch_all(&state.pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        for row in rows {
            all_changes.push(PullChangeRow {
                id: row
                    .try_get("id")
                    .map_err(|error| ApiError::internal(meta, error))?,
                entity_type: spec.entity_type,
                cursor_key: spec.entity_type,
                record_hash_id: row
                    .try_get("record_hash_id")
                    .map_err(|error| ApiError::internal(meta, error))?,
                sync_ts: row
                    .try_get("_sync_ts")
                    .map_err(|error| ApiError::internal(meta, error))?,
                payload: transform_snapshot_row(
                    row.try_get("row_json")
                        .map_err(|error| ApiError::internal(meta, error))?,
                ),
            });
        }
    }

    let wants_activity_logs =
        requested.is_empty() || requested.iter().any(|r| r == "user_activity_logs");
    if wants_activity_logs
        && let Ok(visibility) = super::activity_logs::caller_visibility(&auth, meta)
    {
        let include_owner_tier = visibility == super::activity_logs::ViewerVisibility::All;
        let cursor_key: &'static str = if include_owner_tier {
            "user_activity_logs"
        } else {
            "user_activity_logs_below_owner"
        };
        let (since_ts, since_id) = if let Some(explicit) = query.cursor {
            (explicit, query.cursor_id.unwrap_or(0))
        } else if let Some(&(ts, id)) = saved_cursors.get(cursor_key) {
            (ts, id)
        } else {
            (epoch, 0)
        };
        min_since_for_tombstones = Some(match min_since_for_tombstones {
            Some(prev) => prev.min(since_ts),
            None => since_ts,
        });
        let rows = sqlx::query(
            r#"
            SELECT id, hash_id AS record_hash_id, updated_at AS _sync_ts,
                   row_to_json(t)::jsonb AS row_json
            FROM (
                SELECT id, hash_id, actor_user_id, actor_user_hash_id, actor_username,
                       actor_display_name, actor_role_name, actor_tier,
                       target_user_id, target_user_hash_id, target_username, target_tier,
                       operation_type, module, entity_type, entity_id,
                       title, summary, before_after, day_key, created_at_ms, created_at, updated_at
                FROM user_activity_logs
                WHERE cafe_id = $1
                  AND ($2::bool OR (actor_tier > 1 AND (target_tier IS NULL OR target_tier > 1)))
                  AND (updated_at > $3 OR (updated_at = $3 AND id > $4))
                ORDER BY updated_at ASC, id ASC
                LIMIT $5
            ) t
            "#,
        )
        .bind(auth.cafe_id)
        .bind(include_owner_tier)
        .bind(since_ts)
        .bind(since_id)
        .bind(per_table_fetch)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        for row in rows {
            all_changes.push(PullChangeRow {
                id: row
                    .try_get("id")
                    .map_err(|error| ApiError::internal(meta, error))?,
                entity_type: "user_activity_logs",
                cursor_key,
                record_hash_id: row
                    .try_get("record_hash_id")
                    .map_err(|error| ApiError::internal(meta, error))?,
                sync_ts: row
                    .try_get("_sync_ts")
                    .map_err(|error| ApiError::internal(meta, error))?,
                payload: transform_snapshot_row(
                    row.try_get("row_json")
                        .map_err(|error| ApiError::internal(meta, error))?,
                ),
            });
        }
    }

    all_changes.sort_by(|a, b| {
        a.sync_ts
            .cmp(&b.sync_ts)
            .then_with(|| a.entity_type.cmp(b.entity_type))
            .then_with(|| a.id.cmp(&b.id))
    });
    let has_more = (all_changes.len() as i64) > limit;
    if has_more {
        all_changes.truncate(limit as usize);
    }

    let tombstone_since = min_since_for_tombstones.or(query.cursor).unwrap_or(epoch);
    let tombstones = if requested.is_empty() {
        sqlx::query(
            r#"
            SELECT entity_type, record_hash_id, deleted_at
            FROM sync_tombstones
            WHERE cafe_id = $1 AND deleted_at > $2
            ORDER BY deleted_at ASC, id ASC
            LIMIT 500
            "#,
        )
        .bind(auth.cafe_id)
        .bind(tombstone_since)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
    } else {
        sqlx::query(
            r#"
            SELECT entity_type, record_hash_id, deleted_at
            FROM sync_tombstones
            WHERE cafe_id = $1 AND deleted_at > $2 AND entity_type = ANY($3)
            ORDER BY deleted_at ASC, id ASC
            LIMIT 500
            "#,
        )
        .bind(auth.cafe_id)
        .bind(tombstone_since)
        .bind(&requested)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
    };
    let tombstone_items: Vec<Value> = tombstones
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "entity_type": row.try_get::<String, _>("entity_type")?,
                "record_hash_id": row.try_get::<Uuid, _>("record_hash_id")?,
                "deleted_at": row.try_get::<DateTime<Utc>, _>("deleted_at")?,
            }))
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;

    let mut per_entity_max: std::collections::BTreeMap<&'static str, (DateTime<Utc>, i64)> =
        std::collections::BTreeMap::new();
    for item in &all_changes {
        per_entity_max
            .entry(item.cursor_key)
            .and_modify(|entry| {
                if (item.sync_ts, item.id) > *entry {
                    *entry = (item.sync_ts, item.id);
                }
            })
            .or_insert((item.sync_ts, item.id));
    }

    if let Some(dev_id) = device_row_id
        && !per_entity_max.is_empty()
    {
        for (entity_type, (ts, id)) in &per_entity_max {
            let _ = sqlx::query(
                r#"
                INSERT INTO sync_cursors (cafe_id, device_id, entity_type, last_synced_at, last_synced_id, updated_at)
                VALUES ($1, $2, $3, $4, $5, NOW())
                ON CONFLICT (cafe_id, device_id, entity_type)
                DO UPDATE SET last_synced_at = EXCLUDED.last_synced_at,
                              last_synced_id = EXCLUDED.last_synced_id,
                              updated_at = NOW()
                "#,
            )
            .bind(auth.cafe_id)
            .bind(dev_id)
            .bind(*entity_type)
            .bind(*ts)
            .bind(*id)
            .execute(&state.pool)
            .await;
        }
    }

    let now = Utc::now();
    let (next_cursor, next_cursor_id) = all_changes
        .last()
        .map(|last| (last.sync_ts, last.id))
        .unwrap_or((query.cursor.unwrap_or(now), 0));

    let items: Vec<Value> = all_changes
        .into_iter()
        .map(|row| {
            serde_json::json!({
                "id": row.id,
                "entity_type": row.entity_type,
                "operation": "UPSERT",
                "record_hash_id": row.record_hash_id,
                "payload": row.payload,
                "updated_at": row.sync_ts,
                "created_at": row.sync_ts,
                "status": "COMPLETED"
            })
        })
        .collect();

    Ok(success(
        meta,
        StatusCode::OK,
        "Incremental synchronization data retrieved successfully.",
        serde_json::json!({
            "items": items,
            "tombstones": tombstone_items,
            "has_more": has_more,
            "cursor": next_cursor,
            "next_cursor_id": next_cursor_id,
            "entity_cursors": per_entity_max.into_iter().map(|(k, (ts, id))| {
                (k.to_owned(), serde_json::json!({ "last_synced_at": ts, "last_synced_id": id }))
            }).collect::<serde_json::Map<String, Value>>(),
            "server_time": now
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
    if request.mutations.len() > 200 {
        return Err(ApiError::validation(
            meta,
            "mutations must contain at most 200 entries.",
            "mutations",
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
        DO UPDATE SET last_seen_at = NOW(), user_id = EXCLUDED.user_id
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
        let entity_type = normalize_entity_type(&mutation.entity_type);
        let allowed_op = matches!(
            mutation.operation.as_str(),
            "CREATE" | "UPDATE" | "DELETE" | "REORDER"
        ) || (entity_type == "invoices"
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
                 source_device_id, status, created_by, updated_by)
            VALUES ($1, $2, $3, $4, $5, $6, 'PENDING', $7, $7)
            "#,
        )
        .bind(auth.cafe_id)
        .bind(entity_type)
        .bind(mutation.operation)
        .bind(mutation.record_hash_id)
        .bind(mutation.payload)
        .bind(device_id)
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
    state.trigger_outbox_relay();
    Ok(success(
        meta,
        StatusCode::ACCEPTED,
        "Offline mutations queued for synchronization.",
        serde_json::json!({"device_row_id": device_id}),
    ))
}

async fn list_conflicts(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<ConflictsQuery>,
) -> Result<Response, ApiError> {
    require_sync_permission(&auth, "sync:read", meta)?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    if let Some(ref st) = query.state
        && !matches!(st.trim(), "open" | "resolved" | "rejected")
    {
        return Err(ApiError::validation(
            meta,
            "state must be open, resolved, or rejected.",
            "state",
        ));
    }
    let rows = sqlx::query(
        r#"
        SELECT sc.id, sd.device_id AS device_name, sc.entity_type, sc.record_hash_id,
               sc.client_payload, sc.server_payload, sc.conflict_state,
               sc.created_at, sc.resolved_at
        FROM sync_conflicts sc
        LEFT JOIN sync_devices sd ON sd.id = sc.device_id
        WHERE sc.cafe_id = $1
          AND ($2::text IS NULL OR sc.conflict_state = $2)
        ORDER BY sc.created_at DESC, sc.id DESC
        LIMIT $3
        "#,
    )
    .bind(auth.cafe_id)
    .bind(
        query
            .state
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    )
    .bind(limit)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let conflicts: Vec<Value> = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "id": row.try_get::<i64, _>("id")?,
                "device_id": row.try_get::<Option<String>, _>("device_name")?,
                "entity_type": row.try_get::<String, _>("entity_type")?,
                "record_hash_id": row.try_get::<Uuid, _>("record_hash_id")?,
                "client_payload": row.try_get::<Value, _>("client_payload")?,
                "server_payload": row.try_get::<Option<Value>, _>("server_payload")?,
                "conflict_state": row.try_get::<String, _>("conflict_state")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?,
                "resolved_at": row.try_get::<Option<DateTime<Utc>>, _>("resolved_at")?,
            }))
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Sync conflicts retrieved successfully.",
        conflicts,
    ))
}

async fn resolve_conflict(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(conflict_id): Path<i64>,
    Json(request): Json<ResolveConflictRequest>,
) -> Result<Response, ApiError> {
    require_sync_permission(&auth, "sync:write", meta)?;
    let resolution = request.resolution.trim();
    if !matches!(resolution, "client_wins" | "server_wins" | "reject") {
        return Err(ApiError::validation(
            meta,
            "resolution must be client_wins, server_wins, or reject.",
            "resolution",
        ));
    }

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        SELECT id, device_id, entity_type, record_hash_id, client_payload, conflict_state
        FROM sync_conflicts
        WHERE id = $1 AND cafe_id = $2
        FOR UPDATE
        "#,
    )
    .bind(conflict_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;

    let conflict_state: String = row
        .try_get("conflict_state")
        .map_err(|error| ApiError::internal(meta, error))?;
    if conflict_state != "open" {
        return Err(ApiError::conflict(meta));
    }
    let device_id: Option<i64> = row
        .try_get("device_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let entity_type: String = row
        .try_get("entity_type")
        .map_err(|error| ApiError::internal(meta, error))?;
    let record_hash_id: Uuid = row
        .try_get("record_hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let client_payload: Value = row
        .try_get("client_payload")
        .map_err(|error| ApiError::internal(meta, error))?;
    let next_state = if resolution == "reject" {
        "rejected"
    } else {
        "resolved"
    };
    sqlx::query("UPDATE sync_conflicts SET conflict_state = $1, resolved_at = NOW() WHERE id = $2")
        .bind(next_state)
        .bind(conflict_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "sync.conflict_resolved",
        "sync_conflict",
        Some(record_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    if resolution == "client_wins" {
        apply_generic_mutation_inner(
            &state,
            meta,
            &auth,
            device_id,
            true,
            &entity_type,
            "UPDATE",
            Some(record_hash_id),
            client_payload,
        )
        .await?;
    }

    Ok(success(
        meta,
        StatusCode::OK,
        "Sync conflict resolved successfully.",
        serde_json::json!({
            "id": conflict_id,
            "conflict_state": next_state,
            "resolution": resolution,
        }),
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

pub(super) fn require_sync_permission(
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

pub(super) fn require_any_sync_permission(
    auth: &AuthContext,
    permissions: &[&str],
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if permissions.iter().any(|perm| auth.has_permission(perm)) {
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

    #[test]
    fn deserializes_flutter_activity_logs_chunk_contract() {
        let request: ChunkBatchRequest = serde_json::from_value(serde_json::json!({
            "cafeId": "coozy_cafe_main",
            "deviceId": "pos_terminal_01",
            "batchSessionId": "act_sync_456",
            "chunkIndex": 1,
            "totalChunks": 2,
            "batchSize": 20,
            "isLastBatch": false,
            "activityLogs": [{"hashId": "b9ac86ed-28ee-4a0b-bca3-641f0a8f48f0"}]
        }))
        .expect("Flutter activity log chunk JSON should deserialize");

        assert_eq!(request.batch_session_id, "act_sync_456");
        assert_eq!(request.chunk_index, 1);
        assert_eq!(request.total_chunks, 2);
        assert_eq!(
            request
                .activity_logs
                .expect("activity_logs should be present")
                .len(),
            1
        );
    }
}

pub(super) fn transform_snapshot_row(value: Value) -> Value {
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

    #[test]
    fn normalize_entity_type_and_conflict_timestamp_behave_cleanly() {
        use super::{PULL_ENTITY_SPECS, is_stale_client_update, normalize_entity_type};
        use chrono::{Duration, Utc};

        assert_eq!(normalize_entity_type("menuItems"), "menu_items");
        assert_eq!(normalize_entity_type("walkInWaitlist"), "waitlist");
        assert_eq!(normalize_entity_type("paymentModes"), "payment_modes");
        assert_eq!(normalize_entity_type("tables"), "table_info");
        assert!(PULL_ENTITY_SPECS.len() >= 30);

        let now = Utc::now();
        assert!(is_stale_client_update(
            Some(now - Duration::seconds(10)),
            now
        ));
        assert!(!is_stale_client_update(Some(now), now));
        assert!(!is_stale_client_update(None, now));
    }

    #[test]
    fn menu_sync_helpers_support_flutter_text_quantity_and_permissions() {
        use crate::error::RequestMeta;
        use crate::http::{
            auth::AuthContext,
            sync::require_any_sync_permission,
            validation::{json_quantity_text, resolve_quantity_with_unit},
        };

        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        let chef = AuthContext::for_test(1, &["chef"], &["sold_out:write"]);
        assert!(
            require_any_sync_permission(&chef, &["menu:write", "sold_out:write"], meta).is_ok()
        );
        assert!(require_any_sync_permission(&chef, &["menu:write"], meta).is_err());

        let payload = serde_json::json!({
            "quantity": 1,
            "purchaseUnit": "Unit"
        });
        assert_eq!(
            resolve_quantity_with_unit(
                json_quantity_text(&payload, &["quantity"]),
                payload.get("purchaseUnit").and_then(|v| v.as_str()),
            )
            .as_deref(),
            Some("1")
        );
    }

    #[test]
    fn deserializes_subcategory_and_combo_reorder_sync_contracts() {
        let sub_reorder: crate::http::sync::BatchMutationsRequest =
            serde_json::from_value(serde_json::json!({
                "cafeId": "coozy_cafe_main",
                "deviceId": "pos_terminal_01",
                "batchId": "batch_sub_reorder",
                "clientTimestamp": "2026-01-01T12:00:00Z",
                "mutations": [{
                    "mutationId": 101,
                    "entityType": "subcategories",
                    "operation": "REORDER",
                    "createdAt": "2026-01-01T11:59:00Z",
                    "payload": {
                        "items": [
                            { "hashId": Uuid::new_v4(), "position": 0 },
                            { "hashId": Uuid::new_v4(), "position": 1 }
                        ]
                    }
                }, {
                    "mutationId": 102,
                    "entityType": "combos",
                    "operation": "REORDER",
                    "createdAt": "2026-01-01T11:59:01Z",
                    "payload": {
                        "items": [
                            { "hashId": Uuid::new_v4(), "sortOrderIndex": 0 },
                            { "hashId": Uuid::new_v4(), "sortOrderIndex": 1 }
                        ]
                    }
                }]
            }))
            .expect("subcategory and combo REORDER sync contract should deserialize");
        assert_eq!(sub_reorder.mutations.len(), 2);
    }
}
