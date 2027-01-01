use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use axum::{
    Router,
    extract::{
        Extension, Query, State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, post},
};
use futures_util::StreamExt;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

use super::{
    AppState,
    auth::{AuthContext, authenticate},
    rate_limit, success,
};
use crate::error::{ApiError, RequestMeta};

const WS_TICKET_TTL_SECONDS: u64 = 60;
const MAX_WS_PER_USER: usize = 5;
const MAX_WS_PER_CAFE: usize = 50;
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Deserialize)]
struct WebSocketQuery {
    ticket: Option<String>,
    token: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct WsTicketRecord {
    user_id: i64,
    cafe_id: i64,
    user_hash_id: Uuid,
    cafe_hash_id: Uuid,
    session_hash_id: Uuid,
}

#[derive(Debug, Serialize)]
struct WsTicketResponse {
    ticket: String,
    expires_in_seconds: u64,
}

#[derive(Default)]
struct WsConnectionRegistry {
    per_cafe: HashMap<i64, usize>,
    per_user: HashMap<(i64, i64), usize>,
}

struct WsConnectionGuard {
    cafe_id: i64,
    user_id: i64,
}

impl Drop for WsConnectionGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = registry().lock() {
            if let Some(count) = guard.per_cafe.get_mut(&self.cafe_id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    guard.per_cafe.remove(&self.cafe_id);
                }
            }
            if let Some(count) = guard.per_user.get_mut(&(self.cafe_id, self.user_id)) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    guard.per_user.remove(&(self.cafe_id, self.user_id));
                }
            }
        }
    }
}

fn registry() -> &'static Mutex<WsConnectionRegistry> {
    static REGISTRY: OnceLock<Mutex<WsConnectionRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(WsConnectionRegistry::default()))
}

pub(super) fn active_connection_count() -> usize {
    registry()
        .lock()
        .map(|guard| guard.per_cafe.values().sum())
        .unwrap_or(0)
}

fn acquire_ws_slot(
    cafe_id: i64,
    user_id: i64,
    meta: RequestMeta,
) -> Result<WsConnectionGuard, ApiError> {
    let mut guard = registry()
        .lock()
        .map_err(|_| ApiError::service_unavailable(meta))?;
    let cafe_count = guard.per_cafe.get(&cafe_id).copied().unwrap_or(0);
    let user_count = guard
        .per_user
        .get(&(cafe_id, user_id))
        .copied()
        .unwrap_or(0);
    if cafe_count >= MAX_WS_PER_CAFE || user_count >= MAX_WS_PER_USER {
        return Err(ApiError::rate_limited(meta));
    }
    guard.per_cafe.insert(cafe_id, cafe_count + 1);
    guard.per_user.insert((cafe_id, user_id), user_count + 1);
    Ok(WsConnectionGuard { cafe_id, user_id })
}

pub fn routes(state: AppState) -> Router<AppState> {
    let ticket_route = Router::new()
        .route("/api/v1/ws/kitchen/ticket", post(issue_kitchen_ticket))
        .route_layer(middleware::from_fn_with_state(state, authenticate));
    Router::new()
        .route("/api/v1/ws/kitchen", get(kitchen_socket))
        .merge(ticket_route)
}

async fn issue_kitchen_ticket(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("kitchen:read") && !auth.has_permission("kitchen:write") {
        return Err(ApiError::forbidden(meta));
    }
    let cafe_hash_id = sqlx::query_scalar::<_, Uuid>(
        "SELECT hash_id FROM cafes WHERE id = $1 AND is_active = TRUE",
    )
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::unauthenticated(meta))?;

    let mut random = [0u8; 32];
    OsRng.fill_bytes(&mut random);
    let ticket = hex_encode(&random);
    let ticket_key = format!("ws_ticket:kitchen:{}", ticket_hash(&ticket));
    let payload = serde_json::to_string(&WsTicketRecord {
        user_id: auth.user_id,
        cafe_id: auth.cafe_id,
        user_hash_id: auth.user_hash_id,
        cafe_hash_id,
        session_hash_id: auth.session_hash_id,
    })
    .map_err(|error| ApiError::internal(meta, error))?;

    let mut redis = state
        .redis_connection()
        .await
        .map_err(|error| ApiError::dependency_unavailable(meta, error))?;
    redis::cmd("SET")
        .arg(&ticket_key)
        .arg(payload)
        .arg("EX")
        .arg(WS_TICKET_TTL_SECONDS)
        .query_async::<()>(&mut redis)
        .await
        .map_err(|error| ApiError::dependency_unavailable(meta, error))?;

    Ok(success(
        meta,
        StatusCode::CREATED,
        "Kitchen WebSocket ticket issued.",
        WsTicketResponse {
            ticket,
            expires_in_seconds: WS_TICKET_TTL_SECONDS,
        },
    ))
}

fn extract_ws_credential(
    query: &WebSocketQuery,
    allow_legacy_query_token: bool,
) -> Option<WsCredential<'_>> {
    if let Some(ticket) = query.ticket.as_deref().filter(|t| !t.is_empty()) {
        Some(WsCredential::Ticket(ticket))
    } else if allow_legacy_query_token {
        query
            .token
            .as_deref()
            .filter(|t| !t.is_empty())
            .map(WsCredential::LegacyToken)
    } else {
        None
    }
}

enum WsCredential<'a> {
    Ticket(&'a str),
    LegacyToken(&'a str),
}

async fn kitchen_socket(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Query(query): Query<WebSocketQuery>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let mut redis = state
        .redis_connection()
        .await
        .map_err(|error| ApiError::dependency_unavailable(meta, error))?;

    let (user_hash_id, cafe_hash_id, session_hash_id) = match extract_ws_credential(
        &query,
        state.allow_legacy_ws_query_token,
    ) {
        Some(WsCredential::Ticket(ticket)) => {
            let ticket_key = format!("ws_ticket:kitchen:{}", ticket_hash(ticket));
            let raw: Option<String> = redis::cmd("GETDEL")
                .arg(&ticket_key)
                .query_async(&mut redis)
                .await
                .map_err(|error| ApiError::dependency_unavailable(meta, error))?;
            let Some(raw) = raw else {
                return Err(ApiError::unauthenticated(meta));
            };
            let record: WsTicketRecord =
                serde_json::from_str(&raw).map_err(|_| ApiError::unauthenticated(meta))?;
            (
                record.user_hash_id,
                record.cafe_hash_id,
                record.session_hash_id,
            )
        }
        Some(WsCredential::LegacyToken(token)) => {
            tracing::warn!(
                transaction_id = %meta.transaction_id,
                "Deprecated query-string JWT used on KDS WebSocket; migrate to POST /api/v1/ws/kitchen/ticket"
            );
            let claims = state
                .token_service()
                .verify_access_token(token)
                .map_err(|_| ApiError::unauthenticated(meta))?;
            super::auth::ensure_token_not_revoked(
                &state,
                &claims,
                meta.transaction_id,
                "/api/v1/ws/kitchen",
            )
            .await?;
            (claims.sub, claims.cafe_id, claims.session_id)
        }
        None => return Err(ApiError::unauthenticated(meta)),
    };

    for key in [
        format!("blacklist:user:{user_hash_id}"),
        format!("blacklist:session:{session_hash_id}"),
    ] {
        let exists = redis::cmd("EXISTS")
            .arg(key)
            .query_async::<i64>(&mut redis)
            .await
            .map_err(|error| ApiError::dependency_unavailable(meta, error))?;
        if exists != 0 {
            return Err(ApiError::unauthenticated(meta));
        }
    }

    let identity = sqlx::query(
        r#"
        SELECT u.id AS user_id, u.cafe_id,
               EXISTS (
                   SELECT 1
                   FROM permissions p
                   WHERE p.name IN ('kitchen:read', 'kitchen:write')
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
               ) AS has_kitchen_permission
        FROM auth_sessions s
        JOIN user_logins u ON u.id = s.user_id
        JOIN cafes c ON c.id = u.cafe_id
        WHERE s.hash_id = $1
          AND u.hash_id = $2
          AND c.hash_id = $3
          AND s.revoked_at IS NULL
          AND s.expires_at > NOW()
          AND u.is_active = TRUE
          AND c.is_active = TRUE
        "#,
    )
    .bind(session_hash_id)
    .bind(user_hash_id)
    .bind(cafe_hash_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::unauthenticated(meta))?;

    let has_kitchen_permission: bool = identity
        .try_get("has_kitchen_permission")
        .map_err(|error| ApiError::internal(meta, error))?;
    if !has_kitchen_permission {
        return Err(ApiError::forbidden(meta));
    }
    let user_id: i64 = identity
        .try_get("user_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let cafe_id: i64 = identity
        .try_get("cafe_id")
        .map_err(|error| ApiError::internal(meta, error))?;

    let rate_redis = state
        .rate_limit_connection()
        .await
        .map_err(|error| ApiError::dependency_unavailable(meta, error))?;
    let decision = rate_limit::consume(
        &rate_redis,
        "ws_connect",
        &format!("{cafe_id}:{user_id}"),
        state.rate_limit.per_user_per_minute,
    )
    .await
    .map_err(|error| ApiError::dependency_unavailable(meta, error))?;
    if !decision.allowed {
        return Err(ApiError::rate_limited(meta));
    }

    let slot_guard = acquire_ws_slot(cafe_id, user_id, meta)?;
    Ok(upgrade
        .on_failed_upgrade(|error| tracing::warn!(%error, "KDS WebSocket upgrade failed"))
        .on_upgrade(move |socket| handle_kitchen_socket(socket, state, cafe_hash_id, slot_guard)))
}

fn ticket_hash(ticket: &str) -> String {
    let digest = Sha256::digest(ticket.as_bytes());
    hex_encode(&digest)
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(super) fn service_restart_close_message() -> Message {
    Message::Close(Some(CloseFrame {
        code: 1012,
        reason: "service restarting".into(),
    }))
}

async fn handle_kitchen_socket(
    mut socket: WebSocket,
    state: AppState,
    cafe_hash_id: Uuid,
    _slot_guard: WsConnectionGuard,
) {
    let mut shutdown = state.subscribe_shutdown();
    if *shutdown.borrow() {
        let _ = socket.send(service_restart_close_message()).await;
        return;
    }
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
    let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
    heartbeat.tick().await;
    let idle = tokio::time::sleep(WS_IDLE_TIMEOUT);
    tokio::pin!(idle);

    loop {
        tokio::select! {
            changed = shutdown.changed(), if !*shutdown.borrow() => {
                if changed.is_ok() && *shutdown.borrow() {
                    let _ = socket.send(service_restart_close_message()).await;
                    break;
                }
            }
            _ = &mut idle => {
                let _ = socket.send(Message::Close(None)).await;
                break;
            }
            _ = heartbeat.tick() => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            message = socket.recv() => {
                idle.as_mut().reset(tokio::time::Instant::now() + WS_IDLE_TIMEOUT);
                match message {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Err(_)) => break,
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
                        let msg = match String::from_utf8(bytes) {
                            Ok(text) => Message::Text(text.into()),
                            Err(err) => Message::Binary(err.into_bytes().into()),
                        };
                        if socket.send(msg).await.is_err() {
                            break;
                        }
                    }
                    Err(error) => tracing::error!(%error, "Failed to deserialize KDS event"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_slot_limits_enforce_user_and_cafe_caps() {
        let cafe_id = 999_001;
        let mut guards = Vec::new();
        for _ in 0..MAX_WS_PER_USER {
            guards.push(
                acquire_ws_slot(
                    cafe_id,
                    1,
                    RequestMeta {
                        transaction_id: Uuid::new_v4(),
                    },
                )
                .unwrap(),
            );
        }
        assert!(
            acquire_ws_slot(
                cafe_id,
                1,
                RequestMeta {
                    transaction_id: Uuid::new_v4()
                }
            )
            .is_err()
        );
        drop(guards);
        assert!(
            acquire_ws_slot(
                cafe_id,
                1,
                RequestMeta {
                    transaction_id: Uuid::new_v4()
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn service_restart_close_frame_uses_rfc6455_1012() {
        match super::service_restart_close_message() {
            Message::Close(Some(frame)) => {
                assert_eq!(frame.code, 1012);
                assert!(!frame.reason.is_empty());
            }
            other => panic!("expected close frame, got {other:?}"),
        }
    }
}
