use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use crate::error::{ApiError, RequestMeta};

use super::{
    AppState,
    auth::{self, AuthContext},
    success, workers,
};

#[derive(Debug, Deserialize)]
struct ListFailedQuery {
    limit: Option<i64>,
}

#[derive(Debug, Serialize)]
struct FailedOutboxEvent {
    event_id: Uuid,
    event_type: String,
    aggregate_id: Uuid,
    attempts: i32,
    last_error: Option<String>,
    created_at: DateTime<Utc>,
    next_attempt_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct ReplaySummary {
    replayed_count: u64,
}

#[derive(Debug, Deserialize)]
struct ReplayFailedBody {
    limit: Option<i64>,
}

pub(super) fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/admin/outbox/failed", get(list_failed_outbox))
        .route(
            "/api/v1/admin/outbox/{event_id}/replay",
            post(replay_single_outbox),
        )
        .route(
            "/api/v1/admin/outbox/replay-failed",
            post(replay_failed_outbox),
        )
        .route_layer(middleware::from_fn_with_state(state, auth::authenticate))
}

fn require_outbox_admin(auth_ctx: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth_ctx.has_role("superuser") || auth_ctx.has_role("owner") || auth_ctx.has_role("admin") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn list_failed_outbox(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth_ctx): Extension<AuthContext>,
    Query(query): Query<ListFailedQuery>,
) -> Result<Response, ApiError> {
    require_outbox_admin(&auth_ctx, meta)?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let rows = sqlx::query(
        r#"
        SELECT event_id, event_type, aggregate_id, attempts, last_error, created_at, next_attempt_at
        FROM outbox_events
        WHERE cafe_id = $1
          AND published_at IS NULL
          AND attempts >= $2
        ORDER BY next_attempt_at DESC, id DESC
        LIMIT $3
        "#,
    )
    .bind(auth_ctx.cafe_id)
    .bind(workers::MAX_OUTBOX_ATTEMPTS)
    .bind(limit)
    .fetch_all(state.pool())
    .await
    .map_err(|error| ApiError::dependency_unavailable(meta, error))?;

    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push(FailedOutboxEvent {
            event_id: row
                .try_get("event_id")
                .map_err(|e| ApiError::internal(meta, e))?,
            event_type: row
                .try_get("event_type")
                .map_err(|e| ApiError::internal(meta, e))?,
            aggregate_id: row
                .try_get("aggregate_id")
                .map_err(|e| ApiError::internal(meta, e))?,
            attempts: row
                .try_get("attempts")
                .map_err(|e| ApiError::internal(meta, e))?,
            last_error: row
                .try_get("last_error")
                .map_err(|e| ApiError::internal(meta, e))?,
            created_at: row
                .try_get("created_at")
                .map_err(|e| ApiError::internal(meta, e))?,
            next_attempt_at: row
                .try_get("next_attempt_at")
                .map_err(|e| ApiError::internal(meta, e))?,
        });
    }

    Ok(success(
        meta,
        StatusCode::OK,
        "Failed outbox events retrieved.",
        items,
    ))
}

async fn replay_single_outbox(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth_ctx): Extension<AuthContext>,
    Path(event_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_outbox_admin(&auth_ctx, meta)?;
    let result = sqlx::query(
        r#"
        UPDATE outbox_events
        SET attempts = 0,
            next_attempt_at = NOW(),
            last_error = NULL
        WHERE cafe_id = $1
          AND event_id = $2
          AND published_at IS NULL
        "#,
    )
    .bind(auth_ctx.cafe_id)
    .bind(event_id)
    .execute(state.pool())
    .await
    .map_err(|error| ApiError::dependency_unavailable(meta, error))?;

    if result.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }

    state.trigger_outbox_relay();

    Ok(success(
        meta,
        StatusCode::OK,
        "Outbox event queued for replay.",
        ReplaySummary {
            replayed_count: result.rows_affected(),
        },
    ))
}

async fn replay_failed_outbox(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth_ctx): Extension<AuthContext>,
    body: Option<Json<ReplayFailedBody>>,
) -> Result<Response, ApiError> {
    require_outbox_admin(&auth_ctx, meta)?;
    let limit = body
        .and_then(|Json(b)| b.limit)
        .unwrap_or(100)
        .clamp(1, 500);

    let result = sqlx::query(
        r#"
        UPDATE outbox_events
        SET attempts = 0,
            next_attempt_at = NOW(),
            last_error = NULL
        WHERE id IN (
            SELECT id
            FROM outbox_events
            WHERE cafe_id = $1
              AND published_at IS NULL
              AND attempts >= $2
            ORDER BY id ASC
            LIMIT $3
        )
        "#,
    )
    .bind(auth_ctx.cafe_id)
    .bind(workers::MAX_OUTBOX_ATTEMPTS)
    .bind(limit)
    .execute(state.pool())
    .await
    .map_err(|error| ApiError::dependency_unavailable(meta, error))?;

    if result.rows_affected() > 0 {
        state.trigger_outbox_relay();
    }

    Ok(success(
        meta,
        StatusCode::OK,
        "Failed outbox events queued for replay.",
        ReplaySummary {
            replayed_count: result.rows_affected(),
        },
    ))
}
