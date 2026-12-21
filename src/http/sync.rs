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
    let counts = sqlx::query(
        r#"
        SELECT
          (SELECT COUNT(*) FROM menu_items WHERE cafe_id = $1) AS menu_items,
          (SELECT COUNT(*) FROM table_info WHERE cafe_id = $1) AS tables,
          (SELECT COUNT(*) FROM customers WHERE cafe_id = $1) AS customers,
          (SELECT COUNT(*) FROM orders WHERE cafe_id = $1 AND is_deleted = FALSE) AS orders,
          (SELECT COUNT(*) FROM inventory WHERE cafe_id = $1) AS inventory,
          (SELECT COUNT(*) FROM walk_in_waitlist WHERE cafe_id = $1) AS waitlist
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Synchronization snapshot retrieved successfully.",
        serde_json::json!({
            "menu_items": counts.try_get::<i64, _>("menu_items").map_err(|error| ApiError::internal(meta, error))?,
            "tables": counts.try_get::<i64, _>("tables").map_err(|error| ApiError::internal(meta, error))?,
            "customers": counts.try_get::<i64, _>("customers").map_err(|error| ApiError::internal(meta, error))?,
            "orders": counts.try_get::<i64, _>("orders").map_err(|error| ApiError::internal(meta, error))?,
            "inventory": counts.try_get::<i64, _>("inventory").map_err(|error| ApiError::internal(meta, error))?,
            "waitlist": counts.try_get::<i64, _>("waitlist").map_err(|error| ApiError::internal(meta, error))?,
            "server_time": chrono::Utc::now()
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
    let mutations = request
        .mutations
        .into_iter()
        .map(|mutation| {
            let payload = serde_json::json!({
                "mutationId": mutation.mutation_id,
                "createdAt": mutation.created_at,
                "clientTimestamp": client_timestamp,
                "payload": mutation.payload
            });
            QueueMutation {
                mutation_id: Some(mutation.mutation_id),
                entity_type: mutation.entity_type,
                operation: mutation.operation,
                record_hash_id: mutation.record_hash_id,
                payload,
            }
        })
        .collect();
    batch_request(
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
    let failures = mutation_ids
        .iter()
        .map(|mutation_id| {
            update_sync_queue_item(
                &state,
                auth.cafe_id,
                auth.user_id,
                device_row_id,
                Some(*mutation_id),
                &batch_id,
                1,
                None,
                "FAILED",
                Some("This mutation type is not yet supported for online application."),
                meta,
            )
        })
        .collect::<Vec<_>>();
    for result in failures {
        result.await?;
    }

    Ok(success(
        meta,
        StatusCode::OK,
        "Synchronization mutations accepted.",
        serde_json::json!({
            "batchId": request.batch_id,
            "totalCount": mutation_ids.len(),
            "successCount": 0,
            "failureCount": mutation_ids.len(),
            "processedMutationIds": [],
            "failures": mutation_ids.iter().map(|mutation_id| serde_json::json!({
                "mutationId": mutation_id,
                "code": "UNSUPPORTED_MUTATION",
                "message": "This mutation type is not yet supported for online application."
            })).collect::<Vec<_>>()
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
    batch_request(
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
                if let Some(mutation_id) = mutation_id {
                    failures.push(serde_json::json!({
                        "mutationId": mutation_id,
                        "recordHashId": record_hash_id,
                        "code": code,
                        "message": message,
                    }));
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
                    "FAILED",
                    Some(message),
                    meta,
                )
                .await?;
            }
        }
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
) -> Result<(), ApiError> {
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
    if !received_chunks.contains(&chunk_index) {
        let mut updated_chunks = received_chunks;
        updated_chunks.push(chunk_index);
        for mutation in mutations {
            if !matches!(
                mutation.operation.as_str(),
                "CREATE" | "UPDATE" | "DELETE" | "REORDER"
            ) {
                return Err(ApiError::validation(
                    meta,
                    "operation must be CREATE, UPDATE, DELETE, or REORDER.",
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
    Ok(())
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
    let _ = (&query._device_id, &query._entity_type);
    let cursor = query.cursor.unwrap_or_else(|| {
        chrono::DateTime::<chrono::Utc>::from_timestamp(-1, 0).unwrap_or_else(chrono::Utc::now)
    });
    let rows = sqlx::query(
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
    .map_err(|error| ApiError::internal(meta, error))?;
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
    Ok(success(
        meta,
        StatusCode::OK,
        "Incremental synchronization data retrieved successfully.",
        serde_json::json!({"items": items, "server_time": chrono::Utc::now()}),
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
        if !matches!(
            mutation.operation.as_str(),
            "CREATE" | "UPDATE" | "DELETE" | "REORDER"
        ) {
            return Err(ApiError::validation(
                meta,
                "operation must be CREATE, UPDATE, DELETE, or REORDER.",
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
