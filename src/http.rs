use std::net::IpAddr;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use std::time::Duration;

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
use tokio::sync::{Notify, OnceCell, Semaphore, watch};
use tokio::time::timeout;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::{limit::RequestBodyLimitLayer, trace::TraceLayer};
use uuid::Uuid;

use crate::{
    config::{AppConfig, RateLimitConfig, SearchConfig, TrustedProxies},
    database::{CURRENT_SCHEMA_VERSION, check_schema_readiness},
    error::{ApiError, FailureCode, RequestMeta},
    security::{PasswordService, TokenService},
};

mod activity_logs;
mod admin_users;
mod api_keys;
mod auth;
pub(crate) mod cache;
mod circuit_breaker;
mod customers;
mod financial;
mod inventory;
mod mcp;
mod menu;
mod menu_extras;
mod mfa;
mod notifications;
mod operations;
mod orders;
mod outbox_admin;
mod pos_config;
mod rate_limit;
mod remaining;
mod reports;
mod search;
mod security_alerts;
mod shifts;
mod sync;
mod tables;
mod validation;
mod waitlist;
mod websocket;
pub mod workers;

#[derive(Default)]
pub(crate) struct RuntimeMetrics {
    pub(crate) http_requests_total: AtomicU64,
    pub(crate) http_requests_in_flight: AtomicUsize,
    pub(crate) http_responses_2xx: AtomicU64,
    pub(crate) http_responses_4xx: AtomicU64,
    pub(crate) http_responses_5xx: AtomicU64,
    pub(crate) outbox_events_published_total: AtomicU64,
    pub(crate) outbox_events_failed_total: AtomicU64,
    pub(crate) retention_deleted_rows_total: AtomicU64,
}

#[derive(Clone)]
pub struct AppState {
    pool: PgPool,
    redis: RedisClient,
    schema_version: i64,
    tokens: Arc<TokenService>,
    passwords: Arc<PasswordService>,
    rate_limit: RateLimitConfig,
    search: SearchConfig,
    trusted_proxies: Arc<TrustedProxies>,
    app_version: Arc<str>,
    draining: Arc<AtomicBool>,
    shutdown_tx: Arc<watch::Sender<bool>>,
    rate_limit_redis: Arc<OnceCell<ConnectionManager>>,
    cors_allowed_origins: Arc<Vec<String>>,
    enable_docs: bool,
    allow_legacy_ws_query_token: bool,
    max_in_flight_requests: usize,
    request_timeout_seconds: u64,
    sync_snapshot_row_limit: i64,
    max_report_days: i64,
    failure_log_retention_days: u32,
    database_max_connections: u32,
    mcp_db_semaphore: Arc<Semaphore>,
    metrics: Arc<RuntimeMetrics>,
    outbox_notify: Arc<Notify>,
    db_breaker: circuit_breaker::CircuitBreaker,
    redis_breaker: circuit_breaker::CircuitBreaker,
}

impl AppState {
    pub fn new(
        pool: PgPool,
        redis: RedisClient,
        tokens: TokenService,
        rate_limit: RateLimitConfig,
        trusted_proxy_ips: Vec<IpAddr>,
    ) -> Self {
        let passwords =
            PasswordService::new(65_536, 3, 2).expect("default Argon2id parameters are valid");
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            pool,
            redis,
            schema_version: CURRENT_SCHEMA_VERSION,
            tokens: Arc::new(tokens),
            passwords: Arc::new(passwords),
            rate_limit,
            search: SearchConfig::default(),
            trusted_proxies: Arc::new(TrustedProxies::from_ips(trusted_proxy_ips)),
            app_version: Arc::from(
                option_env!("COOZY_APP_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
            ),
            draining: Arc::new(AtomicBool::new(false)),
            shutdown_tx: Arc::new(shutdown_tx),
            rate_limit_redis: Arc::new(OnceCell::new()),
            cors_allowed_origins: Arc::new(vec![
                "http://localhost".to_owned(),
                "http://localhost:3000".to_owned(),
                "http://localhost:8080".to_owned(),
                "http://localhost:8081".to_owned(),
                "https://localhost".to_owned(),
            ]),
            enable_docs: false,
            allow_legacy_ws_query_token: false,
            max_in_flight_requests: 512,
            request_timeout_seconds: 30,
            sync_snapshot_row_limit: 5_000,
            max_report_days: 730,
            failure_log_retention_days: 30,
            database_max_connections: 5,
            mcp_db_semaphore: Arc::new(Semaphore::new(3)),
            metrics: Arc::new(RuntimeMetrics::default()),
            outbox_notify: Arc::new(Notify::new()),
            db_breaker: circuit_breaker::CircuitBreaker::new(5, Duration::from_secs(15)),
            redis_breaker: circuit_breaker::CircuitBreaker::new(5, Duration::from_secs(15)),
        }
    }

    pub fn from_config(
        pool: PgPool,
        redis: RedisClient,
        tokens: TokenService,
        passwords: PasswordService,
        config: &AppConfig,
    ) -> Self {
        let database_max_connections = config.database.max_connections.max(1);
        let mcp_permits = (database_max_connections.saturating_sub(2)).max(1) as usize;
        let (shutdown_tx, _) = watch::channel(false);
        let trusted_proxies = config.server.trusted_proxies().unwrap_or_else(|_| {
            TrustedProxies::from_ips(config.server.trusted_proxy_ips.iter().copied())
        });
        Self {
            pool,
            redis,
            schema_version: CURRENT_SCHEMA_VERSION,
            tokens: Arc::new(tokens),
            passwords: Arc::new(passwords),
            rate_limit: config.rate_limit,
            search: config.search.clone(),
            trusted_proxies: Arc::new(trusted_proxies),
            app_version: Arc::from(config.server.effective_app_version()),
            draining: Arc::new(AtomicBool::new(false)),
            shutdown_tx: Arc::new(shutdown_tx),
            rate_limit_redis: Arc::new(OnceCell::new()),
            cors_allowed_origins: Arc::new(config.server.cors_allowed_origins.clone()),
            enable_docs: config.server.enable_docs,
            allow_legacy_ws_query_token: config.auth.allow_legacy_ws_query_token,
            max_in_flight_requests: config.server.max_in_flight_requests,
            request_timeout_seconds: config.server.request_timeout_seconds,
            sync_snapshot_row_limit: config.server.sync_snapshot_row_limit,
            max_report_days: config.server.max_report_days,
            failure_log_retention_days: config.server.failure_log_retention_days,
            database_max_connections,
            mcp_db_semaphore: Arc::new(Semaphore::new(mcp_permits)),
            metrics: Arc::new(RuntimeMetrics::default()),
            outbox_notify: Arc::new(Notify::new()),
            db_breaker: circuit_breaker::CircuitBreaker::new(5, Duration::from_secs(15)),
            redis_breaker: circuit_breaker::CircuitBreaker::new(5, Duration::from_secs(15)),
        }
    }

    pub fn token_service(&self) -> &TokenService {
        &self.tokens
    }

    pub fn password_service(&self) -> &PasswordService {
        &self.passwords
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub fn redis(&self) -> &RedisClient {
        &self.redis
    }

    pub fn failure_log_retention_days(&self) -> u32 {
        self.failure_log_retention_days
    }

    pub(crate) fn metrics(&self) -> &RuntimeMetrics {
        &self.metrics
    }

    pub(crate) fn outbox_notify(&self) -> &Notify {
        &self.outbox_notify
    }

    pub(crate) fn trigger_outbox_relay(&self) {
        self.outbox_notify.notify_one();
    }

    pub(crate) fn db_breaker(&self) -> &circuit_breaker::CircuitBreaker {
        &self.db_breaker
    }

    pub(crate) fn redis_breaker(&self) -> &circuit_breaker::CircuitBreaker {
        &self.redis_breaker
    }

    pub(crate) fn mcp_db_semaphore(&self) -> &Semaphore {
        &self.mcp_db_semaphore
    }

    pub(crate) fn database_max_connections(&self) -> u32 {
        self.database_max_connections
    }

    pub fn begin_drain(&self) {
        self.draining.store(true, Ordering::Release);
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::Acquire)
    }

    pub fn signal_stream_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn app_version(&self) -> &str {
        &self.app_version
    }

    pub async fn initialize_rate_limiter(&self) -> Result<(), redis::RedisError> {
        self.redis_connection().await.map(|_| ())
    }

    pub(super) async fn redis_connection(&self) -> Result<ConnectionManager, redis::RedisError> {
        self.rate_limit_redis
            .get_or_try_init(|| self.redis.get_connection_manager())
            .await
            .cloned()
    }

    async fn rate_limit_connection(&self) -> Result<ConnectionManager, redis::RedisError> {
        self.redis_connection().await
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
struct HealthStatus<'a> {
    status: &'static str,
    version: &'a str,
    schema_version: i64,
}

#[derive(Clone, Copy)]
struct RequestActor {
    cafe_id: i64,
    user_id: Option<i64>,
}

fn mounted_routes(state: AppState) -> Router {
    let mut protected_observability = Router::new().route("/metrics", get(metrics));
    if state.enable_docs {
        protected_observability =
            protected_observability.route("/api/v1/openapi.json", get(openapi));
    }
    let protected_observability = protected_observability.route_layer(
        middleware::from_fn_with_state(state.clone(), auth::authenticate),
    );
    let mut app = Router::new()
        .merge(auth::routes(state.clone()))
        .merge(activity_logs::routes(state.clone()))
        .merge(admin_users::routes(state.clone()))
        .merge(api_keys::routes(state.clone()))
        .merge(tables::routes(state.clone()))
        .merge(menu::routes(state.clone()))
        .merge(menu_extras::routes(state.clone()))
        .merge(mfa::routes(state.clone()))
        .merge(customers::routes(state.clone()))
        .merge(waitlist::routes(state.clone()))
        .merge(orders::routes(state.clone()))
        .merge(notifications::routes(state.clone()))
        .merge(financial::routes(state.clone()))
        .merge(inventory::routes(state.clone()))
        .merge(mcp::routes(state.clone()))
        .merge(operations::routes(state.clone()))
        .merge(outbox_admin::routes(state.clone()))
        .merge(pos_config::routes(state.clone()))
        .merge(reports::routes(state.clone()))
        .merge(search::routes(state.clone()))
        .merge(shifts::routes(state.clone()))
        .merge(sync::routes(state.clone()))
        .merge(websocket::routes(state.clone()))
        .merge(remaining::routes(state.clone()))
        .merge(protected_observability)
        .route("/healthz", get(liveness))
        .route("/readyz", get(readiness));
    if state.enable_docs {
        app = app
            .route("/swagger-ui", get(swagger_ui))
            .route("/swagger-ui/", get(swagger_ui))
            .route("/swagger-ui/openapi.json", get(swagger_openapi_json))
            .route("/swagger-ui/swagger-ui.css", get(swagger_ui_css))
            .route(
                "/swagger-ui/swagger-ui-bundle.js",
                get(swagger_ui_bundle_js),
            )
            .route(
                "/swagger-ui/swagger-ui-standalone-preset.js",
                get(swagger_ui_standalone_preset_js),
            )
            .route(
                "/swagger-ui/swagger-initializer.js",
                get(swagger_ui_initializer_js),
            );
    }
    app.fallback(not_found).with_state(state)
}

pub fn router(state: AppState, max_body_bytes: usize) -> Router {
    let failure_logging_state = state.clone();
    let rate_limit_state = state.clone();
    let request_context_state = state.clone();
    let concurrency_state = state.clone();
    let allowed_origins: Vec<HeaderValue> = state
        .cors_allowed_origins
        .iter()
        .filter_map(|origin| HeaderValue::from_str(origin.trim()).ok())
        .collect();
    mounted_routes(state)
        .layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::list(allowed_origins))
                .allow_methods([
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::PATCH,
                    Method::DELETE,
                ])
                .allow_headers([
                    header::AUTHORIZATION,
                    header::ACCEPT,
                    HeaderName::from_static("x-api-key"),
                    HeaderName::from_static("x-transaction-id"),
                    HeaderName::from_static("x-idempotency-key"),
                    HeaderName::from_static("mcp-protocol-version"),
                    HeaderName::from_static("mcp-session-id"),
                    header::CONTENT_TYPE,
                ])
                .expose_headers([
                    HeaderName::from_static("x-transaction-id"),
                    HeaderName::from_static("mcp-session-id"),
                    HeaderName::from_static("mcp-protocol-version"),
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
        .layer(middleware::from_fn_with_state(
            concurrency_state,
            http_concurrency_and_timeout,
        ))
        .layer(middleware::from_fn(normalize_framework_errors))
        .layer(middleware::from_fn_with_state(
            rate_limit_state,
            enforce_rate_limit,
        ))
        .layer(middleware::from_fn_with_state(
            request_context_state,
            request_context,
        ))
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
    if matches!(path, "/healthz" | "/readyz") || request.method() == Method::OPTIONS {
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
                &state.trusted_proxies,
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
    let is_sensitive_auth_route = matches!(
        path,
        "/api/v1/auth/login"
            | "/api/v1/auth/refresh"
            | "/api/v1/auth/register"
            | "/api/v1/auth/signup"
            | "/api/v1/auth/forgot-password"
            | "/api/v1/auth/reset-password"
    );
    let policy_count = if is_sensitive_auth_route { 2 } else { 1 };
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
            security_alerts::emit_red_alert(
                &state,
                security_alerts::RedAlertEvent {
                    alert_kind: "ip_rate_limit_exceeded",
                    dedup_key: format!("{namespace}:{peer}"),
                    title: "Red Alert: IP/Auth rate limit exceeded".to_string(),
                    body: format!(
                        "Client {peer} exceeded {namespace} rate limit ({limit}/min) on {path}."
                    ),
                    cafe_id: None,
                    actor_user_id: None,
                    transaction_id: meta.transaction_id,
                    metadata: serde_json::json!({
                        "namespace": namespace,
                        "peer": peer,
                        "limit": limit,
                        "path": path,
                    }),
                },
            );
            let mut response = ApiError::rate_limited(meta).into_response();
            rate_limit::set_headers(response.headers_mut(), *limit, decision);
            return response;
        }
        decisions[index] = Some((*limit, decision));
    }

    let mut response = next.run(request).await;
    for (limit, decision) in decisions.into_iter().flatten() {
        if !should_preserve_inner_ratelimit(response.headers(), u64::from(decision.remaining)) {
            rate_limit::set_headers(response.headers_mut(), limit, decision);
        }
    }
    response
}

fn trusted_client_ip<'a>(
    remote_ip: IpAddr,
    forwarded_for: impl IntoIterator<Item = &'a HeaderValue>,
    trusted_proxies: &TrustedProxies,
) -> IpAddr {
    if !trusted_proxies.contains(remote_ip) {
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
        .find(|ip| !trusted_proxies.contains(*ip))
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
    if (!status.is_client_error() && !status.is_server_error())
        || (request_path == "/readyz" && state.is_draining())
    {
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

async fn liveness(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
) -> impl IntoResponse {
    success(
        meta,
        StatusCode::OK,
        "Process is alive.",
        HealthStatus {
            status: "ok",
            version: state.app_version(),
            schema_version: state.schema_version,
        },
    )
}

async fn openapi(Extension(meta): Extension<RequestMeta>) -> impl IntoResponse {
    match serde_json::from_str::<serde_json::Value>(include_str!("../docs/openapi.json")) {
        Ok(doc) => success(
            meta,
            StatusCode::OK,
            "OpenAPI document retrieved successfully.",
            doc,
        )
        .into_response(),
        Err(error) => ApiError::internal(meta, error).into_response(),
    }
}

fn static_asset_response(content_type: &'static str, body: &'static [u8]) -> impl IntoResponse {
    (StatusCode::OK, [(header::CONTENT_TYPE, content_type)], body)
}

async fn swagger_ui() -> impl IntoResponse {
    let html = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Coozy Cafe API Docs</title>
  <link rel="stylesheet" href="/swagger-ui/swagger-ui.css">
</head>
<body>
  <div id="swagger-ui"></div>
  <script src="/swagger-ui/swagger-ui-bundle.js" charset="UTF-8"></script>
  <script src="/swagger-ui/swagger-ui-standalone-preset.js" charset="UTF-8"></script>
  <script src="/swagger-ui/swagger-initializer.js" charset="UTF-8"></script>
</body>
</html>"#;
    static_asset_response("text/html; charset=utf-8", html.as_bytes())
}

async fn swagger_openapi_json() -> impl IntoResponse {
    static_asset_response(
        "application/json; charset=utf-8",
        include_bytes!("../docs/openapi.json"),
    )
}

async fn swagger_ui_css() -> impl IntoResponse {
    static_asset_response(
        "text/css; charset=utf-8",
        include_bytes!("../assets/swagger-ui/swagger-ui.css"),
    )
}

async fn swagger_ui_bundle_js() -> impl IntoResponse {
    static_asset_response(
        "application/javascript; charset=utf-8",
        include_bytes!("../assets/swagger-ui/swagger-ui-bundle.js"),
    )
}

async fn swagger_ui_standalone_preset_js() -> impl IntoResponse {
    static_asset_response(
        "application/javascript; charset=utf-8",
        include_bytes!("../assets/swagger-ui/swagger-ui-standalone-preset.js"),
    )
}

async fn swagger_ui_initializer_js() -> impl IntoResponse {
    static_asset_response(
        "application/javascript; charset=utf-8",
        include_bytes!("../assets/swagger-ui/swagger-initializer.js"),
    )
}

async fn metrics(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
) -> impl IntoResponse {
    let _ = meta;
    let m = state.metrics();
    let pool_size = state.pool.size();
    let pool_idle = state.pool.num_idle();
    let ws_active = websocket::active_connection_count();
    let db_cb_state = state.db_breaker.state();
    let redis_cb_state = state.redis_breaker.state();
    let draining = u8::from(state.is_draining());
    let app_version = state.app_version();
    let cb_val = |s: circuit_breaker::CircuitState| match s {
        circuit_breaker::CircuitState::Closed => 0,
        circuit_breaker::CircuitState::HalfOpen => 1,
        circuit_breaker::CircuitState::Open => 2,
    };
    let body = format!(
        "# HELP coozy_backend_up Backend process is running.\n\
         # TYPE coozy_backend_up gauge\n\
         coozy_backend_up 1\n\
         # HELP coozy_build_info Build version and expected schema version of this instance.\n\
         # TYPE coozy_build_info gauge\n\
         coozy_build_info{{version=\"{app_version}\",schema_version=\"{schema_version}\"}} 1\n\
         # HELP coozy_backend_draining Instance is draining traffic before shutdown (1=draining, 0=active).\n\
         # TYPE coozy_backend_draining gauge\n\
         coozy_backend_draining {draining}\n\
         # HELP coozy_schema_version Active PostgreSQL schema version expected by binary.\n\
         # TYPE coozy_schema_version gauge\n\
         coozy_schema_version {schema_version}\n\
         # HELP coozy_http_requests_total Total HTTP requests processed.\n\
         # TYPE coozy_http_requests_total counter\n\
         coozy_http_requests_total {requests}\n\
         # HELP coozy_http_requests_in_flight Current in-flight HTTP requests.\n\
         # TYPE coozy_http_requests_in_flight gauge\n\
         coozy_http_requests_in_flight {in_flight}\n\
         # HELP coozy_http_responses_total HTTP responses grouped by status class.\n\
         # TYPE coozy_http_responses_total counter\n\
         coozy_http_responses_total{{class=\"2xx\"}} {r2xx}\n\
         coozy_http_responses_total{{class=\"4xx\"}} {r4xx}\n\
         coozy_http_responses_total{{class=\"5xx\"}} {r5xx}\n\
         # HELP coozy_db_pool_connections PostgreSQL pool connection count.\n\
         # TYPE coozy_db_pool_connections gauge\n\
         coozy_db_pool_connections {pool_size}\n\
         # HELP coozy_db_pool_idle PostgreSQL idle connection count.\n\
         # TYPE coozy_db_pool_idle gauge\n\
         coozy_db_pool_idle {pool_idle}\n\
         # HELP coozy_ws_active_connections Active KDS WebSocket connections.\n\
         # TYPE coozy_ws_active_connections gauge\n\
         coozy_ws_active_connections {ws_active}\n\
         # HELP coozy_outbox_events_published_total Outbox events successfully published.\n\
         # TYPE coozy_outbox_events_published_total counter\n\
         coozy_outbox_events_published_total {outbox_ok}\n\
         # HELP coozy_outbox_events_failed_total Outbox publish failures recorded.\n\
         # TYPE coozy_outbox_events_failed_total counter\n\
         coozy_outbox_events_failed_total {outbox_err}\n\
         # HELP coozy_retention_deleted_rows_total Rows purged by retention background worker.\n\
         # TYPE coozy_retention_deleted_rows_total counter\n\
         coozy_retention_deleted_rows_total {retention}\n\
         # HELP coozy_circuit_breaker_state Circuit breaker state (0=closed, 1=half_open, 2=open).\n\
         # TYPE coozy_circuit_breaker_state gauge\n\
         coozy_circuit_breaker_state{{dependency=\"postgres\",state=\"{db_cb_name}\"}} {db_cb_val}\n\
         coozy_circuit_breaker_state{{dependency=\"redis\",state=\"{redis_cb_name}\"}} {redis_cb_val}\n",
        schema_version = state.schema_version,
        db_cb_name = db_cb_state.as_str(),
        db_cb_val = cb_val(db_cb_state),
        redis_cb_name = redis_cb_state.as_str(),
        redis_cb_val = cb_val(redis_cb_state),
        requests = m.http_requests_total.load(Ordering::Relaxed),
        in_flight = m.http_requests_in_flight.load(Ordering::Relaxed),
        r2xx = m.http_responses_2xx.load(Ordering::Relaxed),
        r4xx = m.http_responses_4xx.load(Ordering::Relaxed),
        r5xx = m.http_responses_5xx.load(Ordering::Relaxed),
        outbox_ok = m.outbox_events_published_total.load(Ordering::Relaxed),
        outbox_err = m.outbox_events_failed_total.load(Ordering::Relaxed),
        retention = m.retention_deleted_rows_total.load(Ordering::Relaxed),
    );
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
}

async fn readiness(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
) -> Result<Response, ApiError> {
    if state.is_draining() {
        let mut resp = ApiError::service_unavailable(meta).into_response();
        resp.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(resp);
    }
    if let Err(retry_after) = state.db_breaker.allow_request() {
        let mut resp = ApiError::service_unavailable(meta).into_response();
        if let Ok(val) = HeaderValue::from_str(&retry_after.as_secs().max(1).to_string()) {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(resp);
    }

    let database_check = async {
        let _: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&state.pool)
            .await?;
        sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
            "SELECT MAX(version), COALESCE(MAX(min_compatible_version), 1) FROM schema_migrations",
        )
        .fetch_one(&state.pool)
        .await
    };
    let database_ready = match timeout(Duration::from_secs(2), database_check).await {
        Ok(Ok((max_version, required_min_version))) => {
            state.db_breaker.record_success();
            check_schema_readiness(max_version, required_min_version, state.schema_version)
        }
        Ok(Err(error)) => {
            state.db_breaker.record_failure();
            return Err(ApiError::dependency_unavailable(meta, error));
        }
        Err(error) => {
            state.db_breaker.record_failure();
            return Err(ApiError::dependency_unavailable(meta, error));
        }
    };

    if let Err(retry_after) = state.redis_breaker.allow_request() {
        let mut resp = ApiError::service_unavailable(meta).into_response();
        if let Ok(val) = HeaderValue::from_str(&retry_after.as_secs().max(1).to_string()) {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(resp);
    }

    let redis_check = async {
        let mut connection = state.redis.get_multiplexed_async_connection().await?;
        let reply = redis::cmd("PING")
            .query_async::<String>(&mut connection)
            .await?;
        Ok::<bool, redis::RedisError>(reply == "PONG")
    };
    let redis_ready = match timeout(Duration::from_secs(2), redis_check).await {
        Ok(Ok(ready)) => {
            state.redis_breaker.record_success();
            ready
        }
        Ok(Err(error)) => {
            state.redis_breaker.record_failure();
            return Err(ApiError::dependency_unavailable(meta, error));
        }
        Err(error) => {
            state.redis_breaker.record_failure();
            return Err(ApiError::dependency_unavailable(meta, error));
        }
    };

    if !database_ready || !redis_ready || state.schema_version < CURRENT_SCHEMA_VERSION {
        return Err(ApiError::service_unavailable(meta));
    }

    let mut resp = success(
        meta,
        StatusCode::OK,
        "Service is ready.",
        HealthStatus {
            status: "ready",
            version: state.app_version(),
            schema_version: state.schema_version,
        },
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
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

fn is_public_docs_asset(path: &str, enable_docs: bool) -> bool {
    enable_docs
        && matches!(
            path,
            "/swagger-ui"
                | "/swagger-ui/"
                | "/swagger-ui/openapi.json"
                | "/swagger-ui/swagger-ui.css"
                | "/swagger-ui/swagger-ui-bundle.js"
                | "/swagger-ui/swagger-ui-standalone-preset.js"
                | "/swagger-ui/swagger-initializer.js"
        )
}

async fn request_context(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let raw_transaction_header = request
        .headers()
        .get("x-transaction-id")
        .and_then(|value| value.to_str().ok());
    let transaction_id = parse_transaction_id(raw_transaction_header);
    let meta = RequestMeta {
        transaction_id: transaction_id.unwrap_or_else(Uuid::new_v4),
    };

    let is_mcp_without_header =
        request.uri().path() == "/api/v1/mcp" && raw_transaction_header.is_none();
    let is_probe_without_header =
        matches!(request.uri().path(), "/healthz" | "/readyz") && raw_transaction_header.is_none();
    if transaction_id.is_none()
        && !is_mcp_without_header
        && !is_probe_without_header
        && !is_public_docs_asset(request.uri().path(), state.enable_docs)
    {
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
    let is_mcp = request.uri().path() == "/api/v1/mcp";
    let meta = request.extensions().get::<RequestMeta>().copied();
    let response = next.run(request).await;

    if let Some(meta) = meta {
        if response.status() == StatusCode::PAYLOAD_TOO_LARGE {
            return ApiError::payload_too_large(meta).into_response();
        }
        if is_mcp {
            return response;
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

fn http_concurrency_semaphore(limit: usize) -> &'static Semaphore {
    static SEMAPHORE: OnceLock<Semaphore> = OnceLock::new();
    SEMAPHORE.get_or_init(|| Semaphore::new(limit.max(1)))
}

async fn http_concurrency_and_timeout(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if request.uri().path().starts_with("/api/v1/ws/") {
        return next.run(request).await;
    }
    struct InFlightGuard<'a>(&'a AtomicUsize);
    impl Drop for InFlightGuard<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
    }
    state
        .metrics
        .http_requests_total
        .fetch_add(1, Ordering::Relaxed);
    state
        .metrics
        .http_requests_in_flight
        .fetch_add(1, Ordering::Relaxed);
    let _in_flight = InFlightGuard(&state.metrics.http_requests_in_flight);

    let meta = request
        .extensions()
        .get::<RequestMeta>()
        .copied()
        .unwrap_or(RequestMeta {
            transaction_id: Uuid::new_v4(),
        });
    let Ok(_permit) = http_concurrency_semaphore(state.max_in_flight_requests).try_acquire() else {
        state
            .metrics
            .http_responses_5xx
            .fetch_add(1, Ordering::Relaxed);
        return ApiError::service_unavailable(meta).into_response();
    };
    let timeout_seconds = state.request_timeout_seconds.max(1);
    let response = match timeout(Duration::from_secs(timeout_seconds), next.run(request)).await {
        Ok(response) => response,
        Err(_) => {
            tracing::warn!(
                transaction_id = %meta.transaction_id,
                timeout_seconds,
                "HTTP request timed out"
            );
            ApiError::service_unavailable(meta).into_response()
        }
    };
    match response.status().as_u16() {
        200..=399 => {
            state
                .metrics
                .http_responses_2xx
                .fetch_add(1, Ordering::Relaxed);
        }
        400..=499 => {
            state
                .metrics
                .http_responses_4xx
                .fetch_add(1, Ordering::Relaxed);
        }
        500..=599 => {
            state
                .metrics
                .http_responses_5xx
                .fetch_add(1, Ordering::Relaxed);
        }
        _ => {}
    }
    response
}

pub(super) fn should_preserve_inner_ratelimit(
    existing: &axum::http::HeaderMap,
    outer_remaining: u64,
) -> bool {
    existing
        .get("ratelimit-remaining")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|inner_remaining| inner_remaining < outer_remaining)
}

async fn security_headers(request: Request<Body>, next: Next) -> Response {
    let is_docs_path = {
        let path = request.uri().path();
        path == "/swagger-ui" || path.starts_with("/swagger-ui/")
    };
    let mut response = next.run(request).await;
    let use_docs_csp = is_docs_path && response.status().is_success();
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
        HeaderValue::from_static(if use_docs_csp {
            "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none';"
        } else {
            "default-src 'self'; frame-ancestors 'none';"
        }),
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
    use std::net::IpAddr;

    use super::{
        AppState, TokenService, TrustedProxies, not_found, parse_transaction_id, router,
        trusted_client_ip,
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
        let trusted_proxies = TrustedProxies::from_ips([proxy, second_proxy]);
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
                    .uri("/api/v1/tables")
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
    async fn health_and_readiness_probes_allow_headerless_lb_requests_and_report_draining() {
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
        let state = AppState::new(pool, redis, tokens, RateLimitConfig::default(), Vec::new());
        let app = router(state.clone(), 1024);

        // Headerless /healthz works for Kubernetes/ALB/HAProxy probes and reports version
        let liveness_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .expect("request should be well-formed"),
            )
            .await
            .expect("router should handle headerless /healthz");
        assert_eq!(liveness_res.status(), axum::http::StatusCode::OK);
        let liveness_body = to_bytes(liveness_res.into_body(), 4096).await.unwrap();
        let liveness_json: serde_json::Value = serde_json::from_slice(&liveness_body).unwrap();
        assert_eq!(liveness_json["data"]["status"], "ok");
        assert!(
            !liveness_json["data"]["version"]
                .as_str()
                .unwrap_or("")
                .is_empty()
        );

        // Malformed X-Transaction-ID on /healthz is still rejected
        let malformed_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .header("x-transaction-id", "not-a-uuid")
                    .body(Body::empty())
                    .expect("request should be well-formed"),
            )
            .await
            .expect("router should reject malformed transaction id");
        assert_eq!(
            malformed_res.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );

        // Draining flips /readyz to 503 without needing Redis/DB, while /healthz remains 200
        state.begin_drain();
        assert!(state.is_draining());
        let ready_draining_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/readyz")
                    .body(Body::empty())
                    .expect("request should be well-formed"),
            )
            .await
            .expect("router should handle headerless /readyz while draining");
        assert_eq!(
            ready_draining_res.status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            ready_draining_res
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
            Some("5")
        );
        assert_eq!(
            ready_draining_res
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        let liveness_still_ok = app
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .expect("request should be well-formed"),
            )
            .await
            .unwrap();
        assert_eq!(liveness_still_ok.status(), axum::http::StatusCode::OK);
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

    #[tokio::test]
    async fn search_suggestions_route_requires_authentication() {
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
        let state = AppState::new(pool, redis, tokens, RateLimitConfig::default(), Vec::new());
        let app = super::search::routes(state.clone())
            .with_state(state.clone())
            .layer(axum::middleware::from_fn_with_state(
                state,
                super::request_context,
            ));

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/search/suggestions?q=lat")
                    .header("x-transaction-id", Uuid::new_v4().to_string())
                    .body(Body::empty())
                    .expect("request should be well-formed"),
            )
            .await
            .expect("router should handle unauthenticated request");

        assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn metrics_endpoint_and_conformance_invariants_hold() {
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
        let state = AppState::new(pool, redis, tokens, RateLimitConfig::default(), Vec::new());
        let response = super::metrics(
            super::State(state),
            Extension(crate::error::RequestMeta {
                transaction_id: Uuid::new_v4(),
            }),
        )
        .await
        .into_response();
        let body = to_bytes(response.into_body(), 16_384)
            .await
            .expect("metrics response should fit in buffer");
        let text = String::from_utf8(body.to_vec()).expect("metrics output should be UTF-8");
        assert!(
            text.contains("coozy_http_requests_total"),
            "metrics endpoint must expose real request telemetry"
        );
        assert!(
            text.contains("coozy_outbox_events_published_total"),
            "metrics endpoint must expose outbox publish counter"
        );
        assert!(
            text.contains("coozy_ws_active_connections"),
            "metrics endpoint must expose WebSocket connection gauge"
        );
        assert!(
            text.contains("coozy_build_info{"),
            "metrics endpoint must expose build version metadata"
        );
        assert!(
            text.contains("coozy_backend_draining 0"),
            "metrics endpoint must expose draining state gauge"
        );

        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            "ratelimit-remaining",
            axum::http::HeaderValue::from_static("5"),
        );
        assert!(super::should_preserve_inner_ratelimit(&headers, 50));
        assert!(!super::should_preserve_inner_ratelimit(&headers, 2));
    }

    #[tokio::test]
    async fn full_router_mounts_all_feature_routes_and_enforces_auth_or_validation() {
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
        let state = AppState::new(pool, redis, tokens, RateLimitConfig::default(), Vec::new());
        let app = super::mounted_routes(state.clone())
            .layer(axum::middleware::from_fn(super::normalize_framework_errors))
            .layer(axum::middleware::from_fn_with_state(
                state,
                super::request_context,
            ));

        let protected_gets = [
            "/metrics",
            "/api/v1/auth/mfa/status",
            "/api/v1/settings/taxes",
            "/api/v1/settings/discounts",
            "/api/v1/settings/extra-charges",
            "/api/v1/settings/payment-modes",
            "/api/v1/settings/payment-methods",
            "/api/v1/settings/app",
            "/api/v1/admin/audit-events",
            "/api/v1/admin/failure-logs",
            "/api/v1/admin/webhooks",
            "/api/v1/shifts",
            "/api/v1/shifts/current",
            "/api/v1/sync/conflicts",
            "/api/v1/notifications/stream",
            "/api/v1/combos",
            "/api/v1/inventory/alerts",
            "/api/v1/inventory/adjustments",
            "/api/v1/inventory/thresholds",
            "/api/v1/purchases/bills",
            "/api/v1/kitchen/items",
            "/api/v1/loyalty/leaderboard",
            "/api/v1/attendance",
            "/api/v1/integrations/menu",
            "/api/v1/integrations/orders",
            "/api/v1/integrations/inventory",
        ];
        for path in protected_gets {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(path)
                        .header("x-transaction-id", Uuid::new_v4().to_string())
                        .body(Body::empty())
                        .expect("valid request"),
                )
                .await
                .expect("router should respond");
            assert_eq!(
                response.status(),
                axum::http::StatusCode::UNAUTHORIZED,
                "expected 401 on protected route {path}, got {}",
                response.status()
            );
        }

        for public_post in [
            "/api/v1/auth/signup",
            "/api/v1/auth/forgot-password",
            "/api/v1/auth/reset-password",
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(public_post)
                        .header("content-type", "application/json")
                        .header("x-transaction-id", Uuid::new_v4().to_string())
                        .body(Body::from("{}"))
                        .expect("valid request"),
                )
                .await
                .expect("router should respond");
            assert_eq!(
                response.status(),
                axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                "expected 422 on invalid public POST {public_post}, got {}",
                response.status()
            );
        }
    }

    fn strip_test_modules(source: &str) -> &str {
        if let Some(pos) = source.find("\n#[cfg(test)]\nmod ") {
            &source[..pos]
        } else if let Some(pos) = source.find("\n#[cfg(test)]\r\nmod ") {
            &source[..pos]
        } else {
            source
        }
    }

    fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .expect("http source dir should be readable")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    fn has_call_token(haystack: &str, name: &str) -> bool {
        let needle = format!("{name}(");
        let bytes = haystack.as_bytes();
        let mut start = 0;
        while let Some(idx) = haystack[start..].find(&needle) {
            let abs = start + idx;
            let prev_ok = abs == 0 || {
                let b = bytes[abs - 1];
                !b.is_ascii_alphanumeric() && b != b'_'
            };
            if prev_ok {
                return true;
            }
            start = abs + needle.len();
        }
        false
    }

    fn extract_registered_routes()
    -> std::collections::BTreeMap<String, std::collections::BTreeSet<String>> {
        let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut files = vec![manifest.join("src/http.rs")];
        collect_rs_files(&manifest.join("src/http"), &mut files);

        let mut routes: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
            std::collections::BTreeMap::new();

        for file in files {
            let raw = std::fs::read_to_string(&file).expect("HTTP module should be readable");
            let src = strip_test_modules(&raw);
            let mut offset = 0;
            while let Some(rel_idx) = src[offset..].find(".route(") {
                let call_start = offset + rel_idx + ".route(".len();
                let bytes = src.as_bytes();
                let mut i = call_start;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= bytes.len() || bytes[i] != b'"' {
                    offset = call_start;
                    continue;
                }
                i += 1;
                let path_start = i;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                let path = src[path_start..i].to_owned();
                i += 1; // skip closing quote
                let expr_start = i;
                let mut depth: usize = 1;
                let mut in_str = false;
                let mut escaped = false;
                while i < bytes.len() && depth > 0 {
                    let b = bytes[i];
                    if in_str {
                        if escaped {
                            escaped = false;
                        } else if b == b'\\' {
                            escaped = true;
                        } else if b == b'"' {
                            in_str = false;
                        }
                    } else {
                        match b {
                            b'"' => in_str = true,
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                    }
                    i += 1;
                }
                let expr = &src[expr_start..i.saturating_sub(1)];
                let entry = routes.entry(path).or_default();
                if has_call_token(expr, "any_service") {
                    entry.insert("get".to_owned());
                    entry.insert("post".to_owned());
                    entry.insert("delete".to_owned());
                } else {
                    for method in ["get", "post", "put", "patch", "delete"] {
                        if has_call_token(expr, method) {
                            entry.insert(method.to_owned());
                        }
                    }
                }
                offset = i;
            }
        }
        routes
    }

    fn verify_openapi_refs(node: &serde_json::Value, components: &serde_json::Value) {
        match node {
            serde_json::Value::Object(map) => {
                if let Some(ref_str) = map.get("$ref").and_then(|v| v.as_str()) {
                    let rest = ref_str
                        .strip_prefix("#/components/")
                        .unwrap_or_else(|| panic!("unexpected $ref format: {ref_str}"));
                    let (kind, name) = rest
                        .split_once('/')
                        .unwrap_or_else(|| panic!("invalid component $ref: {ref_str}"));
                    assert!(
                        components[kind].get(name).is_some(),
                        "dangling OpenAPI $ref: {ref_str}"
                    );
                }
                for val in map.values() {
                    verify_openapi_refs(val, components);
                }
            }
            serde_json::Value::Array(arr) => {
                for val in arr {
                    verify_openapi_refs(val, components);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn openapi_spec_contains_all_registered_routes_and_valid_summaries() {
        let doc: serde_json::Value = serde_json::from_str(include_str!("../docs/openapi.json"))
            .expect("docs/openapi.json must be valid JSON");
        let components = &doc["components"];
        assert!(
            components["schemas"].is_object()
                && !components["schemas"].as_object().unwrap().is_empty(),
            "OpenAPI spec must define reusable components.schemas"
        );
        verify_openapi_refs(&doc["paths"], components);
        verify_openapi_refs(components, components);

        let paths = doc["paths"]
            .as_object()
            .expect("OpenAPI spec must define paths object");
        let registered = extract_registered_routes();
        assert!(
            registered.len() >= 170,
            "expected full router extraction, found {} routes",
            registered.len()
        );

        for (reg_path, reg_methods) in &registered {
            let entry = paths
                .get(reg_path)
                .unwrap_or_else(|| panic!("missing OpenAPI path for mounted route {reg_path}"))
                .as_object()
                .expect("path item must be object");
            for method in reg_methods {
                assert!(
                    entry.contains_key(method),
                    "missing HTTP method {method} on documented path {reg_path}"
                );
            }
        }
        for spec_path in paths.keys() {
            assert!(
                registered.contains_key(spec_path),
                "OpenAPI documents unmounted path {spec_path}"
            );
        }

        let bodyless_mutations: std::collections::HashSet<(&str, &str)> = [
            ("post", "/api/v1/auth/logout"),
            ("post", "/api/v1/auth/mfa/setup"),
            ("post", "/api/v1/sold-out-board/reset-all"),
            ("patch", "/api/v1/notifications/read-all"),
            ("patch", "/api/v1/notifications/{notification_id}/read"),
            ("post", "/api/v1/ws/kitchen/ticket"),
            ("post", "/api/v1/admin/api-keys/{key_id}/rotate"),
            ("post", "/api/v1/admin/webhooks/{webhook_id}/rotate-secret"),
            ("post", "/api/v1/admin/webhooks/{webhook_id}/test"),
            ("post", "/api/v1/admin/outbox/{event_id}/replay"),
        ]
        .into_iter()
        .collect();

        for (path, entry) in paths {
            let obj = entry.as_object().expect("path item must be object");
            assert!(!obj.is_empty(), "empty operations for {path}");
            let mut path_placeholders = Vec::new();
            let mut scan = path.as_str();
            while let Some(open) = scan.find('{') {
                if let Some(close) = scan[open + 1..].find('}') {
                    path_placeholders.push(&scan[open + 1..open + 1 + close]);
                    scan = &scan[open + 1 + close + 1..];
                } else {
                    break;
                }
            }
            for (method, op) in obj {
                if !matches!(method.as_str(), "get" | "post" | "put" | "patch" | "delete") {
                    continue;
                }
                let summary = op["summary"].as_str().unwrap_or("");
                assert!(
                    !summary.trim().is_empty(),
                    "missing summary for {method} {path}"
                );
                let desc = op["description"].as_str().unwrap_or("");
                assert!(
                    !desc.trim().is_empty(),
                    "missing description for {method} {path}"
                );
                assert!(
                    op["tags"].as_array().is_some_and(|t| !t.is_empty()),
                    "missing tags for {method} {path}"
                );
                let resps = op["responses"]
                    .as_object()
                    .unwrap_or_else(|| panic!("missing responses on {method} {path}"));
                assert!(
                    resps
                        .keys()
                        .any(|k| k.starts_with('1') || k.starts_with('2')),
                    "missing 1xx/2xx response on {method} {path}"
                );
                for placeholder in &path_placeholders {
                    let declared = op["parameters"].as_array().is_some_and(|params| {
                        params.iter().any(|p| {
                            p["in"] == "path" && p["name"] == *placeholder && p["required"] == true
                        })
                    });
                    assert!(
                        declared,
                        "missing required path parameter '{placeholder}' on {method} {path}"
                    );
                }
                if path.starts_with("/api/v1/")
                    && matches!(method.as_str(), "post" | "put" | "patch")
                    && !bodyless_mutations.contains(&(method.as_str(), path.as_str()))
                {
                    assert!(
                        op["requestBody"]["content"]["application/json"]["schema"].is_object(),
                        "missing requestBody JSON schema on {method} {path}"
                    );
                }
            }
        }
        assert!(
            !paths.contains_key("/swagger-ui/app.js")
                && !paths.contains_key("/swagger-ui/style.css"),
            "legacy placeholder Swagger asset routes must be removed from OpenAPI spec"
        );
        for (path, method) in [
            ("/api/v1/auth/signup", "post"),
            ("/api/v1/auth/login", "post"),
            ("/api/v1/auth/refresh", "post"),
            ("/api/v1/tables", "post"),
        ] {
            let req_body = &paths[path][method]["requestBody"];
            assert_eq!(
                req_body["required"], true,
                "expected required requestBody on {method} {path}"
            );
            let media = &req_body["content"]["application/json"];
            assert!(
                media["schema"].is_object(),
                "expected JSON schema on {method} {path}"
            );
            assert!(
                media["example"].is_object(),
                "expected JSON example on {method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn full_router_serves_every_documented_openapi_route() {
        let doc: serde_json::Value = serde_json::from_str(include_str!("../docs/openapi.json"))
            .expect("docs/openapi.json must be valid JSON");
        let paths = doc["paths"].as_object().expect("paths object");
        let app = docs_test_router(true);

        for (template, entry) in paths {
            let mut concrete_uri = String::with_capacity(template.len() + 64);
            let mut rest = template.as_str();
            while let Some(open) = rest.find('{') {
                concrete_uri.push_str(&rest[..open]);
                let after_open = &rest[open + 1..];
                let close = after_open
                    .find('}')
                    .unwrap_or_else(|| panic!("unclosed path placeholder in {template}"));
                let param = &after_open[..close];
                let replacement = match param {
                    "role_id" | "leave_id" | "conflict_id" => "1".to_owned(),
                    "report_name" => "sales-trends".to_owned(),
                    "drill_down_name" => "period-sales".to_owned(),
                    "setting_key" => "sample_setting".to_owned(),
                    _ => Uuid::new_v4().to_string(),
                };
                concrete_uri.push_str(&replacement);
                rest = &after_open[close + 1..];
            }
            concrete_uri.push_str(rest);
            assert!(
                !concrete_uri.contains('{'),
                "unsubstituted path template in {template}: {concrete_uri}"
            );

            for method in entry.as_object().expect("path item").keys() {
                let req_method = match method.as_str() {
                    "get" => axum::http::Method::GET,
                    "post" => axum::http::Method::POST,
                    "put" => axum::http::Method::PUT,
                    "patch" => axum::http::Method::PATCH,
                    "delete" => axum::http::Method::DELETE,
                    _ => continue,
                };
                let mut builder = Request::builder()
                    .method(req_method.clone())
                    .uri(&concrete_uri)
                    .header("x-transaction-id", Uuid::new_v4().to_string());
                let body = if matches!(
                    req_method,
                    axum::http::Method::POST | axum::http::Method::PUT | axum::http::Method::PATCH
                ) {
                    builder = builder.header("content-type", "application/json");
                    Body::from("{}")
                } else {
                    Body::empty()
                };
                let response = app
                    .clone()
                    .oneshot(builder.body(body).expect("valid request"))
                    .await
                    .expect("router should respond");
                assert_ne!(
                    response.status(),
                    axum::http::StatusCode::NOT_FOUND,
                    "route {method} {template} ({concrete_uri}) hit 404 fallback"
                );
                assert_ne!(
                    response.status(),
                    axum::http::StatusCode::METHOD_NOT_ALLOWED,
                    "route {method} {template} ({concrete_uri}) returned 405 Method Not Allowed"
                );
            }
        }
    }

    fn docs_test_router(enable_docs: bool) -> axum::Router {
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
        let mut state = AppState::new(pool, redis, tokens, RateLimitConfig::default(), Vec::new());
        state.enable_docs = enable_docs;
        super::mounted_routes(state.clone())
            .layer(axum::middleware::from_fn(super::normalize_framework_errors))
            .layer(axum::middleware::from_fn_with_state(
                state,
                super::request_context,
            ))
            .layer(axum::middleware::from_fn(super::security_headers))
    }

    #[tokio::test]
    async fn swagger_ui_routes_honor_enable_docs_flag() {
        let disabled_app = docs_test_router(false);
        let disabled_ui = disabled_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/swagger-ui")
                    .body(Body::empty())
                    .expect("valid request"),
            )
            .await
            .expect("router should respond");
        assert_eq!(
            disabled_ui.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );

        let disabled_spec = disabled_app
            .oneshot(
                Request::builder()
                    .uri("/swagger-ui/openapi.json")
                    .header("x-transaction-id", Uuid::new_v4().to_string())
                    .body(Body::empty())
                    .expect("valid request"),
            )
            .await
            .expect("router should respond");
        assert_eq!(disabled_spec.status(), axum::http::StatusCode::NOT_FOUND);

        let enabled_app = docs_test_router(true);
        for asset_path in [
            "/swagger-ui",
            "/swagger-ui/",
            "/swagger-ui/swagger-ui.css",
            "/swagger-ui/swagger-ui-bundle.js",
            "/swagger-ui/swagger-ui-standalone-preset.js",
            "/swagger-ui/swagger-initializer.js",
            "/swagger-ui/openapi.json",
        ] {
            let response = enabled_app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(asset_path)
                        .body(Body::empty())
                        .expect("valid request"),
                )
                .await
                .expect("router should respond");
            assert_eq!(
                response.status(),
                axum::http::StatusCode::OK,
                "expected 200 OK for {asset_path}"
            );
        }

        let html_res = enabled_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/swagger-ui")
                    .body(Body::empty())
                    .expect("valid request"),
            )
            .await
            .expect("router should respond");
        let html_bytes = to_bytes(html_res.into_body(), 16_384)
            .await
            .expect("html should fit");
        let html = String::from_utf8(html_bytes.to_vec()).expect("utf-8 html");
        for needle in [
            "/swagger-ui/swagger-ui.css",
            "/swagger-ui/swagger-ui-bundle.js",
            "/swagger-ui/swagger-ui-standalone-preset.js",
            "/swagger-ui/swagger-initializer.js",
        ] {
            assert!(
                html.contains(needle),
                "missing {needle} in /swagger-ui HTML"
            );
        }

        let spec_res = enabled_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/swagger-ui/openapi.json")
                    .body(Body::empty())
                    .expect("valid request"),
            )
            .await
            .expect("router should respond");
        let spec_bytes = to_bytes(spec_res.into_body(), 2 * 1024 * 1024)
            .await
            .expect("spec should fit");
        let spec_json: serde_json::Value =
            serde_json::from_slice(&spec_bytes).expect("raw OpenAPI spec must be valid JSON");
        assert_eq!(spec_json["openapi"], "3.1.0");
        assert!(spec_json["paths"].is_object());

        let protected_spec_res = enabled_app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/openapi.json")
                    .header("x-transaction-id", Uuid::new_v4().to_string())
                    .body(Body::empty())
                    .expect("valid request"),
            )
            .await
            .expect("router should respond");
        assert_eq!(
            protected_spec_res.status(),
            axum::http::StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn security_headers_scope_swagger_ui_csp_without_relaxing_api() {
        let enabled_app = docs_test_router(true);
        for path in ["/swagger-ui", "/swagger-ui/swagger-ui.css"] {
            let response = enabled_app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(path)
                        .body(Body::empty())
                        .expect("valid request"),
                )
                .await
                .expect("router should respond");
            let csp = response
                .headers()
                .get("content-security-policy")
                .and_then(|value| value.to_str().ok())
                .expect("CSP header must be present");
            assert!(
                csp.contains("img-src 'self' data:"),
                "expected data: image CSP on {path}, got {csp}"
            );
            assert!(
                csp.contains("style-src 'self' 'unsafe-inline'"),
                "expected inline style CSP on {path}, got {csp}"
            );
        }

        let health_res = enabled_app
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .header("x-transaction-id", Uuid::new_v4().to_string())
                    .body(Body::empty())
                    .expect("valid request"),
            )
            .await
            .expect("router should respond");
        assert_eq!(
            health_res
                .headers()
                .get("content-security-policy")
                .and_then(|value| value.to_str().ok()),
            Some("default-src 'self'; frame-ancestors 'none';")
        );
    }

    #[tokio::test]
    async fn swagger_ui_initializer_disables_external_validator_and_injects_tx_id() {
        let enabled_app = docs_test_router(true);
        let res = enabled_app
            .oneshot(
                Request::builder()
                    .uri("/swagger-ui/swagger-initializer.js")
                    .body(Body::empty())
                    .expect("valid request"),
            )
            .await
            .expect("router should respond");
        assert_eq!(res.status(), axum::http::StatusCode::OK);
        let bytes = to_bytes(res.into_body(), 16_384)
            .await
            .expect("initializer should fit");
        let js = String::from_utf8(bytes.to_vec()).expect("utf-8 javascript");
        assert!(
            js.contains("validatorUrl: null"),
            "SwaggerUIBundle must disable external validator.swagger.io badge calls"
        );
        assert!(js.contains("requestInterceptor"));
        assert!(js.contains("X-Transaction-ID"));
    }
}
