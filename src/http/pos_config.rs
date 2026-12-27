use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{delete, get, put},
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;
use validator::Validate;

use super::{
    AppState,
    auth::{AuthContext, authenticate, insert_audit_event, validate_payload},
    cache, success,
    validation::{trim_non_empty, validate_non_negative_decimal},
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize)]
struct IncludeDisabledQuery {
    include_disabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct AppSettingsQuery {
    public_only: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct AuditEventsQuery {
    event_type: Option<String>,
    resource_type: Option<String>,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct FailureLogsQuery {
    status_code: Option<i16>,
    failure_class: Option<String>,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct TaxRequest {
    #[validate(length(min = 1, max = 100))]
    name: String,
    rate_percent: Decimal,
    is_default_add: Option<bool>,
    is_enabled: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct TaxPatchRequest {
    #[validate(length(min = 1, max = 100))]
    name: Option<String>,
    rate_percent: Option<Decimal>,
    is_default_add: Option<bool>,
    is_enabled: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
struct TaxData {
    hash_id: Uuid,
    name: String,
    rate_percent: Decimal,
    is_default_add: bool,
    is_enabled: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct AdjustmentRuleRequest {
    #[validate(length(min = 1, max = 100))]
    name: String,
    value: Decimal,
    is_percentage: Option<bool>,
    is_default_add: Option<bool>,
    is_enabled: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct AdjustmentRulePatchRequest {
    #[validate(length(min = 1, max = 100))]
    name: Option<String>,
    value: Option<Decimal>,
    is_percentage: Option<bool>,
    is_default_add: Option<bool>,
    is_enabled: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
struct AdjustmentRuleData {
    hash_id: Uuid,
    name: String,
    value: Decimal,
    is_percentage: bool,
    is_default_add: bool,
    is_enabled: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct PaymentModeRequest {
    #[validate(length(min = 1, max = 100))]
    payment_method_name: String,
    icon_code_point: Option<i32>,
    #[validate(length(max = 50))]
    icon_font_family: Option<String>,
    is_enabled: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct PaymentModePatchRequest {
    #[validate(length(min = 1, max = 100))]
    payment_method_name: Option<String>,
    icon_code_point: Option<i32>,
    #[validate(length(max = 50))]
    icon_font_family: Option<String>,
    is_enabled: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PaymentModeData {
    hash_id: Uuid,
    payment_method_name: String,
    icon_code_point: Option<i32>,
    icon_font_family: Option<String>,
    is_enabled: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct PaymentMethodRequest {
    #[validate(length(min = 1, max = 100))]
    name: String,
    icon_code_point: i32,
    #[validate(length(max = 100))]
    icon_font_family: Option<String>,
    #[validate(length(max = 100))]
    icon_font_package: Option<String>,
    is_enabled: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct PaymentMethodPatchRequest {
    #[validate(length(min = 1, max = 100))]
    name: Option<String>,
    icon_code_point: Option<i32>,
    #[validate(length(max = 100))]
    icon_font_family: Option<String>,
    #[validate(length(max = 100))]
    icon_font_package: Option<String>,
    is_enabled: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PaymentMethodData {
    hash_id: Uuid,
    name: String,
    icon_code_point: i32,
    icon_font_family: Option<String>,
    icon_font_package: Option<String>,
    is_enabled: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct AppSettingUpsertRequest {
    #[validate(length(min = 1, max = 100))]
    setting_key: String,
    #[validate(length(max = 4000))]
    setting_value: String,
    #[validate(length(min = 1, max = 20))]
    setting_type: Option<String>,
    #[validate(length(max = 500))]
    description: Option<String>,
    is_public: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
struct AppSettingData {
    hash_id: Uuid,
    setting_key: String,
    setting_value: String,
    setting_type: String,
    description: Option<String>,
    is_public: bool,
    updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy)]
enum AdjustmentKind {
    Discount,
    ExtraCharge,
}

impl AdjustmentKind {
    fn table(self) -> &'static str {
        match self {
            Self::Discount => "discounts",
            Self::ExtraCharge => "extra_charges",
        }
    }

    fn resource(self) -> &'static str {
        match self {
            Self::Discount => "discount",
            Self::ExtraCharge => "extra_charge",
        }
    }

    fn list_msg(self) -> &'static str {
        match self {
            Self::Discount => "Discounts retrieved successfully.",
            Self::ExtraCharge => "Extra charges retrieved successfully.",
        }
    }

    fn created_msg(self) -> &'static str {
        match self {
            Self::Discount => "Discount created successfully.",
            Self::ExtraCharge => "Extra charge created successfully.",
        }
    }

    fn updated_msg(self) -> &'static str {
        match self {
            Self::Discount => "Discount updated successfully.",
            Self::ExtraCharge => "Extra charge updated successfully.",
        }
    }

    fn disabled_msg(self) -> &'static str {
        match self {
            Self::Discount => "Discount disabled successfully.",
            Self::ExtraCharge => "Extra charge disabled successfully.",
        }
    }
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/settings/taxes", get(list_taxes).post(create_tax))
        .route(
            "/api/v1/settings/taxes/{tax_id}",
            put(replace_tax).patch(patch_tax).delete(delete_tax),
        )
        .route(
            "/api/v1/settings/discounts",
            get(list_discounts).post(create_discount),
        )
        .route(
            "/api/v1/settings/discounts/{discount_id}",
            put(replace_discount)
                .patch(patch_discount)
                .delete(delete_discount),
        )
        .route(
            "/api/v1/settings/extra-charges",
            get(list_extra_charges).post(create_extra_charge),
        )
        .route(
            "/api/v1/settings/extra-charges/{charge_id}",
            put(replace_extra_charge)
                .patch(patch_extra_charge)
                .delete(delete_extra_charge),
        )
        .route(
            "/api/v1/settings/payment-modes",
            get(list_payment_modes).post(create_payment_mode),
        )
        .route(
            "/api/v1/settings/payment-modes/{mode_id}",
            put(replace_payment_mode)
                .patch(patch_payment_mode)
                .delete(delete_payment_mode),
        )
        .route(
            "/api/v1/settings/payment-methods",
            get(list_payment_methods).post(create_payment_method),
        )
        .route(
            "/api/v1/settings/payment-methods/{method_id}",
            put(replace_payment_method)
                .patch(patch_payment_method)
                .delete(delete_payment_method),
        )
        .route(
            "/api/v1/settings/app",
            get(list_app_settings).put(upsert_app_setting),
        )
        .route(
            "/api/v1/settings/app/{setting_key}",
            delete(delete_app_setting),
        )
        .route("/api/v1/admin/audit-events", get(list_audit_events))
        .route("/api/v1/admin/failure-logs", get(list_failure_logs))
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_config_read(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("settings:read")
        || auth.has_permission("settings:write")
        || auth.has_permission("checkout:calculate")
        || auth.has_permission("invoices:read")
        || auth.has_permission("invoices:write")
    {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_config_write(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("settings:write") || auth.has_permission("system:admin") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_admin_logs(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("system:admin") || auth.has_permission("users:manage") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn validate_percentage_rate(
    meta: RequestMeta,
    field: &'static str,
    value: Decimal,
) -> Result<(), ApiError> {
    if value < Decimal::ZERO || value > Decimal::from(100) {
        return Err(ApiError::validation(
            meta,
            "Percentage value must be between 0 and 100.",
            field,
        ));
    }
    Ok(())
}

fn validate_adjustment_value(
    meta: RequestMeta,
    value: Decimal,
    is_percentage: bool,
) -> Result<(), ApiError> {
    if is_percentage {
        validate_percentage_rate(meta, "value", value)
    } else {
        validate_non_negative_decimal(meta, "value", value)
    }
}

fn validate_app_setting_value(
    meta: RequestMeta,
    setting_type: &str,
    setting_value: &str,
) -> Result<&'static str, ApiError> {
    match setting_type {
        "string" => Ok("string"),
        "boolean" => {
            if setting_value == "true" || setting_value == "false" {
                Ok("boolean")
            } else {
                Err(ApiError::validation(
                    meta,
                    "boolean setting_value must be 'true' or 'false'.",
                    "setting_value",
                ))
            }
        }
        "integer" => {
            setting_value.trim().parse::<i64>().map_err(|_| {
                ApiError::validation(
                    meta,
                    "integer setting_value must parse as a signed 64-bit integer.",
                    "setting_value",
                )
            })?;
            Ok("integer")
        }
        "json" => {
            serde_json::from_str::<serde_json::Value>(setting_value).map_err(|_| {
                ApiError::validation(
                    meta,
                    "json setting_value must be valid JSON.",
                    "setting_value",
                )
            })?;
            Ok("json")
        }
        _ => Err(ApiError::validation(
            meta,
            "setting_type must be string, boolean, integer, or json.",
            "setting_type",
        )),
    }
}

fn row_to_tax(row: &sqlx::postgres::PgRow) -> Result<TaxData, sqlx::Error> {
    Ok(TaxData {
        hash_id: row.try_get("hash_id")?,
        name: row.try_get("name")?,
        rate_percent: row.try_get("rate_percent")?,
        is_default_add: row.try_get("is_default_add")?,
        is_enabled: row.try_get("is_enabled")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn list_taxes(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<IncludeDisabledQuery>,
) -> Result<Response, ApiError> {
    require_config_read(&auth, meta)?;
    let include_disabled = query.include_disabled.unwrap_or(false);
    let cache_filter = format!("taxes:{include_disabled}");
    let cache_key =
        cache::versioned_key(&state.redis, auth.cafe_id, "pos_config", &cache_filter).await;
    if let Some(key) = &cache_key
        && let Some(cached) = cache::get::<Vec<TaxData>>(&state.redis, key).await
    {
        return Ok(success(
            meta,
            StatusCode::OK,
            "Taxes retrieved successfully.",
            cached,
        ));
    }

    let rows = sqlx::query(
        r#"
        SELECT hash_id, name, rate_percent, is_default_add, is_enabled, created_at, updated_at
        FROM taxes
        WHERE cafe_id = $1 AND ($2 OR is_enabled = TRUE)
        ORDER BY is_default_add DESC, name ASC, id ASC
        "#,
    )
    .bind(auth.cafe_id)
    .bind(include_disabled)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let items: Vec<TaxData> = rows
        .iter()
        .map(row_to_tax)
        .collect::<Result<_, _>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(key) = &cache_key {
        cache::set(&state.redis, key, &items).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Taxes retrieved successfully.",
        items,
    ))
}

async fn create_tax(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<TaxRequest>,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let name = trim_non_empty(meta, "name", &request.name, 100)?;
    validate_percentage_rate(meta, "rate_percent", request.rate_percent)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO taxes (cafe_id, name, rate_percent, is_default_add, is_enabled, created_by)
        VALUES ($1, $2, $3, $4, $5, $6)
        RETURNING hash_id, name, rate_percent, is_default_add, is_enabled, created_at, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(name)
    .bind(request.rate_percent)
    .bind(request.is_default_add.unwrap_or(false))
    .bind(request.is_enabled.unwrap_or(true))
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let item = row_to_tax(&row).map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "tax.created",
        "tax",
        Some(item.hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Tax created successfully.",
        item,
    ))
}

async fn replace_tax(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(tax_id): Path<Uuid>,
    Json(request): Json<TaxRequest>,
) -> Result<Response, ApiError> {
    update_tax(
        state,
        meta,
        auth,
        tax_id,
        TaxPatchRequest {
            name: Some(request.name),
            rate_percent: Some(request.rate_percent),
            is_default_add: request.is_default_add,
            is_enabled: request.is_enabled,
        },
    )
    .await
}

async fn patch_tax(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(tax_id): Path<Uuid>,
    Json(request): Json<TaxPatchRequest>,
) -> Result<Response, ApiError> {
    update_tax(state, meta, auth, tax_id, request).await
}

async fn update_tax(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    tax_id: Uuid,
    request: TaxPatchRequest,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let name = match request.name {
        Some(raw) => Some(trim_non_empty(meta, "name", &raw, 100)?),
        None => None,
    };
    if let Some(rate) = request.rate_percent {
        validate_percentage_rate(meta, "rate_percent", rate)?;
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        UPDATE taxes
        SET name = COALESCE($1, name),
            rate_percent = COALESCE($2, rate_percent),
            is_default_add = COALESCE($3, is_default_add),
            is_enabled = COALESCE($4, is_enabled),
            updated_at = NOW()
        WHERE hash_id = $5 AND cafe_id = $6
        RETURNING hash_id, name, rate_percent, is_default_add, is_enabled, created_at, updated_at
        "#,
    )
    .bind(name)
    .bind(request.rate_percent)
    .bind(request.is_default_add)
    .bind(request.is_enabled)
    .bind(tax_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let item = row_to_tax(&row).map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "tax.updated",
        "tax",
        Some(tax_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Tax updated successfully.",
        item,
    ))
}

async fn delete_tax(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(tax_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted = sqlx::query_scalar::<_, Uuid>(
        "UPDATE taxes SET is_enabled = FALSE, updated_at = NOW() \
         WHERE hash_id = $1 AND cafe_id = $2 RETURNING hash_id",
    )
    .bind(tax_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "tax.disabled",
        "tax",
        Some(deleted),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Tax disabled successfully.",
        serde_json::json!({ "hash_id": deleted, "is_enabled": false }),
    ))
}

fn row_to_adjustment(row: &sqlx::postgres::PgRow) -> Result<AdjustmentRuleData, sqlx::Error> {
    Ok(AdjustmentRuleData {
        hash_id: row.try_get("hash_id")?,
        name: row.try_get("name")?,
        value: row.try_get("value")?,
        is_percentage: row.try_get("is_percentage")?,
        is_default_add: row.try_get("is_default_add")?,
        is_enabled: row.try_get("is_enabled")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn list_adjustments(
    state: &AppState,
    meta: RequestMeta,
    auth: &AuthContext,
    kind: AdjustmentKind,
    include_disabled: bool,
) -> Result<Response, ApiError> {
    require_config_read(auth, meta)?;
    let table = kind.table();
    let cache_filter = format!("{table}:{include_disabled}");
    let cache_key =
        cache::versioned_key(&state.redis, auth.cafe_id, "pos_config", &cache_filter).await;
    if let Some(key) = &cache_key
        && let Some(cached) = cache::get::<Vec<AdjustmentRuleData>>(&state.redis, key).await
    {
        return Ok(success(meta, StatusCode::OK, kind.list_msg(), cached));
    }
    let sql = format!(
        "SELECT hash_id, name, value, is_percentage, is_default_add, is_enabled, created_at, updated_at \
         FROM {table} WHERE cafe_id = $1 AND ($2 OR is_enabled = TRUE) \
         ORDER BY is_default_add DESC, name ASC, id ASC"
    );
    let rows = sqlx::query(&sql)
        .bind(auth.cafe_id)
        .bind(include_disabled)
        .fetch_all(&state.pool)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let items: Vec<AdjustmentRuleData> = rows
        .iter()
        .map(row_to_adjustment)
        .collect::<Result<_, _>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(key) = &cache_key {
        cache::set(&state.redis, key, &items).await;
    }
    Ok(success(meta, StatusCode::OK, kind.list_msg(), items))
}

async fn create_adjustment(
    state: &AppState,
    meta: RequestMeta,
    auth: &AuthContext,
    kind: AdjustmentKind,
    request: AdjustmentRuleRequest,
) -> Result<Response, ApiError> {
    require_config_write(auth, meta)?;
    validate_payload(&request, meta)?;
    let name = trim_non_empty(meta, "name", &request.name, 100)?;
    let is_percentage = request.is_percentage.unwrap_or(false);
    validate_adjustment_value(meta, request.value, is_percentage)?;
    let table = kind.table();
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let sql = format!(
        "INSERT INTO {table} (cafe_id, name, value, is_percentage, is_default_add, is_enabled, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         RETURNING hash_id, name, value, is_percentage, is_default_add, is_enabled, created_at, updated_at"
    );
    let row = sqlx::query(&sql)
        .bind(auth.cafe_id)
        .bind(name)
        .bind(request.value)
        .bind(is_percentage)
        .bind(request.is_default_add.unwrap_or(false))
        .bind(request.is_enabled.unwrap_or(true))
        .bind(auth.user_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let item = row_to_adjustment(&row).map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        &format!("{}.created", kind.resource()),
        kind.resource(),
        Some(item.hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(meta, StatusCode::CREATED, kind.created_msg(), item))
}

async fn update_adjustment(
    state: &AppState,
    meta: RequestMeta,
    auth: &AuthContext,
    kind: AdjustmentKind,
    id: Uuid,
    request: AdjustmentRulePatchRequest,
) -> Result<Response, ApiError> {
    require_config_write(auth, meta)?;
    validate_payload(&request, meta)?;
    let name = match request.name {
        Some(raw) => Some(trim_non_empty(meta, "name", &raw, 100)?),
        None => None,
    };
    let table = kind.table();
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing = sqlx::query(&format!(
        "SELECT value, is_percentage FROM {table} WHERE hash_id = $1 AND cafe_id = $2 FOR UPDATE"
    ))
    .bind(id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let next_value = request.value.unwrap_or(
        existing
            .try_get::<Decimal, _>("value")
            .map_err(|error| ApiError::internal(meta, error))?,
    );
    let next_is_percentage = request.is_percentage.unwrap_or(
        existing
            .try_get::<bool, _>("is_percentage")
            .map_err(|error| ApiError::internal(meta, error))?,
    );
    validate_adjustment_value(meta, next_value, next_is_percentage)?;
    let sql = format!(
        "UPDATE {table} \
         SET name = COALESCE($1, name), value = $2, is_percentage = $3, \
             is_default_add = COALESCE($4, is_default_add), \
             is_enabled = COALESCE($5, is_enabled), updated_at = NOW() \
         WHERE hash_id = $6 AND cafe_id = $7 \
         RETURNING hash_id, name, value, is_percentage, is_default_add, is_enabled, created_at, updated_at"
    );
    let row = sqlx::query(&sql)
        .bind(name)
        .bind(next_value)
        .bind(next_is_percentage)
        .bind(request.is_default_add)
        .bind(request.is_enabled)
        .bind(id)
        .bind(auth.cafe_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let item = row_to_adjustment(&row).map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        &format!("{}.updated", kind.resource()),
        kind.resource(),
        Some(id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(meta, StatusCode::OK, kind.updated_msg(), item))
}

async fn disable_adjustment(
    state: &AppState,
    meta: RequestMeta,
    auth: &AuthContext,
    kind: AdjustmentKind,
    id: Uuid,
) -> Result<Response, ApiError> {
    require_config_write(auth, meta)?;
    let table = kind.table();
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let sql = format!(
        "UPDATE {table} SET is_enabled = FALSE, updated_at = NOW() \
         WHERE hash_id = $1 AND cafe_id = $2 RETURNING hash_id"
    );
    let deleted = sqlx::query_scalar::<_, Uuid>(&sql)
        .bind(id)
        .bind(auth.cafe_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::not_found(meta))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        &format!("{}.disabled", kind.resource()),
        kind.resource(),
        Some(deleted),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::OK,
        kind.disabled_msg(),
        serde_json::json!({ "hash_id": deleted, "is_enabled": false }),
    ))
}

async fn list_discounts(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<IncludeDisabledQuery>,
) -> Result<Response, ApiError> {
    list_adjustments(
        &state,
        meta,
        &auth,
        AdjustmentKind::Discount,
        query.include_disabled.unwrap_or(false),
    )
    .await
}

async fn create_discount(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<AdjustmentRuleRequest>,
) -> Result<Response, ApiError> {
    create_adjustment(&state, meta, &auth, AdjustmentKind::Discount, request).await
}

async fn replace_discount(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(discount_id): Path<Uuid>,
    Json(request): Json<AdjustmentRuleRequest>,
) -> Result<Response, ApiError> {
    update_adjustment(
        &state,
        meta,
        &auth,
        AdjustmentKind::Discount,
        discount_id,
        AdjustmentRulePatchRequest {
            name: Some(request.name),
            value: Some(request.value),
            is_percentage: request.is_percentage,
            is_default_add: request.is_default_add,
            is_enabled: request.is_enabled,
        },
    )
    .await
}

async fn patch_discount(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(discount_id): Path<Uuid>,
    Json(request): Json<AdjustmentRulePatchRequest>,
) -> Result<Response, ApiError> {
    update_adjustment(
        &state,
        meta,
        &auth,
        AdjustmentKind::Discount,
        discount_id,
        request,
    )
    .await
}

async fn delete_discount(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(discount_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    disable_adjustment(&state, meta, &auth, AdjustmentKind::Discount, discount_id).await
}

async fn list_extra_charges(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<IncludeDisabledQuery>,
) -> Result<Response, ApiError> {
    list_adjustments(
        &state,
        meta,
        &auth,
        AdjustmentKind::ExtraCharge,
        query.include_disabled.unwrap_or(false),
    )
    .await
}

async fn create_extra_charge(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<AdjustmentRuleRequest>,
) -> Result<Response, ApiError> {
    create_adjustment(&state, meta, &auth, AdjustmentKind::ExtraCharge, request).await
}

async fn replace_extra_charge(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(charge_id): Path<Uuid>,
    Json(request): Json<AdjustmentRuleRequest>,
) -> Result<Response, ApiError> {
    update_adjustment(
        &state,
        meta,
        &auth,
        AdjustmentKind::ExtraCharge,
        charge_id,
        AdjustmentRulePatchRequest {
            name: Some(request.name),
            value: Some(request.value),
            is_percentage: request.is_percentage,
            is_default_add: request.is_default_add,
            is_enabled: request.is_enabled,
        },
    )
    .await
}

async fn patch_extra_charge(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(charge_id): Path<Uuid>,
    Json(request): Json<AdjustmentRulePatchRequest>,
) -> Result<Response, ApiError> {
    update_adjustment(
        &state,
        meta,
        &auth,
        AdjustmentKind::ExtraCharge,
        charge_id,
        request,
    )
    .await
}

async fn delete_extra_charge(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(charge_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    disable_adjustment(&state, meta, &auth, AdjustmentKind::ExtraCharge, charge_id).await
}

fn row_to_payment_mode(row: &sqlx::postgres::PgRow) -> Result<PaymentModeData, sqlx::Error> {
    Ok(PaymentModeData {
        hash_id: row.try_get("hash_id")?,
        payment_method_name: row.try_get("payment_method_name")?,
        icon_code_point: row.try_get("icon_code_point")?,
        icon_font_family: row.try_get("icon_font_family")?,
        is_enabled: row.try_get("is_enabled")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn list_payment_modes(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<IncludeDisabledQuery>,
) -> Result<Response, ApiError> {
    require_config_read(&auth, meta)?;
    let include_disabled = query.include_disabled.unwrap_or(false);
    let cache_filter = format!("payment_modes:{include_disabled}");
    let cache_key =
        cache::versioned_key(&state.redis, auth.cafe_id, "pos_config", &cache_filter).await;
    if let Some(key) = &cache_key
        && let Some(cached) = cache::get::<Vec<PaymentModeData>>(&state.redis, key).await
    {
        return Ok(success(
            meta,
            StatusCode::OK,
            "Payment modes retrieved successfully.",
            cached,
        ));
    }
    let rows = sqlx::query(
        r#"
        SELECT hash_id, payment_method_name, icon_code_point, icon_font_family,
               is_enabled, created_at, updated_at
        FROM payment_modes
        WHERE cafe_id = $1 AND ($2 OR is_enabled = TRUE)
        ORDER BY payment_method_name ASC, id ASC
        "#,
    )
    .bind(auth.cafe_id)
    .bind(include_disabled)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let items: Vec<PaymentModeData> = rows
        .iter()
        .map(row_to_payment_mode)
        .collect::<Result<_, _>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(key) = &cache_key {
        cache::set(&state.redis, key, &items).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Payment modes retrieved successfully.",
        items,
    ))
}

async fn create_payment_mode(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<PaymentModeRequest>,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let name = trim_non_empty(
        meta,
        "payment_method_name",
        &request.payment_method_name,
        100,
    )?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO payment_modes
            (cafe_id, payment_method_name, icon_code_point, icon_font_family, is_enabled, created_by)
        VALUES ($1, $2, $3, $4, $5, $6)
        RETURNING hash_id, payment_method_name, icon_code_point, icon_font_family,
                  is_enabled, created_at, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(name)
    .bind(request.icon_code_point)
    .bind(request.icon_font_family.as_deref().map(str::trim))
    .bind(request.is_enabled.unwrap_or(true))
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let item = row_to_payment_mode(&row).map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "payment_mode.created",
        "payment_mode",
        Some(item.hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Payment mode created successfully.",
        item,
    ))
}

async fn replace_payment_mode(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(mode_id): Path<Uuid>,
    Json(request): Json<PaymentModeRequest>,
) -> Result<Response, ApiError> {
    update_payment_mode(
        state,
        meta,
        auth,
        mode_id,
        PaymentModePatchRequest {
            payment_method_name: Some(request.payment_method_name),
            icon_code_point: request.icon_code_point,
            icon_font_family: request.icon_font_family,
            is_enabled: request.is_enabled,
        },
    )
    .await
}

async fn patch_payment_mode(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(mode_id): Path<Uuid>,
    Json(request): Json<PaymentModePatchRequest>,
) -> Result<Response, ApiError> {
    update_payment_mode(state, meta, auth, mode_id, request).await
}

async fn update_payment_mode(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    mode_id: Uuid,
    request: PaymentModePatchRequest,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let name = match request.payment_method_name {
        Some(raw) => Some(trim_non_empty(meta, "payment_method_name", &raw, 100)?),
        None => None,
    };
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        UPDATE payment_modes
        SET payment_method_name = COALESCE($1, payment_method_name),
            icon_code_point = COALESCE($2, icon_code_point),
            icon_font_family = COALESCE($3, icon_font_family),
            is_enabled = COALESCE($4, is_enabled),
            updated_at = NOW()
        WHERE hash_id = $5 AND cafe_id = $6
        RETURNING hash_id, payment_method_name, icon_code_point, icon_font_family,
                  is_enabled, created_at, updated_at
        "#,
    )
    .bind(name)
    .bind(request.icon_code_point)
    .bind(request.icon_font_family.as_deref().map(str::trim))
    .bind(request.is_enabled)
    .bind(mode_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let item = row_to_payment_mode(&row).map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "payment_mode.updated",
        "payment_mode",
        Some(mode_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Payment mode updated successfully.",
        item,
    ))
}

async fn delete_payment_mode(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(mode_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted = sqlx::query_scalar::<_, Uuid>(
        "UPDATE payment_modes SET is_enabled = FALSE, updated_at = NOW() \
         WHERE hash_id = $1 AND cafe_id = $2 RETURNING hash_id",
    )
    .bind(mode_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "payment_mode.disabled",
        "payment_mode",
        Some(deleted),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Payment mode disabled successfully.",
        serde_json::json!({ "hash_id": deleted, "is_enabled": false }),
    ))
}

fn row_to_payment_method(row: &sqlx::postgres::PgRow) -> Result<PaymentMethodData, sqlx::Error> {
    Ok(PaymentMethodData {
        hash_id: row.try_get("hash_id")?,
        name: row.try_get("name")?,
        icon_code_point: row.try_get("icon_code_point")?,
        icon_font_family: row.try_get("icon_font_family")?,
        icon_font_package: row.try_get("icon_font_package")?,
        is_enabled: row.try_get("is_enabled")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn list_payment_methods(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<IncludeDisabledQuery>,
) -> Result<Response, ApiError> {
    require_config_read(&auth, meta)?;
    let include_disabled = query.include_disabled.unwrap_or(false);
    let cache_filter = format!("payment_methods:{include_disabled}");
    let cache_key =
        cache::versioned_key(&state.redis, auth.cafe_id, "pos_config", &cache_filter).await;
    if let Some(key) = &cache_key
        && let Some(cached) = cache::get::<Vec<PaymentMethodData>>(&state.redis, key).await
    {
        return Ok(success(
            meta,
            StatusCode::OK,
            "Payment methods retrieved successfully.",
            cached,
        ));
    }
    let rows = sqlx::query(
        r#"
        SELECT hash_id, name, icon_code_point, icon_font_family, icon_font_package,
               is_enabled, created_at, updated_at
        FROM payment_methods
        WHERE cafe_id = $1 AND ($2 OR is_enabled = TRUE)
        ORDER BY name ASC, id ASC
        "#,
    )
    .bind(auth.cafe_id)
    .bind(include_disabled)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let items: Vec<PaymentMethodData> = rows
        .iter()
        .map(row_to_payment_method)
        .collect::<Result<_, _>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(key) = &cache_key {
        cache::set(&state.redis, key, &items).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Payment methods retrieved successfully.",
        items,
    ))
}

async fn create_payment_method(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<PaymentMethodRequest>,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let name = trim_non_empty(meta, "name", &request.name, 100)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO payment_methods
            (cafe_id, name, icon_code_point, icon_font_family, icon_font_package, is_enabled, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        RETURNING hash_id, name, icon_code_point, icon_font_family, icon_font_package,
                  is_enabled, created_at, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(name)
    .bind(request.icon_code_point)
    .bind(request.icon_font_family.as_deref().map(str::trim))
    .bind(request.icon_font_package.as_deref().map(str::trim))
    .bind(request.is_enabled.unwrap_or(true))
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let item = row_to_payment_method(&row).map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "payment_method.created",
        "payment_method",
        Some(item.hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::CREATED,
        "Payment method created successfully.",
        item,
    ))
}

async fn replace_payment_method(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(method_id): Path<Uuid>,
    Json(request): Json<PaymentMethodRequest>,
) -> Result<Response, ApiError> {
    update_payment_method(
        state,
        meta,
        auth,
        method_id,
        PaymentMethodPatchRequest {
            name: Some(request.name),
            icon_code_point: Some(request.icon_code_point),
            icon_font_family: request.icon_font_family,
            icon_font_package: request.icon_font_package,
            is_enabled: request.is_enabled,
        },
    )
    .await
}

async fn patch_payment_method(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(method_id): Path<Uuid>,
    Json(request): Json<PaymentMethodPatchRequest>,
) -> Result<Response, ApiError> {
    update_payment_method(state, meta, auth, method_id, request).await
}

async fn update_payment_method(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    method_id: Uuid,
    request: PaymentMethodPatchRequest,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let name = match request.name {
        Some(raw) => Some(trim_non_empty(meta, "name", &raw, 100)?),
        None => None,
    };
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        UPDATE payment_methods
        SET name = COALESCE($1, name),
            icon_code_point = COALESCE($2, icon_code_point),
            icon_font_family = COALESCE($3, icon_font_family),
            icon_font_package = COALESCE($4, icon_font_package),
            is_enabled = COALESCE($5, is_enabled),
            updated_at = NOW()
        WHERE hash_id = $6 AND cafe_id = $7
        RETURNING hash_id, name, icon_code_point, icon_font_family, icon_font_package,
                  is_enabled, created_at, updated_at
        "#,
    )
    .bind(name)
    .bind(request.icon_code_point)
    .bind(request.icon_font_family.as_deref().map(str::trim))
    .bind(request.icon_font_package.as_deref().map(str::trim))
    .bind(request.is_enabled)
    .bind(method_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let item = row_to_payment_method(&row).map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "payment_method.updated",
        "payment_method",
        Some(method_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Payment method updated successfully.",
        item,
    ))
}

async fn delete_payment_method(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(method_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted = sqlx::query_scalar::<_, Uuid>(
        "UPDATE payment_methods SET is_enabled = FALSE, updated_at = NOW() \
         WHERE hash_id = $1 AND cafe_id = $2 RETURNING hash_id",
    )
    .bind(method_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "payment_method.disabled",
        "payment_method",
        Some(deleted),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "Payment method disabled successfully.",
        serde_json::json!({ "hash_id": deleted, "is_enabled": false }),
    ))
}

async fn list_app_settings(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<AppSettingsQuery>,
) -> Result<Response, ApiError> {
    require_config_read(&auth, meta)?;
    let public_only = query.public_only.unwrap_or(false);
    let cache_filter = format!("app_settings:{public_only}");
    let cache_key =
        cache::versioned_key(&state.redis, auth.cafe_id, "pos_config", &cache_filter).await;
    if let Some(key) = &cache_key
        && let Some(cached) = cache::get::<Vec<AppSettingData>>(&state.redis, key).await
    {
        return Ok(success(
            meta,
            StatusCode::OK,
            "App settings retrieved successfully.",
            cached,
        ));
    }
    let rows = sqlx::query(
        r#"
        SELECT hash_id, setting_key, setting_value, setting_type, description, is_public, updated_at
        FROM app_settings
        WHERE cafe_id = $1 AND ($2 = FALSE OR is_public = TRUE)
        ORDER BY setting_key ASC
        "#,
    )
    .bind(auth.cafe_id)
    .bind(public_only)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push(AppSettingData {
            hash_id: row
                .try_get("hash_id")
                .map_err(|error| ApiError::internal(meta, error))?,
            setting_key: row
                .try_get("setting_key")
                .map_err(|error| ApiError::internal(meta, error))?,
            setting_value: row
                .try_get("setting_value")
                .map_err(|error| ApiError::internal(meta, error))?,
            setting_type: row
                .try_get("setting_type")
                .map_err(|error| ApiError::internal(meta, error))?,
            description: row
                .try_get("description")
                .map_err(|error| ApiError::internal(meta, error))?,
            is_public: row
                .try_get("is_public")
                .map_err(|error| ApiError::internal(meta, error))?,
            updated_at: row
                .try_get("updated_at")
                .map_err(|error| ApiError::internal(meta, error))?,
        });
    }
    if let Some(key) = &cache_key {
        cache::set(&state.redis, key, &items).await;
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "App settings retrieved successfully.",
        items,
    ))
}

async fn upsert_app_setting(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<AppSettingUpsertRequest>,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    validate_payload(&request, meta)?;
    let key = trim_non_empty(meta, "setting_key", &request.setting_key, 100)?;
    if !key
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        return Err(ApiError::validation(
            meta,
            "setting_key may contain only ASCII letters, digits, '_', '.', and '-'.",
            "setting_key",
        ));
    }
    let setting_type = request.setting_type.as_deref().unwrap_or("string").trim();
    let validated_type = validate_app_setting_value(meta, setting_type, &request.setting_value)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO app_settings
            (cafe_id, setting_key, setting_value, setting_type, description, is_public, updated_by, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, NOW())
        ON CONFLICT (cafe_id, setting_key)
        DO UPDATE SET
            setting_value = EXCLUDED.setting_value,
            setting_type = EXCLUDED.setting_type,
            description = COALESCE(EXCLUDED.description, app_settings.description),
            is_public = EXCLUDED.is_public,
            updated_by = EXCLUDED.updated_by,
            updated_at = NOW()
        RETURNING hash_id, setting_key, setting_value, setting_type, description, is_public, updated_at
        "#,
    )
    .bind(auth.cafe_id)
    .bind(key)
    .bind(&request.setting_value)
    .bind(validated_type)
    .bind(request.description.as_deref().map(str::trim))
    .bind(request.is_public.unwrap_or(false))
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let item = AppSettingData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        setting_key: row
            .try_get("setting_key")
            .map_err(|error| ApiError::internal(meta, error))?,
        setting_value: row
            .try_get("setting_value")
            .map_err(|error| ApiError::internal(meta, error))?,
        setting_type: row
            .try_get("setting_type")
            .map_err(|error| ApiError::internal(meta, error))?,
        description: row
            .try_get("description")
            .map_err(|error| ApiError::internal(meta, error))?,
        is_public: row
            .try_get("is_public")
            .map_err(|error| ApiError::internal(meta, error))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    };
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "app_setting.upserted",
        "app_setting",
        Some(item.hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "App setting saved successfully.",
        item,
    ))
}

async fn delete_app_setting(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(setting_key): Path<String>,
) -> Result<Response, ApiError> {
    require_config_write(&auth, meta)?;
    let key = trim_non_empty(meta, "setting_key", &setting_key, 100)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let deleted = sqlx::query_scalar::<_, Uuid>(
        "DELETE FROM app_settings WHERE cafe_id = $1 AND setting_key = $2 RETURNING hash_id",
    )
    .bind(auth.cafe_id)
    .bind(&key)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    sqlx::query(
        "INSERT INTO sync_tombstones (cafe_id, entity_type, record_hash_id) \
         VALUES ($1, 'app_settings', $2) \
         ON CONFLICT (cafe_id, entity_type, record_hash_id) DO NOTHING",
    )
    .bind(auth.cafe_id)
    .bind(deleted)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "app_setting.deleted",
        "app_setting",
        Some(deleted),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    cache::invalidate(&state.redis, auth.cafe_id, "pos_config").await;
    Ok(success(
        meta,
        StatusCode::OK,
        "App setting deleted successfully.",
        serde_json::json!({ "hash_id": deleted, "setting_key": key }),
    ))
}

async fn list_audit_events(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<AuditEventsQuery>,
) -> Result<Response, ApiError> {
    require_admin_logs(&auth, meta)?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    if let (Some(from), Some(to)) = (query.from, query.to)
        && from > to
    {
        return Err(ApiError::validation(
            meta,
            "from must not exceed to.",
            "from",
        ));
    }
    let rows = sqlx::query(
        r#"
        SELECT ae.id, ae.actor_user_id, ul.hash_id AS actor_user_hash_id, ul.username AS actor_username,
               ae.event_type, ae.resource_type, ae.resource_id, ae.metadata, ae.transaction_id, ae.created_at
        FROM audit_events ae
        LEFT JOIN user_logins ul ON ul.id = ae.actor_user_id
        WHERE ae.cafe_id = $1
          AND ($2::text IS NULL OR ae.event_type = $2)
          AND ($3::text IS NULL OR ae.resource_type = $3)
          AND ($4::timestamptz IS NULL OR ae.created_at >= $4)
          AND ($5::timestamptz IS NULL OR ae.created_at <= $5)
        ORDER BY ae.created_at DESC, ae.id DESC
        LIMIT $6
        "#,
    )
    .bind(auth.cafe_id)
    .bind(query.event_type.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .bind(query.resource_type.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .bind(query.from)
    .bind(query.to)
    .bind(limit)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push(serde_json::json!({
            "id": row.try_get::<i64, _>("id").map_err(|e| ApiError::internal(meta, e))?,
            "actor_user_hash_id": row.try_get::<Option<Uuid>, _>("actor_user_hash_id").map_err(|e| ApiError::internal(meta, e))?,
            "actor_username": row.try_get::<Option<String>, _>("actor_username").map_err(|e| ApiError::internal(meta, e))?,
            "event_type": row.try_get::<String, _>("event_type").map_err(|e| ApiError::internal(meta, e))?,
            "resource_type": row.try_get::<String, _>("resource_type").map_err(|e| ApiError::internal(meta, e))?,
            "resource_id": row.try_get::<Option<Uuid>, _>("resource_id").map_err(|e| ApiError::internal(meta, e))?,
            "metadata": row.try_get::<serde_json::Value, _>("metadata").map_err(|e| ApiError::internal(meta, e))?,
            "transaction_id": row.try_get::<Uuid, _>("transaction_id").map_err(|e| ApiError::internal(meta, e))?,
            "created_at": row.try_get::<DateTime<Utc>, _>("created_at").map_err(|e| ApiError::internal(meta, e))?,
        }));
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "Audit events retrieved successfully.",
        items,
    ))
}

async fn list_failure_logs(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<FailureLogsQuery>,
) -> Result<Response, ApiError> {
    require_admin_logs(&auth, meta)?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    if let (Some(from), Some(to)) = (query.from, query.to)
        && from > to
    {
        return Err(ApiError::validation(
            meta,
            "from must not exceed to.",
            "from",
        ));
    }
    if let Some(code) = query.status_code
        && !(400..=599).contains(&code)
    {
        return Err(ApiError::validation(
            meta,
            "status_code must be between 400 and 599.",
            "status_code",
        ));
    }
    if let Some(ref class) = query.failure_class
        && !matches!(class.trim(), "client" | "server")
    {
        return Err(ApiError::validation(
            meta,
            "failure_class must be 'client' or 'server'.",
            "failure_class",
        ));
    }
    let rows = sqlx::query(
        r#"
        SELECT afl.id, afl.transaction_id, ul.hash_id AS user_hash_id,
               afl.request_method, afl.request_path, afl.status_code,
               afl.failure_class, afl.failure_code, afl.occurred_at
        FROM api_failure_logs afl
        LEFT JOIN user_logins ul ON ul.id = afl.user_id
        WHERE afl.cafe_id = $1
          AND ($2::smallint IS NULL OR afl.status_code = $2)
          AND ($3::text IS NULL OR afl.failure_class = $3)
          AND ($4::timestamptz IS NULL OR afl.occurred_at >= $4)
          AND ($5::timestamptz IS NULL OR afl.occurred_at <= $5)
        ORDER BY afl.occurred_at DESC, afl.id DESC
        LIMIT $6
        "#,
    )
    .bind(auth.cafe_id)
    .bind(query.status_code)
    .bind(
        query
            .failure_class
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    )
    .bind(query.from)
    .bind(query.to)
    .bind(limit)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push(serde_json::json!({
            "id": row.try_get::<i64, _>("id").map_err(|e| ApiError::internal(meta, e))?,
            "transaction_id": row.try_get::<Uuid, _>("transaction_id").map_err(|e| ApiError::internal(meta, e))?,
            "user_hash_id": row.try_get::<Option<Uuid>, _>("user_hash_id").map_err(|e| ApiError::internal(meta, e))?,
            "request_method": row.try_get::<String, _>("request_method").map_err(|e| ApiError::internal(meta, e))?,
            "request_path": row.try_get::<String, _>("request_path").map_err(|e| ApiError::internal(meta, e))?,
            "status_code": row.try_get::<i16, _>("status_code").map_err(|e| ApiError::internal(meta, e))?,
            "failure_class": row.try_get::<String, _>("failure_class").map_err(|e| ApiError::internal(meta, e))?,
            "failure_code": row.try_get::<String, _>("failure_code").map_err(|e| ApiError::internal(meta, e))?,
            "occurred_at": row.try_get::<DateTime<Utc>, _>("occurred_at").map_err(|e| ApiError::internal(meta, e))?,
        }));
    }
    Ok(success(
        meta,
        StatusCode::OK,
        "API failure logs retrieved successfully.",
        items,
    ))
}

#[cfg(test)]
mod tests {
    use super::{validate_adjustment_value, validate_app_setting_value, validate_percentage_rate};
    use crate::error::RequestMeta;
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use uuid::Uuid;

    #[test]
    fn percentage_and_adjustment_validation_enforces_bounds() {
        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        assert!(validate_percentage_rate(meta, "rate_percent", Decimal::from(18)).is_ok());
        assert!(validate_percentage_rate(meta, "rate_percent", Decimal::from(101)).is_err());
        assert!(validate_percentage_rate(meta, "rate_percent", Decimal::from(-1)).is_err());

        assert!(
            validate_adjustment_value(meta, Decimal::from_str("25.50").unwrap(), false).is_ok()
        );
        assert!(validate_adjustment_value(meta, Decimal::from(150), false).is_ok());
        assert!(validate_adjustment_value(meta, Decimal::from(150), true).is_err());
    }

    #[test]
    fn app_setting_type_validation_rejects_malformed_values() {
        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        assert_eq!(
            validate_app_setting_value(meta, "boolean", "true").unwrap(),
            "boolean"
        );
        assert!(validate_app_setting_value(meta, "boolean", "yes").is_err());
        assert_eq!(
            validate_app_setting_value(meta, "integer", "-42").unwrap(),
            "integer"
        );
        assert!(validate_app_setting_value(meta, "integer", "12.5").is_err());
        assert_eq!(
            validate_app_setting_value(meta, "json", "{\"a\":1}").unwrap(),
            "json"
        );
        assert!(validate_app_setting_value(meta, "json", "{bad").is_err());
        assert!(validate_app_setting_value(meta, "float", "1.0").is_err());
    }
}
