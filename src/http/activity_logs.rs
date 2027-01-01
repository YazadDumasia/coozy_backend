use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{delete, get, post},
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use super::{
    AppState,
    auth::{
        AuditEvent, AuthContext, authenticate, insert_audit_event, insert_audit_event_with_metadata,
    },
    success,
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ViewerVisibility {
    All,
    BelowOwner,
}

pub(super) fn caller_visibility(
    auth: &AuthContext,
    meta: RequestMeta,
) -> Result<ViewerVisibility, ApiError> {
    if auth.has_role("owner") || auth.has_role("superuser") || auth.has_role("admin") {
        return Ok(ViewerVisibility::All);
    }
    if auth.has_role("manager")
        || auth.has_permission("users:manage")
        || auth.has_permission("activity:read")
    {
        return Ok(ViewerVisibility::BelowOwner);
    }
    Err(ApiError::forbidden(meta))
}

pub(super) fn can_delete_activity_logs(auth: &AuthContext) -> bool {
    auth.has_role("owner") || auth.has_role("superuser") || auth.has_permission("activity:delete")
}

pub(super) fn require_owner_or_superuser(
    auth: &AuthContext,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if can_delete_activity_logs(auth) {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

pub(super) fn normalize_operation_type(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "create" => Some("create"),
        "update" | "edit" => Some("update"),
        "delete" => Some("delete"),
        "void_refund" | "void" | "refund" => Some("void_refund"),
        "rbac" => Some("rbac"),
        "auth" => Some("auth"),
        _ => None,
    }
}

pub(super) fn redact_before_after_value(value: Value) -> Value {
    const SENSITIVE_SUBSTRINGS: &[&str] = &[
        "password",
        "token",
        "secret",
        "api_key",
        "apikey",
        "pin",
        "recovery_code",
        "private_key",
    ];
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|entry| {
                    if let Value::Object(mut obj) = entry {
                        let field_name = obj
                            .get("field")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if SENSITIVE_SUBSTRINGS
                            .iter()
                            .any(|needle| field_name.contains(needle))
                        {
                            obj.insert("before".to_owned(), Value::String("[REDACTED]".to_owned()));
                            obj.insert("after".to_owned(), Value::String("[REDACTED]".to_owned()));
                        }
                        Value::Object(obj)
                    } else {
                        entry
                    }
                })
                .collect(),
        ),
        _ => Value::Array(Vec::new()),
    }
}

pub(super) struct NewServerActivity<'a> {
    pub(super) cafe_id: i64,
    pub(super) actor_user_id: Option<i64>,
    pub(super) actor_user_hash_id: Option<Uuid>,
    pub(super) actor_username: &'a str,
    pub(super) actor_display_name: &'a str,
    pub(super) actor_role_name: &'a str,
    pub(super) actor_tier: i16,
    pub(super) target_user_id: Option<i64>,
    pub(super) target_user_hash_id: Option<Uuid>,
    pub(super) target_username: Option<&'a str>,
    pub(super) target_tier: Option<i16>,
    pub(super) operation_type: &'a str,
    pub(super) module: &'a str,
    pub(super) entity_type: &'a str,
    pub(super) entity_id: Option<&'a str>,
    pub(super) title: &'a str,
    pub(super) summary: &'a str,
    pub(super) before_after: Value,
}

pub(super) async fn record_activity_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    activity: NewServerActivity<'_>,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let now = Utc::now();
    let day_key = now.date_naive();
    let created_at_ms = now.timestamp_millis();
    let safe_diff = redact_before_after_value(activity.before_after);
    sqlx::query(
        r#"
        INSERT INTO user_activity_logs (
            cafe_id, actor_user_id, actor_user_hash_id, actor_username,
            actor_display_name, actor_role_name, actor_tier,
            target_user_id, target_user_hash_id, target_username, target_tier,
            operation_type, module, entity_type, entity_id,
            title, summary, before_after, day_key, created_at_ms, created_at, updated_at
        )
        VALUES (
            $1, $2, $3, $4,
            $5, $6, $7,
            $8, $9, $10, $11,
            $12, $13, $14, $15,
            $16, $17, $18, $19, $20, $21, $21
        )
        "#,
    )
    .bind(activity.cafe_id)
    .bind(activity.actor_user_id)
    .bind(activity.actor_user_hash_id)
    .bind(activity.actor_username)
    .bind(activity.actor_display_name)
    .bind(activity.actor_role_name)
    .bind(activity.actor_tier.clamp(1, 3))
    .bind(activity.target_user_id)
    .bind(activity.target_user_hash_id)
    .bind(activity.target_username)
    .bind(activity.target_tier.map(|t| t.clamp(1, 3)))
    .bind(normalize_operation_type(activity.operation_type).unwrap_or("update"))
    .bind(activity.module)
    .bind(activity.entity_type)
    .bind(activity.entity_id)
    .bind(activity.title)
    .bind(activity.summary)
    .bind(safe_diff)
    .bind(day_key)
    .bind(created_at_ms)
    .bind(now)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(())
}

fn role_tier_for_name(role_name: &str) -> i16 {
    match role_name.trim().to_ascii_lowercase().as_str() {
        "superuser" | "owner" | "admin" => 1,
        "manager" | "supervisor" => 2,
        "waiter" | "cashier" | "chef" | "staff" | "unknown" | "" => 3,
        _ => 2,
    }
}

fn classify_audit_event(event_type: &str, resource_type: &str) -> (&'static str, &'static str) {
    let ev = event_type.trim().to_ascii_lowercase();
    let res = resource_type.trim().to_ascii_lowercase();

    let module = if ev.starts_with("auth.")
        || res.contains("session")
        || res.contains("password")
        || res.contains("mfa")
    {
        "auth"
    } else if res.contains("user")
        || res.contains("role")
        || res.contains("permission")
        || ev.contains("rbac")
    {
        "rbac"
    } else if ev.contains("void") || ev.contains("refund") || res.contains("void_refund") {
        "void_refund"
    } else if res.contains("invoice") {
        "invoices"
    } else if res.contains("checkout") || res.contains("payment") {
        "checkout"
    } else if res.contains("order") || res.contains("kitchen") {
        "orders"
    } else if res.contains("inventory") || res.contains("stock") {
        "inventory"
    } else if res.contains("purchase") {
        "purchase"
    } else if res.contains("waste") || res.contains("shelf") {
        "waste"
    } else if res.contains("menu") || res.contains("category") || res.contains("subcategory") {
        "menu"
    } else if res.contains("combo") {
        "combos"
    } else if res.contains("recipe") {
        "recipes"
    } else if res.contains("table") {
        "tables"
    } else if res.contains("reservation") {
        "reservation"
    } else if res.contains("waitlist") {
        "waitlist"
    } else if res.contains("staff") || res.contains("leave") || res.contains("attendance") {
        "staff"
    } else if res.contains("expenditure") || res.contains("expense") {
        "expenditure"
    } else if res.contains("customer") || res.contains("loyalty") {
        "customer"
    } else {
        "settings"
    };

    let op = if module == "auth" {
        "auth"
    } else if module == "rbac" {
        "rbac"
    } else if ev.contains("void") || ev.contains("refund") {
        "void_refund"
    } else if ev.contains("create")
        || ev.contains("register")
        || ev.contains("add")
        || ev.contains("issue")
    {
        "create"
    } else if ev.contains("delete")
        || ev.contains("remove")
        || ev.contains("revoke")
        || ev.contains("purge")
    {
        "delete"
    } else {
        "update"
    };

    (op, module)
}

fn build_before_after_from_metadata(metadata: &Value) -> Value {
    if let Some(changes) = metadata.get("changes").and_then(Value::as_array) {
        return redact_before_after_value(Value::Array(changes.clone()));
    }
    let Some(obj) = metadata.as_object() else {
        return Value::Array(Vec::new());
    };
    let mut items = Vec::new();
    for (k, v) in obj {
        if items.len() >= 8 {
            break;
        }
        let formatted = match v {
            Value::Null => continue,
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            other => other.to_string(),
        };
        items.push(serde_json::json!({
            "field": k,
            "after": formatted,
        }));
    }
    redact_before_after_value(Value::Array(items))
}

async fn load_user_actor_profile_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    user_id: i64,
    meta: RequestMeta,
) -> Result<Option<(Uuid, String, String, String, i16)>, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT hash_id, username, COALESCE(first_name, '') AS first_name, COALESCE(last_name, '') AS last_name
        FROM user_logins
        WHERE cafe_id = $1 AND id = $2
        LIMIT 1
        "#,
    )
    .bind(cafe_id)
    .bind(user_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let Some(r) = row else {
        return Ok(None);
    };
    let hash_id: Uuid = r
        .try_get("hash_id")
        .map_err(|e| ApiError::internal(meta, e))?;
    let username: String = r
        .try_get("username")
        .map_err(|e| ApiError::internal(meta, e))?;
    let first: String = r
        .try_get("first_name")
        .map_err(|e| ApiError::internal(meta, e))?;
    let last: String = r
        .try_get("last_name")
        .map_err(|e| ApiError::internal(meta, e))?;
    let full = format!("{} {}", first.trim(), last.trim())
        .trim()
        .to_owned();
    let display_name = if full.is_empty() {
        username.clone()
    } else {
        full
    };

    let role_names = sqlx::query_scalar::<_, String>(
        r#"
        SELECT DISTINCT r.name
        FROM roles r
        WHERE r.id IN (
            SELECT ur.role_id FROM user_roles ur WHERE ur.user_id = $1
            UNION
            SELECT u.role_id FROM user_logins u WHERE u.id = $1 AND u.role_id IS NOT NULL
        )
        "#,
    )
    .bind(user_id)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let primary_role = role_names
        .first()
        .cloned()
        .unwrap_or_else(|| "staff".to_owned());
    let min_tier = if role_names.is_empty() {
        3
    } else {
        role_names
            .iter()
            .map(|n| role_tier_for_name(n))
            .min()
            .unwrap_or(3)
    };

    Ok(Some((
        hash_id,
        username,
        display_name,
        primary_role,
        min_tier,
    )))
}

pub(super) async fn mirror_audit_event_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    event: &AuditEvent<'_>,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if should_skip_audit_mirror(event.event_type) {
        return Ok(());
    }

    let (op_type, module) = classify_audit_event(event.event_type, event.resource_type);

    let (actor_hash_id, actor_username, actor_display_name, actor_role_name, actor_tier) =
        if let Some(uid) = event.actor_user_id {
            match load_user_actor_profile_tx(transaction, event.cafe_id, uid, meta).await? {
                Some((h, u, d, r, t)) => (Some(h), u, d, r, t),
                None => (
                    None,
                    "system".to_owned(),
                    "System".to_owned(),
                    "staff".to_owned(),
                    3,
                ),
            }
        } else {
            (
                None,
                "system".to_owned(),
                "System".to_owned(),
                "staff".to_owned(),
                3,
            )
        };

    let mut target_user_id: Option<i64> = None;
    let mut target_user_hash_id: Option<Uuid> = None;
    let mut target_username: Option<String> = None;
    let mut target_tier: Option<i16> = None;

    if (event.resource_type.contains("user") || module == "auth")
        && let Some(target_hash) = event.resource_id
    {
        let found_target_id = sqlx::query_scalar::<_, i64>(
            "SELECT id FROM user_logins WHERE cafe_id = $1 AND hash_id = $2 LIMIT 1",
        )
        .bind(event.cafe_id)
        .bind(target_hash)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

        if let Some(tid) = found_target_id
            && let Some((h, u, _, _, t)) =
                load_user_actor_profile_tx(transaction, event.cafe_id, tid, meta).await?
        {
            target_user_id = Some(tid);
            target_user_hash_id = Some(h);
            target_username = Some(u);
            target_tier = Some(t);
        }
    }

    let entity_id_str = event.resource_id.map(|id| id.to_string());
    let title = format!("Server: {}", event.event_type.replace(['.', '_'], " "));
    let summary = match (&target_username, &entity_id_str) {
        (Some(tu), _) => format!("{} (@{})", event.event_type, tu),
        (None, Some(eid)) => format!("{} (ref: {})", event.event_type, eid),
        _ => event.event_type.to_owned(),
    };
    let before_after = build_before_after_from_metadata(&event.metadata);

    record_activity_tx(
        transaction,
        NewServerActivity {
            cafe_id: event.cafe_id,
            actor_user_id: event.actor_user_id,
            actor_user_hash_id: actor_hash_id,
            actor_username: &actor_username,
            actor_display_name: &actor_display_name,
            actor_role_name: &actor_role_name,
            actor_tier,
            target_user_id,
            target_user_hash_id,
            target_username: target_username.as_deref(),
            target_tier,
            operation_type: op_type,
            module,
            entity_type: event.resource_type,
            entity_id: entity_id_str.as_deref(),
            title: &title,
            summary: &summary,
            before_after,
        },
        meta,
    )
    .await
}

#[derive(Debug, Deserialize)]
struct ListActivityLogsQuery {
    user_hash_id: Option<Uuid>,
    username: Option<String>,
    direction: Option<String>,
    from_date: Option<NaiveDate>,
    to_date: Option<NaiveDate>,
    op_type: Option<String>,
    module: Option<String>,
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum IngestActivityPayload {
    Batch {
        items: Vec<IngestActivityLogItem>,
        #[serde(alias = "batchSessionId")]
        batch_session_id: Option<String>,
        #[serde(alias = "chunkIndex")]
        chunk_index: Option<i32>,
        #[serde(alias = "totalChunks")]
        total_chunks: Option<i32>,
    },
    Single(Box<IngestActivityLogItem>),
}

#[derive(Debug, Deserialize)]
struct IngestActivityLogItem {
    hash_id: Option<Uuid>,
    actor_user_hash_id: Option<Uuid>,
    actor_username: String,
    actor_display_name: String,
    actor_role_name: String,
    actor_tier: i16,
    target_user_hash_id: Option<Uuid>,
    target_username: Option<String>,
    target_tier: Option<i16>,
    operation_type: String,
    module: String,
    entity_type: String,
    entity_id: Option<String>,
    title: String,
    summary: String,
    before_after: Option<Value>,
    day_key: Option<NaiveDate>,
    created_at_ms: Option<i64>,
    created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
struct PurgeActivityLogsParams {
    before_day_key: Option<NaiveDate>,
    from_day_key: Option<NaiveDate>,
    to_day_key: Option<NaiveDate>,
    confirm_all: Option<bool>,
}

#[derive(Debug, Serialize)]
struct ActivityLogRowDto {
    id: i64,
    hash_id: Uuid,
    actor_user_id: Option<i64>,
    actor_user_hash_id: Option<Uuid>,
    actor_username: String,
    actor_display_name: String,
    actor_role_name: String,
    actor_tier: i16,
    target_user_id: Option<i64>,
    target_user_hash_id: Option<Uuid>,
    target_username: Option<String>,
    target_tier: Option<i16>,
    operation_type: String,
    module: String,
    entity_type: String,
    entity_id: Option<String>,
    title: String,
    summary: String,
    before_after: Value,
    day_key: NaiveDate,
    created_at_ms: i64,
    created_at: DateTime<Utc>,
}

pub(super) fn should_skip_audit_mirror(event_type: &str) -> bool {
    matches!(
        event_type,
        "user_activity_log.deleted" | "user_activity_logs.purged"
    ) || event_type.starts_with("sync.")
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/activity-logs",
            get(list_activity_logs)
                .post(ingest_activity_logs)
                .delete(purge_activity_logs),
        )
        .route(
            "/api/v1/activity-logs/purge",
            post(purge_activity_logs_post),
        )
        .route(
            "/api/v1/activity-logs/{hash_id}",
            delete(delete_activity_log),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

async fn list_activity_logs(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<ListActivityLogsQuery>,
) -> Result<Response, ApiError> {
    let visibility = caller_visibility(&auth, meta)?;
    let include_owner_tier = visibility == ViewerVisibility::All;

    if let (Some(from), Some(to)) = (query.from_date, query.to_date)
        && from > to
    {
        return Err(ApiError::validation(
            meta,
            "from_date must not exceed to_date.",
            "from_date",
        ));
    }

    let direction = query
        .direction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("all");
    if !matches!(direction, "all" | "by_user" | "on_user") {
        return Err(ApiError::validation(
            meta,
            "direction must be one of all, by_user, on_user.",
            "direction",
        ));
    }

    let op_type = match query
        .op_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "all")
    {
        Some(raw) => Some(normalize_operation_type(raw).ok_or_else(|| {
            ApiError::validation(meta, "Unsupported operation type filter.", "op_type")
        })?),
        None => None,
    };

    let module = query
        .module
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "all")
        .map(str::to_owned);
    let username = query
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let search_pattern = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", s.to_ascii_lowercase()));

    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let offset = query.offset.unwrap_or(0).max(0);

    let rows = sqlx::query(
        r#"
        SELECT id, hash_id, actor_user_id, actor_user_hash_id, actor_username,
               actor_display_name, actor_role_name, actor_tier,
               target_user_id, target_user_hash_id, target_username, target_tier,
               operation_type, module, entity_type, entity_id,
               title, summary, before_after, day_key, created_at_ms, created_at
        FROM user_activity_logs
        WHERE cafe_id = $1
          AND ($2::bool OR (actor_tier > 1 AND (target_tier IS NULL OR target_tier > 1)))
          AND (
            ($3::uuid IS NULL AND $4::text IS NULL)
            OR ($5 = 'by_user' AND (($3::uuid IS NOT NULL AND actor_user_hash_id = $3) OR ($4::text IS NOT NULL AND lower(actor_username) = $4)))
            OR ($5 = 'on_user' AND (($3::uuid IS NOT NULL AND target_user_hash_id = $3) OR ($4::text IS NOT NULL AND lower(target_username) = $4)))
            OR ($5 = 'all' AND (
                 ($3::uuid IS NOT NULL AND (actor_user_hash_id = $3 OR target_user_hash_id = $3))
                 OR ($4::text IS NOT NULL AND (lower(actor_username) = $4 OR lower(target_username) = $4))
               ))
          )
          AND ($6::date IS NULL OR day_key >= $6)
          AND ($7::date IS NULL OR day_key <= $7)
          AND ($8::text IS NULL OR operation_type = $8)
          AND ($9::text IS NULL OR module = $9)
          AND ($10::text IS NULL OR (
               lower(title) LIKE $10
               OR lower(summary) LIKE $10
               OR lower(actor_username) LIKE $10
               OR lower(actor_display_name) LIKE $10
               OR lower(COALESCE(target_username, '')) LIKE $10
               OR lower(COALESCE(entity_type, '')) LIKE $10
               OR lower(COALESCE(entity_id, '')) LIKE $10
          ))
        ORDER BY created_at_ms DESC, id DESC
        LIMIT $11 OFFSET $12
        "#,
    )
    .bind(auth.cafe_id)
    .bind(include_owner_tier)
    .bind(query.user_hash_id)
    .bind(username.as_deref())
    .bind(direction)
    .bind(query.from_date)
    .bind(query.to_date)
    .bind(op_type)
    .bind(module.as_deref())
    .bind(search_pattern.as_deref())
    .bind(limit + 1)
    .bind(offset)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let has_more = (rows.len() as i64) > limit;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize));
    for row in rows.into_iter().take(limit as usize) {
        items.push(ActivityLogRowDto {
            id: row.try_get("id").map_err(|e| ApiError::internal(meta, e))?,
            hash_id: row
                .try_get("hash_id")
                .map_err(|e| ApiError::internal(meta, e))?,
            actor_user_id: row
                .try_get("actor_user_id")
                .map_err(|e| ApiError::internal(meta, e))?,
            actor_user_hash_id: row
                .try_get("actor_user_hash_id")
                .map_err(|e| ApiError::internal(meta, e))?,
            actor_username: row
                .try_get("actor_username")
                .map_err(|e| ApiError::internal(meta, e))?,
            actor_display_name: row
                .try_get("actor_display_name")
                .map_err(|e| ApiError::internal(meta, e))?,
            actor_role_name: row
                .try_get("actor_role_name")
                .map_err(|e| ApiError::internal(meta, e))?,
            actor_tier: row
                .try_get("actor_tier")
                .map_err(|e| ApiError::internal(meta, e))?,
            target_user_id: row
                .try_get("target_user_id")
                .map_err(|e| ApiError::internal(meta, e))?,
            target_user_hash_id: row
                .try_get("target_user_hash_id")
                .map_err(|e| ApiError::internal(meta, e))?,
            target_username: row
                .try_get("target_username")
                .map_err(|e| ApiError::internal(meta, e))?,
            target_tier: row
                .try_get("target_tier")
                .map_err(|e| ApiError::internal(meta, e))?,
            operation_type: row
                .try_get("operation_type")
                .map_err(|e| ApiError::internal(meta, e))?,
            module: row
                .try_get("module")
                .map_err(|e| ApiError::internal(meta, e))?,
            entity_type: row
                .try_get("entity_type")
                .map_err(|e| ApiError::internal(meta, e))?,
            entity_id: row
                .try_get("entity_id")
                .map_err(|e| ApiError::internal(meta, e))?,
            title: row
                .try_get("title")
                .map_err(|e| ApiError::internal(meta, e))?,
            summary: row
                .try_get("summary")
                .map_err(|e| ApiError::internal(meta, e))?,
            before_after: row
                .try_get("before_after")
                .map_err(|e| ApiError::internal(meta, e))?,
            day_key: row
                .try_get("day_key")
                .map_err(|e| ApiError::internal(meta, e))?,
            created_at_ms: row
                .try_get("created_at_ms")
                .map_err(|e| ApiError::internal(meta, e))?,
            created_at: row
                .try_get("created_at")
                .map_err(|e| ApiError::internal(meta, e))?,
        });
    }

    let kpi_row = sqlx::query(
        r#"
        SELECT
            COUNT(*)::bigint AS total_count,
            COALESCE(SUM(CASE WHEN operation_type IN ('update', 'rbac') THEN 1 ELSE 0 END), 0)::bigint AS edit_count,
            COALESCE(SUM(CASE WHEN operation_type IN ('delete', 'void_refund') THEN 1 ELSE 0 END), 0)::bigint AS critical_count,
            MAX(created_at_ms) AS latest_created_at_ms
        FROM user_activity_logs
        WHERE cafe_id = $1
          AND ($2::bool OR (actor_tier > 1 AND (target_tier IS NULL OR target_tier > 1)))
          AND (
            ($3::uuid IS NULL AND $4::text IS NULL)
            OR ($5 = 'by_user' AND (($3::uuid IS NOT NULL AND actor_user_hash_id = $3) OR ($4::text IS NOT NULL AND lower(actor_username) = $4)))
            OR ($5 = 'on_user' AND (($3::uuid IS NOT NULL AND target_user_hash_id = $3) OR ($4::text IS NOT NULL AND lower(target_username) = $4)))
            OR ($5 = 'all' AND (
                 ($3::uuid IS NOT NULL AND (actor_user_hash_id = $3 OR target_user_hash_id = $3))
                 OR ($4::text IS NOT NULL AND (lower(actor_username) = $4 OR lower(target_username) = $4))
               ))
          )
          AND ($6::date IS NULL OR day_key >= $6)
          AND ($7::date IS NULL OR day_key <= $7)
          AND ($8::text IS NULL OR operation_type = $8)
          AND ($9::text IS NULL OR module = $9)
          AND ($10::text IS NULL OR (
               lower(title) LIKE $10
               OR lower(summary) LIKE $10
               OR lower(actor_username) LIKE $10
               OR lower(actor_display_name) LIKE $10
               OR lower(COALESCE(target_username, '')) LIKE $10
               OR lower(COALESCE(entity_type, '')) LIKE $10
               OR lower(COALESCE(entity_id, '')) LIKE $10
          ))
        "#,
    )
    .bind(auth.cafe_id)
    .bind(include_owner_tier)
    .bind(query.user_hash_id)
    .bind(username.as_deref())
    .bind(direction)
    .bind(query.from_date)
    .bind(query.to_date)
    .bind(op_type)
    .bind(module.as_deref())
    .bind(search_pattern.as_deref())
    .fetch_one(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let total_count: i64 = kpi_row
        .try_get("total_count")
        .map_err(|e| ApiError::internal(meta, e))?;
    let edit_count: i64 = kpi_row
        .try_get("edit_count")
        .map_err(|e| ApiError::internal(meta, e))?;
    let critical_count: i64 = kpi_row
        .try_get("critical_count")
        .map_err(|e| ApiError::internal(meta, e))?;
    let latest_created_at_ms: Option<i64> = kpi_row
        .try_get("latest_created_at_ms")
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(success(
        meta,
        StatusCode::OK,
        "Activity logs retrieved successfully.",
        serde_json::json!({
            "items": items,
            "has_more": has_more,
            "limit": limit,
            "offset": offset,
            "summary": {
                "total_count": total_count,
                "edit_count": edit_count,
                "critical_count": critical_count,
                "latest_created_at_ms": latest_created_at_ms,
            },
            "can_delete": can_delete_activity_logs(&auth),
            "include_owner_tier": include_owner_tier,
        }),
    ))
}

async fn ingest_activity_logs(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(payload): Json<IngestActivityPayload>,
) -> Result<Response, ApiError> {
    let (items, batch_session_id, chunk_index, total_chunks) = match payload {
        IngestActivityPayload::Batch {
            items,
            batch_session_id,
            chunk_index,
            total_chunks,
        } => (items, batch_session_id, chunk_index, total_chunks),
        IngestActivityPayload::Single(item) => (vec![*item], None, None, None),
    };
    if items.is_empty() || items.len() > 200 {
        return Err(ApiError::validation(
            meta,
            "items must contain between 1 and 200 entries.",
            "items",
        ));
    }
    if let (Some(chunk), Some(total)) = (chunk_index, total_chunks)
        && (total < 1 || chunk < 1 || chunk > total)
    {
        return Err(ApiError::validation(
            meta,
            "chunk_index must be between 1 and total_chunks.",
            "chunk_index",
        ));
    }

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let mut inserted_hashes = Vec::with_capacity(items.len());
    for item in items {
        let hash_id = upsert_client_activity_tx(&mut transaction, auth.cafe_id, item, meta).await?;
        inserted_hashes.push(hash_id);
    }
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    Ok(success(
        meta,
        StatusCode::CREATED,
        "Activity logs recorded successfully.",
        serde_json::json!({
            "recorded_count": inserted_hashes.len(),
            "hash_ids": inserted_hashes,
            "batch_session_id": batch_session_id,
            "chunk_index": chunk_index,
            "total_chunks": total_chunks,
        }),
    ))
}

pub(super) async fn upsert_sync_activity_log_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    hash_id: Option<Uuid>,
    payload: &Value,
    meta: RequestMeta,
) -> Result<Uuid, ApiError> {
    let item = IngestActivityLogItem {
        hash_id: hash_id.or_else(|| {
            payload
                .get("hashId")
                .or_else(|| payload.get("hash_id"))
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<Uuid>().ok())
        }),
        actor_user_hash_id: payload
            .get("actorUserHashId")
            .or_else(|| payload.get("actor_user_hash_id"))
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<Uuid>().ok()),
        actor_username: payload
            .get("actorUsername")
            .or_else(|| payload.get("actor_username"))
            .and_then(Value::as_str)
            .unwrap_or("system")
            .to_owned(),
        actor_display_name: payload
            .get("actorDisplayName")
            .or_else(|| payload.get("actor_display_name"))
            .and_then(Value::as_str)
            .unwrap_or("System")
            .to_owned(),
        actor_role_name: payload
            .get("actorRoleName")
            .or_else(|| payload.get("actor_role_name"))
            .and_then(Value::as_str)
            .unwrap_or("staff")
            .to_owned(),
        actor_tier: payload
            .get("actorTier")
            .or_else(|| payload.get("actor_tier"))
            .and_then(Value::as_i64)
            .and_then(|v| i16::try_from(v).ok())
            .unwrap_or(3),
        target_user_hash_id: payload
            .get("targetUserHashId")
            .or_else(|| payload.get("target_user_hash_id"))
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<Uuid>().ok()),
        target_username: payload
            .get("targetUsername")
            .or_else(|| payload.get("target_username"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        target_tier: payload
            .get("targetTier")
            .or_else(|| payload.get("target_tier"))
            .and_then(Value::as_i64)
            .and_then(|v| i16::try_from(v).ok()),
        operation_type: payload
            .get("operationType")
            .or_else(|| payload.get("operation_type"))
            .and_then(Value::as_str)
            .unwrap_or("update")
            .to_owned(),
        module: payload
            .get("module")
            .and_then(Value::as_str)
            .unwrap_or("general")
            .to_owned(),
        entity_type: payload
            .get("entityType")
            .or_else(|| payload.get("entity_type"))
            .and_then(Value::as_str)
            .unwrap_or("record")
            .to_owned(),
        entity_id: payload
            .get("entityId")
            .or_else(|| payload.get("entity_id"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        title: payload
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Operation performed")
            .to_owned(),
        summary: payload
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        before_after: payload
            .get("beforeAfter")
            .or_else(|| payload.get("before_after"))
            .cloned(),
        day_key: payload
            .get("dayKey")
            .or_else(|| payload.get("day_key"))
            .and_then(Value::as_str)
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()),
        created_at_ms: payload
            .get("createdAtMs")
            .or_else(|| payload.get("created_at_ms"))
            .and_then(Value::as_i64),
        created_at: payload
            .get("createdAt")
            .or_else(|| payload.get("created_at"))
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc)),
    };
    upsert_client_activity_tx(transaction, cafe_id, item, meta).await
}

async fn upsert_client_activity_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    item: IngestActivityLogItem,
    meta: RequestMeta,
) -> Result<Uuid, ApiError> {
    let op_type = normalize_operation_type(&item.operation_type).ok_or_else(|| {
        ApiError::validation(meta, "Invalid operation_type value.", "operation_type")
    })?;
    let actor_username = item.actor_username.trim();
    let actor_display_name = item.actor_display_name.trim();
    let actor_role_name = item.actor_role_name.trim();
    let module = item.module.trim();
    let entity_type = item.entity_type.trim();
    let title = item.title.trim();
    if actor_username.is_empty()
        || actor_display_name.is_empty()
        || actor_role_name.is_empty()
        || module.is_empty()
        || entity_type.is_empty()
        || title.is_empty()
    {
        return Err(ApiError::validation(
            meta,
            "actor_username, actor_display_name, actor_role_name, module, entity_type, and title are required.",
            "items",
        ));
    }

    let actor_user_id = resolve_user_id_tx(
        transaction,
        cafe_id,
        item.actor_user_hash_id,
        Some(actor_username),
        meta,
    )
    .await?;
    let target_user_id = resolve_user_id_tx(
        transaction,
        cafe_id,
        item.target_user_hash_id,
        item.target_username.as_deref(),
        meta,
    )
    .await?;

    let hash_id = item.hash_id.unwrap_or_else(Uuid::new_v4);
    let created_at = item.created_at.unwrap_or_else(Utc::now);
    let created_at_ms = item
        .created_at_ms
        .unwrap_or_else(|| created_at.timestamp_millis());
    let day_key = item.day_key.unwrap_or_else(|| created_at.date_naive());
    let safe_diff = redact_before_after_value(item.before_after.unwrap_or(Value::Array(vec![])));

    sqlx::query(
        r#"
        INSERT INTO user_activity_logs (
            hash_id, cafe_id, actor_user_id, actor_user_hash_id, actor_username,
            actor_display_name, actor_role_name, actor_tier,
            target_user_id, target_user_hash_id, target_username, target_tier,
            operation_type, module, entity_type, entity_id,
            title, summary, before_after, day_key, created_at_ms, created_at, updated_at
        )
        VALUES (
            $1, $2, $3, $4, $5,
            $6, $7, $8,
            $9, $10, $11, $12,
            $13, $14, $15, $16,
            $17, $18, $19, $20, $21, $22, NOW()
        )
        ON CONFLICT (hash_id) DO NOTHING
        "#,
    )
    .bind(hash_id)
    .bind(cafe_id)
    .bind(actor_user_id)
    .bind(item.actor_user_hash_id)
    .bind(actor_username)
    .bind(actor_display_name)
    .bind(actor_role_name)
    .bind(item.actor_tier.clamp(1, 3))
    .bind(target_user_id)
    .bind(item.target_user_hash_id)
    .bind(item.target_username.as_deref().map(str::trim))
    .bind(item.target_tier.map(|t| t.clamp(1, 3)))
    .bind(op_type)
    .bind(module)
    .bind(entity_type)
    .bind(item.entity_id.as_deref().map(str::trim))
    .bind(title)
    .bind(item.summary.trim())
    .bind(safe_diff)
    .bind(day_key)
    .bind(created_at_ms)
    .bind(created_at)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    Ok(hash_id)
}

async fn resolve_user_id_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    user_hash_id: Option<Uuid>,
    username: Option<&str>,
    meta: RequestMeta,
) -> Result<Option<i64>, ApiError> {
    if let Some(hash_id) = user_hash_id {
        let found = sqlx::query_scalar::<_, i64>(
            "SELECT id FROM user_logins WHERE cafe_id = $1 AND hash_id = $2 LIMIT 1",
        )
        .bind(cafe_id)
        .bind(hash_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        if found.is_some() {
            return Ok(found);
        }
    }
    if let Some(raw_username) = username.map(str::trim).filter(|s| !s.is_empty()) {
        let found = sqlx::query_scalar::<_, i64>(
            "SELECT id FROM user_logins WHERE cafe_id = $1 AND (lower(username) = lower($2) OR lower(email) = lower($2)) LIMIT 1",
        )
        .bind(cafe_id)
        .bind(raw_username)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        return Ok(found);
    }
    Ok(None)
}

async fn delete_activity_log_core_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    auth: &AuthContext,
    hash_id: Uuid,
    meta: RequestMeta,
) -> Result<Option<Uuid>, ApiError> {
    require_owner_or_superuser(auth, meta)?;
    let deleted = sqlx::query_scalar::<_, Uuid>(
        "DELETE FROM user_activity_logs WHERE cafe_id = $1 AND hash_id = $2 RETURNING hash_id",
    )
    .bind(cafe_id)
    .bind(hash_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let tombstone_id = deleted.unwrap_or(hash_id);
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, 'user_activity_logs', $2) \
         ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(cafe_id)
    .bind(tombstone_id)
    .execute(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    Ok(deleted)
}

pub(super) async fn delete_sync_activity_log_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    auth: &AuthContext,
    hash_id: Uuid,
    meta: RequestMeta,
) -> Result<Uuid, ApiError> {
    delete_activity_log_core_tx(transaction, cafe_id, auth, hash_id, meta).await?;
    Ok(hash_id)
}

async fn delete_activity_log(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(hash_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_owner_or_superuser(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    let deleted = delete_activity_log_core_tx(&mut transaction, auth.cafe_id, &auth, hash_id, meta)
        .await?
        .ok_or_else(|| ApiError::not_found(meta))?;

    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "user_activity_log.deleted",
        "user_activity_log",
        Some(deleted),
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
        "Activity log entry deleted successfully.",
        serde_json::json!({ "hash_id": deleted }),
    ))
}

async fn purge_activity_logs(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(params): Query<PurgeActivityLogsParams>,
) -> Result<Response, ApiError> {
    execute_purge_activity_logs(state, meta, auth, params).await
}

async fn purge_activity_logs_post(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(params): Json<PurgeActivityLogsParams>,
) -> Result<Response, ApiError> {
    execute_purge_activity_logs(state, meta, auth, params).await
}

async fn execute_purge_activity_logs(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    params: PurgeActivityLogsParams,
) -> Result<Response, ApiError> {
    require_owner_or_superuser(&auth, meta)?;

    if let (Some(from), Some(to)) = (params.from_day_key, params.to_day_key)
        && from > to
    {
        return Err(ApiError::validation(
            meta,
            "from_day_key must not exceed to_day_key.",
            "from_day_key",
        ));
    }

    let has_filter = params.before_day_key.is_some()
        || params.from_day_key.is_some()
        || params.to_day_key.is_some();
    if !has_filter && params.confirm_all != Some(true) {
        return Err(ApiError::validation(
            meta,
            "Provide a date bound or confirm_all=true to purge activity logs.",
            "confirm_all",
        ));
    }

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    let deleted_hashes = sqlx::query_scalar::<_, Uuid>(
        r#"
        DELETE FROM user_activity_logs
        WHERE cafe_id = $1
          AND ($2::date IS NULL OR day_key < $2)
          AND ($3::date IS NULL OR day_key >= $3)
          AND ($4::date IS NULL OR day_key <= $4)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(params.before_day_key)
    .bind(params.from_day_key)
    .bind(params.to_day_key)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    for hash_id in &deleted_hashes {
        sqlx::query(
            "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
             VALUES ($1, 'user_activity_logs', $2) \
             ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
        )
        .bind(auth.cafe_id)
        .bind(hash_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }

    insert_audit_event_with_metadata(
        &mut transaction,
        AuditEvent {
            cafe_id: auth.cafe_id,
            actor_user_id: Some(auth.user_id),
            event_type: "user_activity_logs.purged",
            resource_type: "user_activity_log",
            resource_id: None,
            metadata: serde_json::json!({
                "deleted_count": deleted_hashes.len(),
                "before_day_key": params.before_day_key,
                "from_day_key": params.from_day_key,
                "to_day_key": params.to_day_key,
            }),
        },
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
        "Activity logs purged successfully.",
        serde_json::json!({
            "deleted_count": deleted_hashes.len(),
            "deleted_hash_ids": deleted_hashes,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> RequestMeta {
        RequestMeta {
            transaction_id: Uuid::new_v4(),
        }
    }

    #[test]
    fn visibility_and_delete_permissions_enforce_owner_and_manager_tiers() {
        let owner = AuthContext::for_test(1, &["owner"], &["users:manage"]);
        let superuser = AuthContext::for_test(2, &["superuser"], &["users:manage"]);
        let admin = AuthContext::for_test(3, &["admin"], &["users:manage"]);
        let manager = AuthContext::for_test(4, &["manager"], &["users:manage"]);
        let cashier = AuthContext::for_test(5, &["cashier"], &["orders:write"]);
        let custom_reader = AuthContext::for_test(6, &["custom_audit"], &["activity:read"]);
        let custom_deleter = AuthContext::for_test(7, &["custom_audit"], &["activity:delete"]);
        let api_key_empty = AuthContext::from_api_key_scopes(1, Default::default());

        assert_eq!(
            caller_visibility(&owner, meta()).unwrap(),
            ViewerVisibility::All
        );
        assert_eq!(
            caller_visibility(&superuser, meta()).unwrap(),
            ViewerVisibility::All
        );
        assert_eq!(
            caller_visibility(&admin, meta()).unwrap(),
            ViewerVisibility::All
        );
        assert_eq!(
            caller_visibility(&manager, meta()).unwrap(),
            ViewerVisibility::BelowOwner
        );
        assert_eq!(
            caller_visibility(&custom_reader, meta()).unwrap(),
            ViewerVisibility::BelowOwner
        );
        assert!(caller_visibility(&cashier, meta()).is_err());
        assert!(caller_visibility(&api_key_empty, meta()).is_err());

        assert!(can_delete_activity_logs(&owner));
        assert!(can_delete_activity_logs(&superuser));
        assert!(can_delete_activity_logs(&custom_deleter));
        assert!(!can_delete_activity_logs(&admin));
        assert!(!can_delete_activity_logs(&manager));
        assert!(!can_delete_activity_logs(&cashier));
        assert!(!can_delete_activity_logs(&api_key_empty));
    }

    #[test]
    fn before_after_redaction_strips_sensitive_fields() {
        let raw = serde_json::json!([
            {"field": "password_hash", "before": "abc", "after": "xyz"},
            {"field": "api_key_secret", "before": "123", "after": "456"},
            {"field": "price", "before": "180", "after": "210"}
        ]);
        let redacted = redact_before_after_value(raw);
        let arr = redacted.as_array().unwrap();
        assert_eq!(arr[0]["before"], "[REDACTED]");
        assert_eq!(arr[0]["after"], "[REDACTED]");
        assert_eq!(arr[1]["before"], "[REDACTED]");
        assert_eq!(arr[2]["before"], "180");
        assert_eq!(arr[2]["after"], "210");
    }

    #[test]
    fn role_tiers_classify_audit_events_and_normalize_ops() {
        assert_eq!(role_tier_for_name("owner"), 1);
        assert_eq!(role_tier_for_name("superuser"), 1);
        assert_eq!(role_tier_for_name("admin"), 1);
        assert_eq!(role_tier_for_name("manager"), 2);
        assert_eq!(role_tier_for_name("shift_lead"), 2);
        assert_eq!(role_tier_for_name("waiter"), 3);
        assert_eq!(role_tier_for_name("cashier"), 3);
        assert_eq!(role_tier_for_name("chef"), 3);
        assert_eq!(role_tier_for_name("staff"), 3);

        assert_eq!(normalize_operation_type("edit"), Some("update"));
        assert_eq!(normalize_operation_type("void"), Some("void_refund"));
        assert_eq!(normalize_operation_type("refund"), Some("void_refund"));
        assert_eq!(normalize_operation_type("bad_op"), None);

        assert_eq!(classify_audit_event("auth.login", "user"), ("auth", "auth"));
        assert_eq!(
            classify_audit_event("user.role.updated", "user"),
            ("rbac", "rbac")
        );
        assert_eq!(
            classify_audit_event("invoice.refunded", "invoice"),
            ("void_refund", "void_refund")
        );
        assert_eq!(
            classify_audit_event("menu_item.created", "menu_item"),
            ("create", "menu")
        );
        assert_eq!(
            classify_audit_event("order.deleted", "order"),
            ("delete", "orders")
        );

        let meta_diff = build_before_after_from_metadata(&serde_json::json!({
            "changes": [
                {"field": "access_token", "before": "tok1", "after": "tok2"},
                {"field": "table_name", "before": "T1", "after": "T2"}
            ]
        }));
        let arr = meta_diff.as_array().unwrap();
        assert_eq!(arr[0]["before"], "[REDACTED]");
        assert_eq!(arr[0]["after"], "[REDACTED]");
        assert_eq!(arr[1]["before"], "T1");
        assert_eq!(arr[1]["after"], "T2");
    }

    #[test]
    fn chunk_ingest_payload_and_sync_mirror_skip_behave_cleanly() {
        assert!(should_skip_audit_mirror("sync.batch_received"));
        assert!(should_skip_audit_mirror("user_activity_log.deleted"));
        assert!(should_skip_audit_mirror("user_activity_logs.purged"));
        assert!(!should_skip_audit_mirror("order.created"));

        let parsed: IngestActivityPayload = serde_json::from_value(serde_json::json!({
            "batch_session_id": "act_sync_1",
            "chunk_index": 2,
            "total_chunks": 3,
            "items": [{
                "actor_username": "owner",
                "actor_display_name": "Owner",
                "actor_role_name": "owner",
                "actor_tier": 1,
                "operation_type": "update",
                "module": "orders",
                "entity_type": "order",
                "title": "Updated Table 2",
                "summary": "Status changed"
            }]
        }))
        .expect("Chunked activity ingest JSON should deserialize");
        match parsed {
            IngestActivityPayload::Batch {
                items,
                batch_session_id,
                chunk_index,
                total_chunks,
            } => {
                assert_eq!(items.len(), 1);
                assert_eq!(batch_session_id.as_deref(), Some("act_sync_1"));
                assert_eq!(chunk_index, Some(2));
                assert_eq!(total_chunks, Some(3));
            }
            IngestActivityPayload::Single(_) => panic!("Expected Batch variant"),
        }
    }
}
