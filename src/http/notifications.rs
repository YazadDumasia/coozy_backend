use std::{convert::Infallible, time::Duration};

use axum::{
    Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::{
        Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, patch},
};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, Transaction};
use uuid::Uuid;

use super::{
    AppState,
    auth::{AuthContext, authenticate},
    success,
};
use crate::error::{ApiError, RequestMeta};

const MAX_PAGE_SIZE: i64 = 100;
const DEFAULT_PAGE_SIZE: i64 = 50;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationQuery {
    unread_only: Option<bool>,
    limit: Option<i64>,
    cursor: Option<Uuid>,
}

#[derive(Debug, Serialize)]
struct NotificationData {
    hash_id: Uuid,
    event_id: Uuid,
    category: String,
    title: String,
    body: String,
    payload: Value,
    created_at: DateTime<Utc>,
    read_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
struct InboxData {
    notifications: Vec<NotificationData>,
    unread_count: i64,
    has_more: bool,
    next_cursor: Option<Uuid>,
}

#[derive(Debug, Serialize)]
struct ReadNotificationData {
    hash_id: Uuid,
    read_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct MarkAllReadData {
    updated_count: u64,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/notifications", get(list_notifications))
        .route("/api/v1/notifications/stream", get(stream_notifications))
        .route(
            "/api/v1/notifications/{notification_id}/read",
            patch(mark_notification_read),
        )
        .route(
            "/api/v1/notifications/read-all",
            patch(mark_all_notifications_read),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_notification_access(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("notifications:read") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn list_notifications(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<NotificationQuery>,
) -> Result<Response, ApiError> {
    require_notification_access(&auth, meta)?;
    let limit = page_size(query.limit, meta)?;
    let cursor = if let Some(cursor_id) = query.cursor {
        Some(
            sqlx::query_as::<_, (DateTime<Utc>, i64)>(
                "SELECT created_at, id FROM notifications \
                 WHERE hash_id = $1 AND cafe_id = $2 AND recipient_user_id = $3",
            )
            .bind(cursor_id)
            .bind(auth.cafe_id)
            .bind(auth.user_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| {
                ApiError::validation(
                    meta,
                    "cursor must identify one of your notifications.",
                    "cursor",
                )
            })?,
        )
    } else {
        None
    };

    let rows = sqlx::query(
        r#"
        SELECT hash_id, event_id, category, title, body, payload, created_at, read_at
        FROM notifications
        WHERE cafe_id = $1
          AND recipient_user_id = $2
          AND ($3::timestamptz IS NULL OR (created_at, id) < ($3, $4))
          AND (NOT $5 OR read_at IS NULL)
        ORDER BY created_at DESC, id DESC
        LIMIT $6
        "#,
    )
    .bind(auth.cafe_id)
    .bind(auth.user_id)
    .bind(cursor.map(|(created_at, _)| created_at))
    .bind(cursor.map(|(_, id)| id))
    .bind(query.unread_only.unwrap_or(false))
    .bind(limit + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let has_more = rows.len() > limit as usize;
    let notifications = rows
        .iter()
        .take(limit as usize)
        .map(|row| {
            Ok(NotificationData {
                hash_id: row.try_get("hash_id")?,
                event_id: row.try_get("event_id")?,
                category: row.try_get("category")?,
                title: row.try_get("title")?,
                body: row.try_get("body")?,
                payload: row.try_get("payload")?,
                created_at: row.try_get("created_at")?,
                read_at: row.try_get("read_at")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    let unread_count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM notifications \
         WHERE cafe_id = $1 AND recipient_user_id = $2 AND read_at IS NULL",
    )
    .bind(auth.cafe_id)
    .bind(auth.user_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let next_cursor = if has_more {
        notifications
            .last()
            .map(|notification| notification.hash_id)
    } else {
        None
    };

    Ok(success(
        meta,
        StatusCode::OK,
        "Notifications retrieved successfully.",
        InboxData {
            notifications,
            unread_count,
            has_more,
            next_cursor,
        },
    ))
}

fn page_size(limit: Option<i64>, meta: RequestMeta) -> Result<i64, ApiError> {
    match limit {
        Some(limit) if (1..=MAX_PAGE_SIZE).contains(&limit) => Ok(limit),
        Some(_) => Err(ApiError::validation(
            meta,
            "limit must be between 1 and 100.",
            "limit",
        )),
        None => Ok(DEFAULT_PAGE_SIZE),
    }
}

async fn stream_notifications(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>>, ApiError> {
    require_notification_access(&auth, meta)?;
    let cafe_hash_id = sqlx::query_scalar::<_, Uuid>("SELECT hash_id FROM cafes WHERE id = $1")
        .bind(auth.cafe_id)
        .fetch_one(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let channel = format!("events:cafe:{cafe_hash_id}");
    let mut pubsub = state
        .redis
        .get_async_pubsub()
        .await
        .map_err(|error| ApiError::dependency_unavailable(meta, error))?;
    pubsub
        .subscribe(&channel)
        .await
        .map_err(|error| ApiError::dependency_unavailable(meta, error))?;

    let stream = async_stream_channel(pubsub, state.subscribe_shutdown());
    Ok(Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(20))
            .text("keepalive"),
    ))
}

enum SseStep {
    Payload(String),
    Closed,
    Shutdown,
}

fn shutdown_sse_event() -> Event {
    Event::default()
        .event("server_shutdown")
        .retry(Duration::from_secs(1))
        .data("reconnect")
}

async fn await_next_or_shutdown<F>(
    next_message: F,
    shutdown: &mut tokio::sync::watch::Receiver<bool>,
) -> SseStep
where
    F: std::future::Future<Output = Option<String>>,
{
    if *shutdown.borrow() {
        return SseStep::Shutdown;
    }
    tokio::select! {
        changed = shutdown.changed() => {
            if changed.is_ok() && *shutdown.borrow() {
                SseStep::Shutdown
            } else {
                SseStep::Closed
            }
        }
        msg = next_message => match msg {
            Some(text) => SseStep::Payload(text),
            None => SseStep::Closed,
        }
    }
}

fn async_stream_channel(
    pubsub: redis::aio::PubSub,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> impl futures_util::Stream<Item = Result<Event, Infallible>> {
    futures_util::stream::unfold(
        (pubsub, shutdown, false),
        |(mut pubsub, mut shutdown, finished)| async move {
            if finished {
                return None;
            }
            let step = {
                let mut msg_stream = pubsub.on_message();
                await_next_or_shutdown(
                    async {
                        msg_stream
                            .next()
                            .await
                            .map(|msg| msg.get_payload::<String>().unwrap_or_default())
                    },
                    &mut shutdown,
                )
                .await
            };
            match step {
                SseStep::Payload(text) => {
                    let event = Event::default().event("cafe_event").data(text);
                    Some((Ok(event), (pubsub, shutdown, false)))
                }
                SseStep::Shutdown => Some((Ok(shutdown_sse_event()), (pubsub, shutdown, true))),
                SseStep::Closed => None,
            }
        },
    )
}

#[cfg(test)]
fn sse_stream_with_shutdown<S>(
    stream: S,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> impl futures_util::Stream<Item = Result<Event, Infallible>>
where
    S: futures_util::Stream<Item = String> + Send + Unpin,
{
    futures_util::stream::unfold(
        (stream, shutdown, false),
        |(mut stream, mut shutdown, finished)| async move {
            if finished {
                return None;
            }
            match await_next_or_shutdown(stream.next(), &mut shutdown).await {
                SseStep::Payload(text) => {
                    let event = Event::default().event("cafe_event").data(text);
                    Some((Ok(event), (stream, shutdown, false)))
                }
                SseStep::Shutdown => Some((Ok(shutdown_sse_event()), (stream, shutdown, true))),
                SseStep::Closed => None,
            }
        },
    )
}

async fn mark_notification_read(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(notification_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_notification_access(&auth, meta)?;
    let row = sqlx::query(
        r#"
        UPDATE notifications
        SET read_at = COALESCE(read_at, NOW())
        WHERE hash_id = $1 AND cafe_id = $2 AND recipient_user_id = $3
        RETURNING hash_id, read_at
        "#,
    )
    .bind(notification_id)
    .bind(auth.cafe_id)
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let data = ReadNotificationData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        read_at: row
            .try_get("read_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    };
    Ok(success(
        meta,
        StatusCode::OK,
        "Notification marked as read.",
        data,
    ))
}

async fn mark_all_notifications_read(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_notification_access(&auth, meta)?;
    let result = sqlx::query(
        "UPDATE notifications SET read_at = NOW() \
         WHERE cafe_id = $1 AND recipient_user_id = $2 AND read_at IS NULL",
    )
    .bind(auth.cafe_id)
    .bind(auth.user_id)
    .execute(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Unread notifications marked as read.",
        MarkAllReadData {
            updated_count: result.rows_affected(),
        },
    ))
}

pub(super) async fn notify_order_created(
    transaction: &mut Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    order_hash_id: Uuid,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let payload = serde_json::json!({ "order_hash_id": order_hash_id });
    sqlx::query(
        r#"
        INSERT INTO notifications
            (cafe_id, recipient_user_id, event_id, category, title, body, payload)
        SELECT $1, u.id, $2, 'order.created', 'New order', 'A new order is ready.', $3
        FROM user_logins u
        WHERE u.cafe_id = $1
          AND u.is_active = TRUE
          AND (
              EXISTS (
                  SELECT 1
                  FROM (
                      SELECT ur.role_id
                      FROM user_roles ur
                      WHERE ur.user_id = u.id
                      UNION
                      SELECT direct_user.role_id
                      FROM user_logins direct_user
                      WHERE direct_user.id = u.id
                        AND direct_user.role_id IS NOT NULL
                  ) assigned_roles
                  JOIN role_permissions rp ON rp.role_id = assigned_roles.role_id
                  JOIN permissions p ON p.id = rp.permission_id
                  WHERE p.name IN ('orders:read', 'kitchen:read')
              )
              OR EXISTS (
                  SELECT 1
                  FROM user_permissions up
                  JOIN permissions p ON p.id = up.permission_id
                  WHERE up.user_id = u.id
                    AND p.name IN ('orders:read', 'kitchen:read')
              )
          )
        ON CONFLICT (cafe_id, recipient_user_id, event_id) DO NOTHING
        "#,
    )
    .bind(cafe_id)
    .bind(order_hash_id)
    .bind(payload)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::page_size;
    use crate::error::RequestMeta;

    #[test]
    fn notification_page_size_is_capped_and_defaults_safely() {
        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        assert_eq!(page_size(None, meta).expect("default should be valid"), 50);
        assert_eq!(
            page_size(Some(100), meta).expect("maximum should be valid"),
            100
        );
        assert!(page_size(Some(0), meta).is_err());
        assert!(page_size(Some(101), meta).is_err());
    }

    #[tokio::test]
    async fn sse_stream_emits_reconnect_and_terminates_on_shutdown() {
        use futures_util::StreamExt;
        let (tx, rx) = tokio::sync::watch::channel(false);
        let stream = super::sse_stream_with_shutdown(futures_util::stream::pending::<String>(), rx);
        tokio::pin!(stream);

        let tx_task = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let _ = tx.send(true);
        });

        let first = stream.next().await;
        assert!(
            matches!(first, Some(Ok(_))),
            "shutdown should emit a reconnect SSE event before closing"
        );
        let second = stream.next().await;
        assert!(
            second.is_none(),
            "SSE stream must terminate cleanly after shutdown event"
        );
        let _ = tx_task.await;
    }
}
