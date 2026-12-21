use axum::{
    Router,
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    response::Response,
    routing::get,
};
use futures_util::StreamExt;
use serde::Deserialize;
use uuid::Uuid;

use super::AppState;
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize)]
struct WebSocketQuery {
    token: String,
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/ws/kitchen", get(kitchen_socket))
}

async fn kitchen_socket(
    State(state): State<AppState>,
    Query(query): Query<WebSocketQuery>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let meta = RequestMeta {
        transaction_id: Uuid::new_v4(),
    };
    let claims = state
        .token_service()
        .verify_access_token(&query.token)
        .map_err(|_| ApiError::unauthenticated(meta))?;
    let permission = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(*)
        FROM user_logins u
        JOIN permissions p ON p.name IN ('kitchen:read', 'kitchen:write')
        WHERE u.hash_id = $1
          AND u.is_active = TRUE
          AND (
              EXISTS (
                  SELECT 1
                  FROM (
                      SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = u.id
                      UNION
                      SELECT u.role_id WHERE u.role_id IS NOT NULL
                  ) assigned_roles
                  JOIN role_permissions rp ON rp.role_id = assigned_roles.role_id
                  WHERE rp.permission_id = p.id
              )
              OR EXISTS (
                  SELECT 1
                  FROM user_permissions up
                  WHERE up.user_id = u.id AND up.permission_id = p.id
              )
          )
        "#,
    )
    .bind(claims.sub)
    .fetch_one(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if permission == 0 {
        return Err(ApiError::forbidden(meta));
    }
    let cafe_hash_id = claims.cafe_id;
    Ok(upgrade
        .on_failed_upgrade(|error| tracing::warn!(%error, "KDS WebSocket upgrade failed"))
        .on_upgrade(move |socket| handle_kitchen_socket(socket, state, cafe_hash_id)))
}

async fn handle_kitchen_socket(mut socket: WebSocket, state: AppState, cafe_hash_id: Uuid) {
    let channel = format!("kds:cafe:{cafe_hash_id}");
    let redis = match state.redis.get_async_pubsub().await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::error!(%error, "KDS Redis connection failed");
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
    };
    let mut pubsub = redis;
    if pubsub.subscribe(&channel).await.is_err() {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }
    let mut stream = pubsub.on_message();
    loop {
        tokio::select! {
            message = socket.recv() => {
                match message {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            payload = stream.next() => {
                let Some(payload) = payload else {
                    break;
                };
                let bytes: Result<Vec<u8>, redis::RedisError> = payload.get_payload();
                match bytes {
                    Ok(bytes) => {
                        if socket.send(Message::Binary(bytes.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(error) => tracing::error!(%error, "Failed to deserialize KDS event"),
                }
            }
        }
    }
}
