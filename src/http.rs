use std::time::Duration;
use std::{collections::HashSet, net::IpAddr, sync::Arc};

use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Extension, State},
    http::{HeaderName, HeaderValue, Method, Request, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Utc};
use redis::Client as RedisClient;
use redis::aio::ConnectionManager;
use serde::Serialize;
use sqlx::PgPool;
use tokio::sync::OnceCell;
use tokio::time::timeout;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::{limit::RequestBodyLimitLayer, trace::TraceLayer};
use uuid::Uuid;

use crate::{
    config::RateLimitConfig,
    database::CURRENT_SCHEMA_VERSION,
    error::{ApiError, FailureCode, RequestMeta},
    security::TokenService,
};

mod admin_users;
mod api_keys;
mod auth;
mod cache;
mod customers;
mod financial;
mod inventory;
mod menu;
mod notifications;
mod operations;
mod orders;
mod rate_limit;
mod remaining;
mod reports;
mod sync;
mod tables;
mod waitlist;
mod websocket;

#[derive(Clone)]
pub struct AppState {
    pool: PgPool,
    redis: RedisClient,
    schema_version: i64,
    tokens: Arc<TokenService>,
    rate_limit: RateLimitConfig,
    trusted_proxy_ips: Arc<HashSet<IpAddr>>,
    rate_limit_redis: Arc<OnceCell<ConnectionManager>>,
}

impl AppState {
    pub fn new(
        pool: PgPool,
        redis: RedisClient,
        tokens: TokenService,
        rate_limit: RateLimitConfig,
        trusted_proxy_ips: Vec<IpAddr>,
    ) -> Self {
        Self {
            pool,
            redis,
            schema_version: CURRENT_SCHEMA_VERSION,
            tokens: Arc::new(tokens),
            rate_limit,
            trusted_proxy_ips: Arc::new(trusted_proxy_ips.into_iter().collect()),
            rate_limit_redis: Arc::new(OnceCell::new()),
        }
    }

    pub fn token_service(&self) -> &TokenService {
        &self.tokens
    }

    pub async fn initialize_rate_limiter(&self) -> Result<(), redis::RedisError> {
        self.rate_limit_connection().await.map(|_| ())
    }

    async fn rate_limit_connection(&self) -> Result<ConnectionManager, redis::RedisError> {
        self.rate_limit_redis
            .get_or_try_init(|| self.redis.get_connection_manager())
            .await
            .cloned()
    }
}

#[derive(Serialize)]
struct SuccessEnvelope<T> {
    success: bool,
    transaction_id: Uuid,
    timestamp: DateTime<Utc>,
    message: &'static str,
    data: T,
}

#[derive(Serialize)]
struct HealthStatus {
    status: &'static str,
}

#[derive(Clone, Copy)]
struct RequestActor {
    cafe_id: i64,
    user_id: Option<i64>,
}

pub fn router(state: AppState, max_body_bytes: usize) -> Router {
    let failure_logging_state = state.clone();
    let rate_limit_state = state.clone();
    let protected_observability = Router::new()
        .route("/api/v1/openapi.json", get(openapi))
        .route("/swagger-ui", get(swagger_ui))
        .route("/metrics", get(metrics))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::authenticate,
        ));
    Router::new()
        .merge(auth::routes(state.clone()))
        .merge(admin_users::routes(state.clone()))
        .merge(api_keys::routes(state.clone()))
        .merge(tables::routes(state.clone()))
        .merge(menu::routes(state.clone()))
        .merge(customers::routes(state.clone()))
        .merge(waitlist::routes(state.clone()))
        .merge(orders::routes(state.clone()))
        .merge(notifications::routes(state.clone()))
        .merge(financial::routes(state.clone()))
        .merge(inventory::routes(state.clone()))
        .merge(operations::routes(state.clone()))
        .merge(reports::routes(state.clone()))
        .merge(sync::routes(state.clone()))
        .merge(websocket::routes(state.clone()))
        .merge(remaining::routes(state.clone()))
        .merge(protected_observability)
        .route("/healthz", get(liveness))
        .route("/readyz", get(readiness))
        .fallback(not_found)
        .with_state(state)
        .layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::list([
                    HeaderValue::from_static("http://localhost"),
                    HeaderValue::from_static("http://localhost:3000"),
                    HeaderValue::from_static("http://localhost:8080"),
                    HeaderValue::from_static("https://localhost"),
                ]))
                .allow_methods([
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::PATCH,
                    Method::DELETE,
                ])
                .allow_headers([
                    header::AUTHORIZATION,
                    HeaderName::from_static("x-api-key"),
                    HeaderName::from_static("x-transaction-id"),
                    HeaderName::from_static("x-idempotency-key"),
                    header::CONTENT_TYPE,
                ])
                .expose_headers([
                    HeaderName::from_static("x-transaction-id"),
                    HeaderName::from_static("ratelimit-limit"),
                    HeaderName::from_static("ratelimit-remaining"),
                    HeaderName::from_static("ratelimit-reset"),
                    HeaderName::from_static("retry-after"),
                ]),
        )
        .layer(RequestBodyLimitLayer::new(max_body_bytes))
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request<Body>| {
                tracing::info_span!(
                    "http_request",
                    method = %request.method(),
                    path = request.uri().path(),
                    transaction_id = ?request.extensions().get::<RequestMeta>().map(|meta| meta.transaction_id)
                )
            }),
        )
        .layer(middleware::from_fn(normalize_framework_errors))
        .layer(middleware::from_fn_with_state(
            rate_limit_state,
            enforce_rate_limit,
        ))
        .layer(middleware::from_fn(request_context))
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn_with_state(
            failure_logging_state,
            log_api_failure,
        ))
}

async fn enforce_rate_limit(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if path == "/healthz" || request.method() == Method::OPTIONS {
        return next.run(request).await;
    }

    let Some(meta) = request.extensions().get::<RequestMeta>().copied() else {
        return ApiError::service_unavailable(RequestMeta {
            transaction_id: Uuid::new_v4(),
        })
        .into_response();
    };
    let remote_addr = request
        .extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .map(|peer| peer.0);
    let peer = remote_addr
        .map(|remote_addr| {
            trusted_client_ip(
                remote_addr.ip(),
                request.headers().get_all("x-forwarded-for"),
                &state.trusted_proxy_ips,
            )
        })
        .map_or_else(|| "unattributed-client".to_owned(), |peer| peer.to_string());

    let redis = match state.rate_limit_connection().await {
        Ok(redis) => redis,
        Err(error) => {
            tracing::error!(
                transaction_id = %meta.transaction_id,
                error_type = std::any::type_name_of_val(&error),
                "Redis rate limiter connection is unavailable"
            );
            return ApiError::service_unavailable(meta).into_response();
        }
    };
    let policies = [
        ("ip", state.rate_limit.per_ip_per_minute),
        ("login", state.rate_limit.login_per_minute),
    ];
    let policy_count = if path == "/api/v1/auth/login" { 2 } else { 1 };
    let mut decisions = [None, None];

    for (index, (namespace, limit)) in policies.iter().take(policy_count).enumerate() {
        let decision = match rate_limit::consume(&redis, namespace, &peer, *limit).await {
            Ok(decision) => decision,
            Err(error) => {
                tracing::error!(
                    transaction_id = %meta.transaction_id,
                    namespace,
                    error_type = std::any::type_name_of_val(&error),
                    "Redis rate limiter is unavailable"
                );
                return ApiError::service_unavailable(meta).into_response();
            }
        };
        if !decision.allowed {
            let mut response = ApiError::rate_limited(meta).into_response();
            rate_limit::set_headers(response.headers_mut(), *limit, decision);
            return response;
        }
        decisions[index] = Some((*limit, decision));
    }

    let mut response = next.run(request).await;
    for (limit, decision) in decisions.into_iter().flatten() {
        rate_limit::set_headers(response.headers_mut(), limit, decision);
    }
    response
}

fn trusted_client_ip<'a>(
    remote_ip: IpAddr,
    forwarded_for: impl IntoIterator<Item = &'a HeaderValue>,
    trusted_proxy_ips: &HashSet<IpAddr>,
) -> IpAddr {
    if !trusted_proxy_ips.contains(&remote_ip) {
        return remote_ip;
    }

    let mut forwarded_ips = Vec::new();
    for header in forwarded_for {
        let Ok(raw) = header.to_str() else {
            return remote_ip;
        };
        for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let Ok(ip) = part.parse::<IpAddr>() else {
                return remote_ip;
            };
            forwarded_ips.push(ip);
        }
    }
    if forwarded_ips.is_empty() {
        return remote_ip;
    }

    forwarded_ips
        .into_iter()
        .rev()
        .find(|ip| !trusted_proxy_ips.contains(ip))
        .unwrap_or(remote_ip)
}

async fn not_found(Extension(meta): Extension<RequestMeta>) -> impl IntoResponse {
    ApiError::not_found(meta)
}

async fn log_api_failure(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let request_method = request.method().as_str().to_owned();
    let request_path = request.uri().path().to_owned();
    let request_transaction_id = request
        .extensions()
        .get::<RequestMeta>()
        .map(|meta| meta.transaction_id)
        .or_else(|| {
            request
                .headers()
                .get("x-transaction-id")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| Uuid::parse_str(value).ok())
        });
    let request_actor = request
        .extensions()
        .get::<auth::AuthContext>()
        .map(|auth| RequestActor {
            cafe_id: auth.cafe_id,
            user_id: Some(auth.user_id),
        });
    let response = next.run(request).await;
    let status = response.status();
    if !status.is_client_error() && !status.is_server_error() {
        return response;
    }
    let actor = response
        .extensions()
        .get::<RequestActor>()
        .copied()
        .or(request_actor);

    let transaction_id = request_transaction_id
        .or_else(|| {
            response
                .headers()
                .get("x-transaction-id")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| Uuid::parse_str(value).ok())
        })
        .unwrap_or_else(Uuid::new_v4);
    let failure_class = if status.is_server_error() {
        "server"
    } else {
        "client"
    };
    let failure_code = response
        .extensions()
        .get::<FailureCode>()
        .map_or("UNCLASSIFIED_HTTP_FAILURE", |code| code.0);
    let Some(mut connection) = state.pool.try_acquire() else {
        tracing::error!(
            transaction_id = %transaction_id,
            "could not acquire connection to persist API failure"
        );
        return response;
    };
    let write = sqlx::query(
        r#"
        INSERT INTO api_failure_logs
            (transaction_id, cafe_id, user_id, request_method, request_path,
             status_code, failure_class, failure_code)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        "#,
    )
    .bind(transaction_id)
    .bind(actor.map(|actor| actor.cafe_id))
    .bind(actor.and_then(|actor| actor.user_id))
    .bind(request_method)
    .bind(request_path)
    .bind(status.as_u16() as i16)
    .bind(failure_class)
    .bind(failure_code)
    .execute(&mut *connection);
    match timeout(Duration::from_millis(250), write).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::error!(%error, transaction_id = %transaction_id, "could not persist API failure")
        }
        Err(_) => tracing::error!(
            transaction_id = %transaction_id,
            "timed out while persisting API failure"
        ),
    }
    response
}

async fn liveness(Extension(meta): Extension<RequestMeta>) -> impl IntoResponse {
    success(
        meta,
        StatusCode::OK,
        "Process is alive.",
        HealthStatus { status: "ok" },
    )
}

async fn openapi(Extension(meta): Extension<RequestMeta>) -> impl IntoResponse {
    let mut paths = match serde_json::json!({
        "/api/v1/auth/login": {"post": {"tags": ["authentication"]}},
        "/api/v1/auth/register": {"post": {"tags": ["authentication"]}},
        "/api/v1/auth/refresh": {"post": {"tags": ["authentication"]}},
        "/api/v1/auth/change-password": {"post": {"tags": ["authentication"]}},
        "/api/v1/auth/logout": {"post": {"tags": ["authentication"]}},
        "/api/v1/auth/sessions": {"get": {"tags": ["authentication"]}},
        "/api/v1/admin/api-keys": {"get": {"post": {}}, "post": {"tags": ["api keys"]}},
        "/api/v1/tables": {"get": {"tags": ["tables"]}, "post": {"tags": ["tables"]}},
        "/api/v1/menu/categories": {"get": {"tags": ["menu"], "parameters": [{"name": "search", "in": "query", "schema": {"type": "string"}}]}, "post": {"tags": ["menu"]}},
        "/api/v1/menu/items": {"get": {"tags": ["menu"], "parameters": [{"name": "search", "in": "query", "schema": {"type": "string"}}]}, "post": {"tags": ["menu"]}},
        "/api/v1/menu/items/reorder": {"put": {"tags": ["menu"]}},
        "/api/v1/customers": {"get": {"tags": ["customers"], "parameters": [{"name": "search", "in": "query", "schema": {"type": "string"}}]}, "post": {"tags": ["customers"]}},
        "/api/v1/reservations": {"get": {"tags": ["reservations"]}, "post": {"tags": ["reservations"]}},
        "/api/v1/waitlist": {"get": {"tags": ["waitlist"]}, "post": {"tags": ["waitlist"]}},
        "/api/v1/orders": {"get": {"tags": ["orders"]}, "post": {"tags": ["orders"]}},
        "/api/v1/notifications": {"get": {"tags": ["notifications"]}},
        "/api/v1/notifications/{notification_id}/read": {"patch": {"tags": ["notifications"]}},
        "/api/v1/notifications/read-all": {"patch": {"tags": ["notifications"]}},
        "/api/v1/kitchen/items/{item_id}/status": {"patch": {"tags": ["kds"]}},
        "/api/v1/checkout/calculate": {"post": {"tags": ["financial"]}},
        "/api/v1/checkout/split-bill/preview": {"post": {"tags": ["financial"]}},
        "/api/v1/invoices": {"post": {"tags": ["financial"]}},
        "/api/v1/invoices/{invoice_id}": {"get": {"tags": ["financial"]}},
        "/api/v1/inventory": {"get": {"tags": ["inventory"]}, "post": {"tags": ["inventory"]}},
        "/api/v1/inventory/adjust": {"post": {"tags": ["inventory"]}},
        "/api/v1/staff/employees": {"get": {"tags": ["operations"]}},
        "/api/v1/attendance/check-in": {"post": {"tags": ["operations"]}},
        "/api/v1/attendance/check-out": {"post": {"tags": ["operations"]}},
        "/api/v1/staff/leaves": {"get": {"tags": ["operations"]}, "post": {"tags": ["operations"]}},
        "/api/v1/expenditures": {"get": {"tags": ["operations"]}, "post": {"tags": ["operations"]}},
        "/api/v1/recipes": {"get": {"tags": ["operations"]}, "post": {"tags": ["operations"]}},
        "/api/v1/reports/{report_name}": {"get": {"tags": ["reports"]}},
        "/api/v1/sync/snapshot": {"get": {"tags": ["sync"]}},
        "/api/v1/sync/pull": {"get": {"tags": ["sync"]}},
        "/api/v1/sync/push": {"post": {"tags": ["sync"]}},
        "/api/v1/ws/kitchen": {"get": {"tags": ["kds"], "description": "WebSocket upgrade"}}
    }) {
        serde_json::Value::Object(paths) => paths,
        _ => {
            return ApiError::internal(meta, "OpenAPI paths must be an object").into_response();
        }
    };
    let admin_paths = match serde_json::json!({
        "/api/v1/admin/users": {
            "get": {
                "tags": ["user management"],
                "description": "Requires users:manage or system:admin. Search is case-insensitive prefix search; pagination uses next_cursor.",
                "parameters": [
                    {"name": "search", "in": "query", "schema": {"type": "string"}},
                    {"name": "limit", "in": "query", "schema": {"type": "integer", "minimum": 1, "maximum": 100}},
                    {"name": "cursor", "in": "query", "schema": {"type": "string", "format": "uuid"}},
                    {"name": "include_inactive", "in": "query", "schema": {"type": "boolean"}}
                ],
                "security": [{"bearerAuth": []}]
            },
            "post": {
                "tags": ["user management"],
                "description": "Creates a cafe account. Requires users:manage or system:admin; assigned role permissions must be delegable by the caller.",
                "security": [{"bearerAuth": []}]
            }
        },
        "/api/v1/admin/users/{user_hash_id}": {
            "patch": {"tags": ["user management"], "description": "Updates profile fields within the authenticated cafe.", "security": [{"bearerAuth": []}]},
            "delete": {"tags": ["user management"], "description": "Soft-deactivates the user and revokes sessions.", "security": [{"bearerAuth": []}]}
        },
        "/api/v1/admin/users/{user_hash_id}/status": {
            "patch": {"tags": ["user management"], "description": "Activates or deactivates the user; prevents removing the last active user administrator.", "security": [{"bearerAuth": []}]}
        },
        "/api/v1/admin/users/{user_hash_id}/roles": {
            "put": {"tags": ["RBAC"], "description": "Replaces role assignments. Delegation cannot exceed the caller's permissions.", "security": [{"bearerAuth": []}]}
        },
        "/api/v1/admin/users/{user_hash_id}/permissions": {
            "get": {"tags": ["RBAC"], "description": "Returns effective and directly assigned permissions for a user in the authenticated cafe.", "security": [{"bearerAuth": []}]},
            "put": {
                "tags": ["RBAC"],
                "description": "Replaces directly assigned permissions. Requires users:manage or system:admin; grants cannot exceed the caller's permissions. Superuser may assign any defined permission. Send an empty permission_ids array to remove all direct grants.",
                "security": [{"bearerAuth": []}],
                "requestBody": {
                    "required": true,
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "required": ["permission_ids"],
                                "properties": {
                                    "permission_ids": {
                                        "type": "array",
                                        "maxItems": 100,
                                        "uniqueItems": true,
                                        "items": {"type": "integer", "minimum": 1}
                                    }
                                },
                                "additionalProperties": false
                            }
                        }
                    }
                }
            }
        },
        "/api/v1/admin/roles": {
            "get": {"tags": ["RBAC"], "description": "Lists roles assignable by the authenticated user.", "security": [{"bearerAuth": []}]},
            "post": {"tags": ["RBAC"], "description": "Creates a global custom role. Superuser only.", "security": [{"bearerAuth": []}]}
        },
        "/api/v1/admin/roles/{role_id}": {
            "patch": {"tags": ["RBAC"], "description": "Updates a global custom role. Superuser only.", "security": [{"bearerAuth": []}]},
            "delete": {"tags": ["RBAC"], "description": "Deletes an unassigned global custom role. Superuser only.", "security": [{"bearerAuth": []}]}
        },
        "/api/v1/admin/roles/{role_id}/permissions": {
            "get": {"tags": ["RBAC"], "description": "Returns permission IDs, names, and descriptions for an assignable role.", "security": [{"bearerAuth": []}]},
            "put": {"tags": ["RBAC"], "description": "Replaces role permissions. Superuser only; built-in superuser grants are immutable.", "security": [{"bearerAuth": []}]}
        },
        "/api/v1/admin/permissions": {
            "get": {"tags": ["RBAC"], "description": "Lists permission IDs, names, and descriptions.", "security": [{"bearerAuth": []}]},
            "post": {"tags": ["RBAC"], "description": "Creates a global permission and grants it to administrator, owner, superuser, and manager roles. Superuser only.", "security": [{"bearerAuth": []}]}
        }
    }) {
        serde_json::Value::Object(paths) => paths,
        _ => {
            return ApiError::internal(meta, "OpenAPI admin paths must be an object")
                .into_response();
        }
    };
    paths.extend(admin_paths);
    let paths = serde_json::Value::Object(paths);
    success(
        meta,
        StatusCode::OK,
        "OpenAPI document retrieved successfully.",
        serde_json::json!({
            "openapi": "3.1.0",
            "info": {"title": "Coozy The Cafe API", "version": "1.0.0"},
            "servers": [{"url": "/"}],
            "components": {
                "securitySchemes": {
                    "bearerAuth": {"type": "http", "scheme": "bearer", "bearerFormat": "JWT"}
                }
            },
            "paths": paths
        }),
    )
}

async fn swagger_ui(Extension(_meta): Extension<RequestMeta>) -> impl IntoResponse {
    let html = r#"<!doctype html><html><head><meta charset="utf-8"><title>Coozy API</title><link rel="stylesheet" href="https://unpkg.com/swagger-ui-dist@5/swagger-ui.css"></head><body><div id="swagger-ui"></div><script src="https://unpkg.com/swagger-ui-dist@5/swagger-ui-bundle.js"></script><script>SwaggerUIBundle({url:'/api/v1/openapi.json',dom_id:'#swagger-ui'});</script></body></html>"#;
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
}

async fn metrics(Extension(meta): Extension<RequestMeta>) -> impl IntoResponse {
    let _ = meta;
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        "# HELP coozy_backend_up Backend process is running.\n# TYPE coozy_backend_up gauge\ncoozy_backend_up 1\n",
    )
}

async fn readiness(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
) -> Result<Response, ApiError> {
    let database_check = async {
        let _: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&state.pool)
            .await?;
        sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(version) FROM schema_migrations")
            .fetch_one(&state.pool)
            .await
    };
    let database_ready = match timeout(Duration::from_secs(2), database_check).await {
        Ok(Ok(Some(version))) => version >= state.schema_version,
        Ok(Ok(None)) => false,
        Ok(Err(error)) => return Err(ApiError::dependency_unavailable(meta, error)),
        Err(error) => return Err(ApiError::dependency_unavailable(meta, error)),
    };

    let redis_check = async {
        let mut connection = state.redis.get_multiplexed_async_connection().await?;
        let reply = redis::cmd("PING")
            .query_async::<String>(&mut connection)
            .await?;
        Ok::<bool, redis::RedisError>(reply == "PONG")
    };
    let redis_ready = match timeout(Duration::from_secs(2), redis_check).await {
        Ok(Ok(ready)) => ready,
        Ok(Err(error)) => return Err(ApiError::dependency_unavailable(meta, error)),
        Err(error) => return Err(ApiError::dependency_unavailable(meta, error)),
    };

    if !database_ready || !redis_ready || state.schema_version < CURRENT_SCHEMA_VERSION {
        return Err(ApiError::service_unavailable(meta));
    }

    Ok(success(
        meta,
        StatusCode::OK,
        "Service is ready.",
        HealthStatus { status: "ready" },
    ))
}

fn success<T: Serialize>(
    meta: RequestMeta,
    status: StatusCode,
    message: &'static str,
    data: T,
) -> Response {
    let mut response = (
        status,
        Json(SuccessEnvelope {
            success: true,
            transaction_id: meta.transaction_id,
            timestamp: Utc::now(),
            message,
            data,
        }),
    )
        .into_response();
    if let Ok(value) = HeaderValue::from_str(&meta.transaction_id.to_string()) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-transaction-id"), value);
    }
    response
}

async fn request_context(mut request: Request<Body>, next: Next) -> Response {
    let transaction_id = parse_transaction_id(
        request
            .headers()
            .get("x-transaction-id")
            .and_then(|value| value.to_str().ok()),
    );
    let meta = RequestMeta {
        transaction_id: transaction_id.unwrap_or_else(Uuid::new_v4),
    };

    if transaction_id.is_none() {
        let response = ApiError::validation(
            meta,
            "X-Transaction-ID must contain a UUIDv4.",
            "X-Transaction-ID",
        )
        .into_response();
        return add_transaction_header(response, meta.transaction_id);
    }

    request.extensions_mut().insert(meta);
    let response = next.run(request).await;
    add_transaction_header(response, meta.transaction_id)
}

async fn normalize_framework_errors(request: Request<Body>, next: Next) -> Response {
    let meta = request.extensions().get::<RequestMeta>().copied();
    let response = next.run(request).await;

    if let Some(meta) = meta {
        if response.status() == StatusCode::PAYLOAD_TOO_LARGE {
            return ApiError::payload_too_large(meta).into_response();
        }
        let is_standard_json = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("application/json"));
        if !is_standard_json
            && matches!(
                response.status(),
                StatusCode::BAD_REQUEST
                    | StatusCode::UNSUPPORTED_MEDIA_TYPE
                    | StatusCode::UNPROCESSABLE_ENTITY
            )
        {
            return ApiError::malformed_request(meta).into_response();
        }
    }

    response
}

fn parse_transaction_id(value: Option<&str>) -> Option<Uuid> {
    value
        .and_then(|value| Uuid::parse_str(value).ok())
        .filter(|value| value.get_version_num() == 4)
}

fn add_transaction_header(mut response: Response, transaction_id: Uuid) -> Response {
    if let Ok(value) = HeaderValue::from_str(&transaction_id.to_string()) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-transaction-id"), value);
    }
    response
}

async fn security_headers(request: Request<Body>, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        HeaderName::from_static("x-xss-protection"),
        HeaderValue::from_static("1; mode=block"),
    );
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static("default-src 'self'; frame-ancestors 'none';"),
    );
    headers.insert(
        HeaderName::from_static("strict-transport-security"),
        HeaderValue::from_static("max-age=63072000; includeSubDomains; preload"),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("geolocation=(), camera=(), microphone=()"),
    );
    response
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, net::IpAddr};

    use super::{
        AppState, TokenService, not_found, parse_transaction_id, router, trusted_client_ip,
    };
    use axum::{
        body::{Body, to_bytes},
        extract::Extension,
        http::{HeaderValue, Request},
        response::IntoResponse,
    };
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;
    use uuid::Uuid;

    use crate::config::RateLimitConfig;

    fn test_router() -> axum::Router {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://localhost/coozy")
            .expect("test database URL should be valid");
        let redis =
            redis::Client::open("redis://127.0.0.1/").expect("test Redis URL should be valid");
        let tokens = TokenService::new(
            b"development-only-test-secret-at-least-32-bytes",
            "coozy-test",
            "coozy-client-test",
            900,
        )
        .expect("test signing key should be valid");
        router(
            AppState::new(pool, redis, tokens, RateLimitConfig::default(), Vec::new()),
            1024,
        )
    }

    #[test]
    fn transaction_id_requires_uuid_v4() {
        let valid = Uuid::new_v4();
        assert_eq!(parse_transaction_id(Some(&valid.to_string())), Some(valid));
        assert_eq!(
            parse_transaction_id(Some("f47ac10b-58cc-0372-8567-0e02b2c3d479")),
            None
        );
        assert_eq!(parse_transaction_id(Some("not-a-uuid")), None);
        assert_eq!(parse_transaction_id(None), None);
    }

    #[test]
    fn forwarded_client_ip_is_used_only_through_trusted_proxies() {
        let proxy: IpAddr = "10.0.0.1".parse().expect("static IP should parse");
        let second_proxy: IpAddr = "10.0.0.2".parse().expect("static IP should parse");
        let client: IpAddr = "198.51.100.7".parse().expect("static IP should parse");
        let direct_peer: IpAddr = "203.0.113.9".parse().expect("static IP should parse");
        let trusted_proxies = HashSet::from([proxy, second_proxy]);
        let forwarded = HeaderValue::from_static("198.51.100.7, 10.0.0.2");

        assert_eq!(
            trusted_client_ip(proxy, [&forwarded], &trusted_proxies),
            client
        );
        assert_eq!(
            trusted_client_ip(direct_peer, [&forwarded], &trusted_proxies),
            direct_peer
        );
        let first_hdr = HeaderValue::from_static("198.51.100.7");
        let second_hdr = HeaderValue::from_static("10.0.0.2");
        assert_eq!(
            trusted_client_ip(proxy, [&first_hdr, &second_hdr], &trusted_proxies),
            client
        );
    }

    #[tokio::test]
    async fn liveness_returns_success_envelope_and_echoes_transaction_id() {
        let transaction_id = Uuid::new_v4();
        let response = test_router()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .header("x-transaction-id", transaction_id.to_string())
                    .body(Body::empty())
                    .expect("request should be well-formed"),
            )
            .await
            .expect("router should handle the health request");

        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get("x-transaction-id")
                .and_then(|value| value.to_str().ok()),
            Some(transaction_id.to_string().as_str())
        );
        assert_eq!(
            response
                .headers()
                .get("x-content-type-options")
                .and_then(|value| value.to_str().ok()),
            Some("nosniff")
        );
        let body = to_bytes(response.into_body(), 4096)
            .await
            .expect("health response should be small");
        let json: serde_json::Value =
            serde_json::from_slice(&body).expect("health response should be JSON");
        assert_eq!(json["data"]["status"], "ok");
        assert_eq!(json["transaction_id"], transaction_id.to_string());
    }

    #[tokio::test]
    async fn missing_transaction_id_is_rejected_with_standard_envelope() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .expect("request should be well-formed"),
            )
            .await
            .expect("router should reject a missing transaction ID");

        assert_eq!(
            response.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );
        let response_transaction_id = response
            .headers()
            .get("x-transaction-id")
            .and_then(|value| value.to_str().ok())
            .expect("error response should carry a correlation ID");
        assert_eq!(
            Uuid::parse_str(response_transaction_id)
                .expect("response transaction ID should be valid")
                .get_version_num(),
            4
        );
        let body = to_bytes(response.into_body(), 4096)
            .await
            .expect("error response should be small");
        let json: serde_json::Value =
            serde_json::from_slice(&body).expect("error response should be JSON");
        assert_eq!(json["success"], false);
        assert_eq!(json["error"]["code"], "VALIDATION_FAILED");
    }

    #[tokio::test]
    async fn unknown_route_uses_standard_not_found_envelope() {
        let transaction_id = Uuid::new_v4();
        let response = not_found(Extension(crate::error::RequestMeta { transaction_id }))
            .await
            .into_response();
        assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
        let body = to_bytes(response.into_body(), 4096)
            .await
            .expect("error response should be small");
        let json: serde_json::Value =
            serde_json::from_slice(&body).expect("error response should be JSON");
        assert_eq!(json["error"]["code"], "RESOURCE_NOT_FOUND");
    }
}
