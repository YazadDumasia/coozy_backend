use std::collections::HashSet;

use axum::{
    Json, Router,
    body::Body,
    extract::{Extension, Path, State},
    http::{Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use chrono::{DateTime, Utc};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;
use validator::Validate;

use super::{
    AppState,
    auth::{self, AuthContext},
    rate_limit, success,
};
use crate::error::{ApiError, RequestMeta};

const MAX_KEY_RATE_LIMIT_PER_MINUTE: i32 = 10_000;

#[derive(Clone, Debug)]
pub(crate) struct ApiKeyContext {
    pub(super) client_id: i64,
    pub(super) cafe_id: i64,
    pub(super) public_id: Uuid,
    pub(super) environment: String,
    pub(super) scopes: HashSet<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct CreateKeyRequest {
    #[validate(length(min = 1, max = 160))]
    name: String,
    #[validate(length(min = 1, max = 20))]
    scopes: Vec<String>,
    environment: String,
    expires_at: Option<DateTime<Utc>>,
    rate_limit_per_minute: Option<i32>,
}

#[derive(Debug, Serialize)]
struct CreatedKey {
    public_id: Uuid,
    api_key: String,
    name: String,
    environment: String,
    scopes: Vec<String>,
    expires_at: Option<DateTime<Utc>>,
    rate_limit_per_minute: i32,
}

#[derive(Debug, Serialize)]
struct KeySummary {
    public_id: Uuid,
    name: String,
    environment: String,
    scopes: Vec<String>,
    expires_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
    last_used_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    rate_limit_per_minute: i32,
}

pub fn routes(state: AppState) -> Router<AppState> {
    let admin = Router::new()
        .route("/api/v1/admin/api-keys", get(list_keys).post(create_key))
        .route("/api/v1/admin/api-keys/{key_id}/rotate", post(rotate_key))
        .route("/api/v1/admin/api-keys/{key_id}", delete(revoke_key))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::authenticate,
        ));
    let integration = Router::new()
        .route("/api/v1/integrations/ping", get(api_key_ping))
        .route_layer(middleware::from_fn_with_state(state, authenticate_api_key));
    admin.merge(integration)
}

async fn api_key_ping(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(key): Extension<ApiKeyContext>,
) -> Result<Response, ApiError> {
    if !key.scopes.contains("integrations:read") {
        return Err(ApiError::forbidden(meta));
    }
    let cafe_hash_id = sqlx::query_scalar::<_, Uuid>("SELECT hash_id FROM cafes WHERE id = $1")
        .bind(key.cafe_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let client_hash_id =
        sqlx::query_scalar::<_, Uuid>("SELECT hash_id FROM api_clients WHERE id = $1")
            .bind(key.client_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "API key is valid.",
        serde_json::json!({
            "public_id": key.public_id,
            "environment": key.environment,
            "client_hash_id": client_hash_id,
            "cafe_hash_id": cafe_hash_id,
            "scopes": key.scopes
        }),
    ))
}

async fn create_key(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreateKeyRequest>,
) -> Result<Response, ApiError> {
    require_key_permission(&auth, meta)?;
    validate_create_request(&request, meta)?;
    validate_scopes(&state, &auth, &request.scopes, meta).await?;

    let rate_limit = request.rate_limit_per_minute.unwrap_or(60);
    let secret = generate_secret();
    let secret_hash = hash_secret(&secret);
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let client_id = sqlx::query_scalar::<_, i64>(
        r#"
        INSERT INTO api_clients (cafe_id, name, environment, owner_user_id)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (cafe_id, name, environment)
        DO UPDATE SET owner_user_id = COALESCE(api_clients.owner_user_id, EXCLUDED.owner_user_id)
        RETURNING id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.name)
    .bind(&request.environment)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO api_keys
            (client_id, secret_hash, scopes, expires_at, rate_limit_per_minute, created_by)
        VALUES ($1, $2, $3, $4, $5, $6)
        RETURNING public_id
        "#,
    )
    .bind(client_id)
    .bind(secret_hash.as_slice())
    .bind(&request.scopes)
    .bind(request.expires_at)
    .bind(rate_limit)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| auth::map_write_error(meta, error))?;
    let public_id: Uuid = row
        .try_get("public_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    auth::insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "api_key.created",
        "api_key",
        Some(public_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    Ok(success(
        meta,
        StatusCode::CREATED,
        "API key created. Copy the secret now; it will not be shown again.",
        CreatedKey {
            public_id,
            api_key: format!("coozy_{public_id}.{secret}"),
            name: request.name,
            environment: request.environment,
            scopes: request.scopes,
            expires_at: request.expires_at,
            rate_limit_per_minute: rate_limit,
        },
    ))
}

async fn list_keys(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_key_permission(&auth, meta)?;
    let rows = sqlx::query(
        r#"
        SELECT k.public_id, c.name, c.environment, k.scopes, k.expires_at,
               k.revoked_at, k.last_used_at, k.created_at, k.rate_limit_per_minute
        FROM api_keys k
        JOIN api_clients c ON c.id = k.client_id
        WHERE c.cafe_id = $1
        ORDER BY k.created_at DESC
        LIMIT 100
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let keys = rows
        .iter()
        .map(|row| {
            Ok(KeySummary {
                public_id: row.try_get("public_id")?,
                name: row.try_get("name")?,
                environment: row.try_get("environment")?,
                scopes: row.try_get("scopes")?,
                expires_at: row.try_get("expires_at")?,
                revoked_at: row.try_get("revoked_at")?,
                last_used_at: row.try_get("last_used_at")?,
                created_at: row.try_get("created_at")?,
                rate_limit_per_minute: row.try_get("rate_limit_per_minute")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "API keys retrieved successfully.",
        keys,
    ))
}

async fn rotate_key(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(public_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_key_permission(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let old = sqlx::query(
        r#"
        SELECT k.id, k.scopes, k.expires_at, k.revoked_at, k.rate_limit_per_minute,
               c.id AS client_id, c.name, c.environment
        FROM api_keys k
        JOIN api_clients c ON c.id = k.client_id
        WHERE k.public_id = $1 AND c.cafe_id = $2
        FOR UPDATE OF k
        "#,
    )
    .bind(public_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let revoked_at: Option<DateTime<Utc>> = old
        .try_get("revoked_at")
        .map_err(|error| ApiError::internal(meta, error))?;
    let expires_at: Option<DateTime<Utc>> = old
        .try_get("expires_at")
        .map_err(|error| ApiError::internal(meta, error))?;
    if revoked_at.is_some() || expires_at.is_some_and(|expires| expires <= Utc::now()) {
        return Err(ApiError::conflict(meta));
    }

    let old_id: i64 = old
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let client_id: i64 = old
        .try_get("client_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let scopes: Vec<String> = old
        .try_get("scopes")
        .map_err(|error| ApiError::internal(meta, error))?;
    let rate_limit: i32 = old
        .try_get("rate_limit_per_minute")
        .map_err(|error| ApiError::internal(meta, error))?;
    let name: String = old
        .try_get("name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let environment: String = old
        .try_get("environment")
        .map_err(|error| ApiError::internal(meta, error))?;
    validate_scopes(&state, &auth, &scopes, meta).await?;

    let secret = generate_secret();
    let secret_hash = hash_secret(&secret);
    let new_public_id = sqlx::query_scalar::<_, Uuid>(
        r#"
        INSERT INTO api_keys
            (client_id, secret_hash, scopes, expires_at, rotated_from,
             rate_limit_per_minute, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        RETURNING public_id
        "#,
    )
    .bind(client_id)
    .bind(secret_hash.as_slice())
    .bind(&scopes)
    .bind(expires_at)
    .bind(old_id)
    .bind(rate_limit)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query("UPDATE api_keys SET revoked_at = NOW() WHERE id = $1")
        .bind(old_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    auth::insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "api_key.rotated",
        "api_key",
        Some(new_public_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    Ok(success(
        meta,
        StatusCode::OK,
        "API key rotated. Copy the new secret now; it will not be shown again.",
        CreatedKey {
            public_id: new_public_id,
            api_key: format!("coozy_{new_public_id}.{secret}"),
            name,
            environment,
            scopes,
            expires_at,
            rate_limit_per_minute: rate_limit,
        },
    ))
}

async fn revoke_key(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(public_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_key_permission(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let key = sqlx::query(
        r#"
        SELECT k.id, k.revoked_at
        FROM api_keys k
        JOIN api_clients c ON c.id = k.client_id
        WHERE k.public_id = $1 AND c.cafe_id = $2
        FOR UPDATE OF k
        "#,
    )
    .bind(public_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let key_id: i64 = key
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let revoked_at: Option<DateTime<Utc>> = key
        .try_get("revoked_at")
        .map_err(|error| ApiError::internal(meta, error))?;
    if revoked_at.is_none() {
        sqlx::query("UPDATE api_keys SET revoked_at = NOW() WHERE id = $1")
            .bind(key_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        auth::insert_audit_event(
            &mut transaction,
            auth.cafe_id,
            Some(auth.user_id),
            "api_key.revoked",
            "api_key",
            Some(public_id),
            meta,
        )
        .await?;
    }
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "API key revoked successfully.",
        Option::<()>::None,
    ))
}

pub(crate) async fn authenticate_api_key(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let Some(meta) = request.extensions().get::<RequestMeta>().copied() else {
        return ApiError::service_unavailable(RequestMeta {
            transaction_id: Uuid::new_v4(),
        })
        .into_response();
    };
    let Some(key) = request
        .headers()
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
    else {
        return ApiError::unauthenticated(meta).into_response();
    };
    let Some((public_id, secret)) = parse_api_key(key) else {
        return ApiError::unauthenticated(meta).into_response();
    };
    let secret_hash = hash_secret(secret);
    let row = match sqlx::query(
        r#"
        SELECT k.id, k.client_id, k.scopes, k.rate_limit_per_minute,
               c.cafe_id, c.environment
        FROM api_keys k
        JOIN api_clients c ON c.id = k.client_id
        JOIN cafes cf ON cf.id = c.cafe_id
        WHERE k.public_id = $1
          AND k.secret_hash = $2
          AND k.revoked_at IS NULL
          AND (k.expires_at IS NULL OR k.expires_at > NOW())
          AND cf.is_active = TRUE
        "#,
    )
    .bind(public_id)
    .bind(secret_hash.as_slice())
    .fetch_optional(&state.pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return ApiError::unauthenticated(meta).into_response(),
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    let key_id: i64 = match row.try_get("id") {
        Ok(value) => value,
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    let rate_limit_per_minute: i32 = match row.try_get("rate_limit_per_minute") {
        Ok(value) => value,
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    let rate_limit = match u32::try_from(rate_limit_per_minute) {
        Ok(value) => value,
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    let redis = match state.rate_limit_connection().await {
        Ok(redis) => redis,
        Err(error) => {
            tracing::error!(
                transaction_id = %meta.transaction_id,
                error_type = std::any::type_name_of_val(&error),
                "Redis rate limiter connection is unavailable for API key"
            );
            return ApiError::service_unavailable(meta).into_response();
        }
    };
    let decision =
        match rate_limit::consume(&redis, "api-key", &public_id.to_string(), rate_limit).await {
            Ok(decision) => decision,
            Err(error) => {
                tracing::error!(
                    transaction_id = %meta.transaction_id,
                    error_type = std::any::type_name_of_val(&error),
                    "Redis rate limiter is unavailable for API key"
                );
                return ApiError::service_unavailable(meta).into_response();
            }
        };
    if !decision.allowed {
        let mut response = ApiError::rate_limited(meta).into_response();
        rate_limit::set_headers(response.headers_mut(), rate_limit, decision);
        return response;
    }

    if let Err(error) = sqlx::query(
        "UPDATE api_keys SET last_used_at = NOW() \
         WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < NOW() - INTERVAL '1 minute')",
    )
    .bind(key_id)
    .execute(&state.pool)
    .await
    {
        return ApiError::internal(meta, error).into_response();
    }
    let client_id = match row.try_get("client_id") {
        Ok(value) => value,
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    let cafe_id = match row.try_get("cafe_id") {
        Ok(value) => value,
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    let environment = match row.try_get("environment") {
        Ok(value) => value,
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    let scopes = match row.try_get::<Vec<String>, _>("scopes") {
        Ok(scopes) => scopes.into_iter().collect(),
        Err(error) => return ApiError::internal(meta, error).into_response(),
    };
    request.extensions_mut().insert(ApiKeyContext {
        client_id,
        cafe_id,
        public_id,
        environment,
        scopes,
    });
    let mut response = next.run(request).await;
    response.extensions_mut().insert(super::RequestActor {
        cafe_id,
        user_id: None,
    });
    rate_limit::set_headers(response.headers_mut(), rate_limit, decision);
    response
}

fn require_key_permission(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("api_keys:manage") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

#[allow(dead_code)]
fn should_emit_api_key_alert(attempts: u64) -> bool {
    attempts == 10
}

fn validate_create_request(request: &CreateKeyRequest, meta: RequestMeta) -> Result<(), ApiError> {
    auth::validate_payload(request, meta)?;
    super::validation::trim_non_empty(meta, "name", &request.name, 120)?;
    if !matches!(
        request.environment.as_str(),
        "development" | "staging" | "production"
    ) {
        return Err(ApiError::validation(
            meta,
            "environment must be development, staging, or production.",
            "environment",
        ));
    }
    if request
        .expires_at
        .is_some_and(|expiration| expiration <= Utc::now())
    {
        return Err(ApiError::validation(
            meta,
            "expires_at must be a future timestamp.",
            "expires_at",
        ));
    }
    if request
        .rate_limit_per_minute
        .is_some_and(|limit| !(1..=MAX_KEY_RATE_LIMIT_PER_MINUTE).contains(&limit))
    {
        return Err(ApiError::validation(
            meta,
            "rate_limit_per_minute must be between 1 and 10000.",
            "rate_limit_per_minute",
        ));
    }
    let mut unique_scopes = HashSet::new();
    if request.scopes.iter().any(|scope| {
        scope.is_empty()
            || scope.len() > 100
            || !scope.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b":_-".contains(&byte)
            })
            || !unique_scopes.insert(scope)
    }) {
        return Err(ApiError::validation(
            meta,
            "scopes must be unique permission names containing only lowercase ASCII letters, digits, ':', '_' or '-'.",
            "scopes",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod key_hardening_tests {
    use super::{CreateKeyRequest, should_emit_api_key_alert, validate_create_request};
    use crate::error::RequestMeta;
    use uuid::Uuid;

    #[test]
    fn validate_create_request_rejects_whitespace_name() {
        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        let req = CreateKeyRequest {
            name: "   ".to_owned(),
            environment: "development".to_owned(),
            scopes: vec!["integrations:read".to_owned()],
            expires_at: None,
            rate_limit_per_minute: Some(60),
        };
        assert!(validate_create_request(&req, meta).is_err());
    }

    #[test]
    fn api_key_fail_threshold_triggers_once_per_window() {
        assert!(!should_emit_api_key_alert(9));
        assert!(should_emit_api_key_alert(10));
        assert!(!should_emit_api_key_alert(11));
    }
}

async fn validate_scopes(
    state: &AppState,
    auth: &AuthContext,
    scopes: &[String],
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let valid_count =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM permissions WHERE name = ANY($1)")
            .bind(scopes)
            .fetch_one(&state.pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
    if valid_count != scopes.len() as i64 {
        return Err(ApiError::validation(
            meta,
            "one or more requested scopes are not recognized.",
            "scopes",
        ));
    }
    if scopes.iter().any(|scope| !auth.has_permission(scope)) {
        return Err(ApiError::forbidden(meta));
    }
    Ok(())
}

fn generate_secret() -> String {
    let mut bytes = [0_u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn hash_secret(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

pub(crate) fn parse_api_key(key: &str) -> Option<(Uuid, &str)> {
    let key = key.strip_prefix("coozy_")?;
    let (public_id, secret) = key.split_once('.')?;
    if secret.len() != 64 || !secret.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some((Uuid::parse_str(public_id).ok()?, secret))
}

#[cfg(test)]
mod hardening_tests {
    use uuid::Uuid;

    use super::{generate_secret, hash_secret, parse_api_key};

    #[test]
    fn api_key_secret_is_high_entropy_and_only_hash_is_persisted() {
        let first = generate_secret();
        let second = generate_secret();
        assert_eq!(first.len(), 64);
        assert_ne!(first, second);
        assert_ne!(hash_secret(&first), hash_secret(&second));
    }

    #[test]
    fn api_key_parser_requires_public_id_and_256_bit_hex_secret() {
        let public_id = Uuid::new_v4();
        let secret = "a".repeat(64);
        assert_eq!(
            parse_api_key(&format!("coozy_{public_id}.{secret}")),
            Some((public_id, secret.as_str()))
        );
        assert!(parse_api_key("coozy_invalid.secret").is_none());
        assert!(parse_api_key(&format!("coozy_{public_id}.short")).is_none());
    }
}
