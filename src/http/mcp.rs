use std::{collections::BTreeMap, sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::any_service,
};
use chrono::{DateTime, NaiveTime, Utc};
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    handler::server::{
        common::Extension as McpExtension, router::tool::ToolRouter, wrapper::Parameters,
    },
    model::*,
    schemars,
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use tokio::sync::SemaphorePermit;
use uuid::Uuid;

use super::{
    AppState,
    api_keys::{ApiKeyContext, authenticate_api_key},
    auth::{AuthContext, authenticate},
    reports::{
        self, ReportQuery, decimal_to_f64, enforce_max_report_days, parse_date_bound, round_2,
    },
    search::{self, PostgresSearchBackend, SuggestionQuery},
    sync::{
        PULL_ENTITY_SPECS, has_pull_permission, normalize_entity_type, require_sync_permission,
        transform_snapshot_row,
    },
};
use crate::error::{ApiError, RequestMeta};

const MCP_DB_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(3);
const MCP_STATEMENT_TIMEOUT_MS: &str = "8000ms";
const MCP_DEFAULT_LIMIT: i64 = 20;
const MCP_MAX_LIMIT: i64 = 50;
const MCP_MAX_SYNC_DELTA_LIMIT: i64 = 200;

/// Authenticated caller identity inside MCP tool and resource invocations.
#[derive(Clone)]
struct McpActor {
    cafe_id: i64,
    user_id: Option<i64>,
    auth_context: AuthContext,
    is_api_key: bool,
    api_key_public_id: Option<Uuid>,
}

impl McpActor {
    fn from_parts(parts: &Parts) -> Result<Self, McpError> {
        if let Some(auth) = parts.extensions.get::<AuthContext>() {
            return Ok(Self {
                cafe_id: auth.cafe_id,
                user_id: Some(auth.user_id),
                auth_context: auth.clone(),
                is_api_key: false,
                api_key_public_id: None,
            });
        }
        if let Some(key) = parts.extensions.get::<ApiKeyContext>() {
            let mut effective_scopes = key.scopes.clone();
            if effective_scopes.contains("integrations:read") {
                effective_scopes.insert("menu:read".to_owned());
                effective_scopes.insert("orders:read".to_owned());
                effective_scopes.insert("inventory:read".to_owned());
            }
            let auth_context = AuthContext::from_api_key_scopes(key.cafe_id, effective_scopes);
            return Ok(Self {
                cafe_id: key.cafe_id,
                user_id: None,
                auth_context,
                is_api_key: true,
                api_key_public_id: Some(key.public_id),
            });
        }
        Err(McpError::invalid_request(
            "Authentication is required for MCP access.",
            None,
        ))
    }

    fn require_permission(&self, permission: &str) -> Result<(), McpError> {
        if self.auth_context.has_permission(permission) {
            Ok(())
        } else {
            Err(McpError::invalid_request(
                format!("Insufficient permissions: `{permission}` is required."),
                None,
            ))
        }
    }
}

fn meta_from_parts(parts: &Parts) -> RequestMeta {
    parts
        .extensions
        .get::<RequestMeta>()
        .copied()
        .unwrap_or(RequestMeta {
            transaction_id: Uuid::new_v4(),
        })
}

/// Holds one bounded MCP concurrency permit and one `REPEATABLE READ READ ONLY`
/// database snapshot transaction so queries never race or starve core POS traffic.
struct McpReadTx<'a> {
    state: &'a AppState,
    _permit: SemaphorePermit<'a>,
    tx: Transaction<'a, Postgres>,
    completed: bool,
}

impl<'a> McpReadTx<'a> {
    async fn begin(state: &'a AppState) -> Result<Self, McpError> {
        if state.db_breaker().allow_request().is_err() {
            return Err(McpError::internal_error(
                "Database circuit breaker is open; retry shortly.",
                None,
            ));
        }

        let permit =
            tokio::time::timeout(MCP_DB_ACQUIRE_TIMEOUT, state.mcp_db_semaphore().acquire())
                .await
                .map_err(|_| {
                    McpError::internal_error(
                        "Database busy handling concurrent requests; please retry shortly.",
                        None,
                    )
                })?
                .map_err(|_| McpError::internal_error("MCP concurrency gate closed.", None))?;

        let mut tx = state.pool().begin().await.map_err(|error| {
            state.db_breaker().record_failure();
            McpError::internal_error(format!("Failed to start read snapshot: {error}"), None)
        })?;

        if let Err(error) = sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
        {
            state.db_breaker().record_failure();
            return Err(McpError::internal_error(
                format!("Failed to configure snapshot isolation: {error}"),
                None,
            ));
        }

        if let Err(error) = sqlx::query("SELECT set_config('statement_timeout', $1, true)")
            .bind(MCP_STATEMENT_TIMEOUT_MS)
            .execute(&mut *tx)
            .await
        {
            state.db_breaker().record_failure();
            return Err(McpError::internal_error(
                format!("Failed to configure statement timeout: {error}"),
                None,
            ));
        }

        Ok(Self {
            state,
            _permit: permit,
            tx,
            completed: false,
        })
    }

    async fn finish(mut self) -> Result<(), McpError> {
        self.completed = true;
        self.state.db_breaker().record_success();
        self.tx.rollback().await.map_err(|error| {
            McpError::internal_error(format!("Failed to close read snapshot: {error}"), None)
        })
    }
}

fn map_db_err(state: &AppState, context: &str, error: sqlx::Error) -> McpError {
    state.db_breaker().record_failure();
    McpError::internal_error(format!("{context}: {error}"), None)
}

fn map_api_err(state: &AppState, error: ApiError) -> McpError {
    if error.is_transient_or_internal() {
        state.db_breaker().record_failure();
    }
    McpError::invalid_params(format!("Backend request failed: {error:?}"), None)
}

fn json_tool_result(value: Value) -> Result<CallToolResult, McpError> {
    let block = ContentBlock::json(&value)?;
    let mut result = CallToolResult::success(vec![block]);
    if value.is_object() {
        result.structured_content = Some(value);
    }
    Ok(result)
}

fn sanitize_like_query(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        let trimmed: String = s.chars().take(100).collect();
        let escaped = trimmed
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        format!("%{escaped}%")
    })
}

fn clamp_limit(limit: Option<i64>, default: i64, max: i64) -> i64 {
    limit.unwrap_or(default).clamp(1, max)
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
struct OverviewParams {
    /// Optional start date for today (DD-MM-YYYY or RFC3339).
    today_start: Option<String>,
    /// Optional end date for today (DD-MM-YYYY or RFC3339).
    today_end: Option<String>,
    /// Optional start date for yesterday (DD-MM-YYYY or RFC3339).
    yesterday_start: Option<String>,
    /// Optional end date for yesterday (DD-MM-YYYY or RFC3339).
    yesterday_end: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ReportParams {
    /// Report identifier: business-overview, profit-loss, sales-trends, top-selling-items,
    /// demand-insights, menu-engineering, customer-insights, inventory-stock,
    /// staff-attendance, expenditures, purchases, peak-hours, order-types, discount-tax,
    /// category-sales, payment-modes.
    report_name: String,
    /// Optional start date (DD-MM-YYYY or RFC3339).
    from: Option<String>,
    /// Optional end date (DD-MM-YYYY or RFC3339).
    to: Option<String>,
    /// Optional period format: daily, weekly, monthly, or yearly.
    format: Option<String>,
    /// Optional item cap (1..50).
    limit: Option<i64>,
    /// Optional forecast horizon days (1..30) for demand-insights.
    forecast_days: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SearchRecordsParams {
    /// Text query (e.g. menu item name, SKU, customer name, phone, or OCR text extracted from an image).
    query: String,
    /// Optional scope: all, menu_categories, menu_items, customers, users, void_refund_logs.
    scope: Option<String>,
    /// Optional maximum number of matches (1..25).
    limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
struct InventoryStatusParams {
    /// Optional filter matching inventory item name or description.
    query: Option<String>,
    /// When true, only return items at/below min threshold or out of stock.
    only_low_stock: Option<bool>,
    /// Maximum items to return (1..50). Defaults to 20.
    limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
struct CustomerLoyaltyParams {
    /// Search by customer name, phone number, or email.
    query: Option<String>,
    /// Optional exact customer UUID hash_id.
    customer_hash_id: Option<Uuid>,
    /// Maximum customers to return (1..25). Defaults to 10.
    limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
struct OrdersInvoicesParams {
    /// Search by invoice number, customer name, phone, or table label.
    query: Option<String>,
    /// Optional exact order status filter (e.g. PENDING, PREPARING, COMPLETED, CANCELLED).
    status: Option<String>,
    /// When true, only return non-completed/non-cancelled live orders.
    only_open_orders: Option<bool>,
    /// Maximum records per section (1..25). Defaults to 10.
    limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
struct SyncStatusParams {
    /// Optional terminal/device identifier to inspect saved server sync cursors.
    device_id: Option<String>,
    /// Optional entity types filter (comma-separated, e.g. menu_items,orders,inventory).
    entity_types: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
struct PullSyncDeltaParams {
    /// Comma-separated entity types (e.g. menu_items,inventory,customers,orders,invoices).
    entity_types: Option<String>,
    /// ISO8601/RFC3339 timestamp cursor from the client's last sync.
    since_cursor: Option<String>,
    /// Optional tie-breaker row id for `since_cursor`.
    cursor_id: Option<i64>,
    /// Optional terminal/device identifier to consult saved cursor when `since_cursor` is omitted.
    device_id: Option<String>,
    /// Maximum records to return (1..200). Defaults to 100.
    limit: Option<i64>,
}

/// Stateless, read-only + sync-pull Model Context Protocol server for Coozy The Cafe.
#[derive(Clone)]
pub(super) struct CoozyMcpServer {
    state: AppState,
    tool_router: ToolRouter<Self>,
}

impl CoozyMcpServer {
    pub(super) fn new(state: AppState) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
        }
    }
}

#[tool_router]
impl CoozyMcpServer {
    #[tool(
        name = "get_global_business_overview",
        description = "Returns snapshot-consistent global today vs yesterday revenue, orders, COGS, expenses, net profit, and low/out-of-stock inventory counts across all terminals.",
        annotations(
            title = "Global Business Overview",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_global_business_overview(
        &self,
        McpExtension(parts): McpExtension<Parts>,
        Parameters(params): Parameters<OverviewParams>,
    ) -> Result<CallToolResult, McpError> {
        let actor = McpActor::from_parts(&parts)?;
        actor.require_permission("reports:read")?;
        let meta = meta_from_parts(&parts);

        let now = Utc::now();
        let today = now.date_naive();
        let yesterday = today - chrono::Duration::days(1);
        let eod = NaiveTime::from_hms_nano_opt(23, 59, 59, 999_999_999).expect("valid end of day");

        let today_start = match params
            .today_start
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            Some(raw) => parse_date_bound(raw, false, meta, "today_start")
                .map_err(|e| map_api_err(&self.state, e))?,
            None => DateTime::<Utc>::from_naive_utc_and_offset(today.and_time(NaiveTime::MIN), Utc),
        };
        let today_end = match params.today_end.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(raw) => parse_date_bound(raw, true, meta, "today_end")
                .map_err(|e| map_api_err(&self.state, e))?,
            None => DateTime::<Utc>::from_naive_utc_and_offset(today.and_time(eod), Utc),
        };
        let yesterday_start = match params
            .yesterday_start
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            Some(raw) => parse_date_bound(raw, false, meta, "yesterday_start")
                .map_err(|e| map_api_err(&self.state, e))?,
            None => {
                DateTime::<Utc>::from_naive_utc_and_offset(yesterday.and_time(NaiveTime::MIN), Utc)
            }
        };
        let yesterday_end = match params
            .yesterday_end
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            Some(raw) => parse_date_bound(raw, true, meta, "yesterday_end")
                .map_err(|e| map_api_err(&self.state, e))?,
            None => DateTime::<Utc>::from_naive_utc_and_offset(yesterday.and_time(eod), Utc),
        };

        let mut db = McpReadTx::begin(&self.state).await?;

        let today_inv = sqlx::query(
            r#"
            SELECT COUNT(*)::BIGINT AS today_orders,
                   COALESCE(SUM(net_payment_amount), 0) AS today_revenue
            FROM invoices
            WHERE cafe_id = $1 AND is_deleted = FALSE
              AND created_at >= $2 AND created_at <= $3
            "#,
        )
        .bind(actor.cafe_id)
        .bind(today_start)
        .bind(today_end)
        .fetch_one(&mut *db.tx)
        .await
        .map_err(|e| map_db_err(&self.state, "overview today invoices", e))?;

        let yesterday_revenue = round_2(decimal_to_f64(
            sqlx::query_scalar::<_, Option<Decimal>>(
                r#"
                SELECT COALESCE(SUM(net_payment_amount), 0)
                FROM invoices
                WHERE cafe_id = $1 AND is_deleted = FALSE
                  AND created_at >= $2 AND created_at <= $3
                "#,
            )
            .bind(actor.cafe_id)
            .bind(yesterday_start)
            .bind(yesterday_end)
            .fetch_one(&mut *db.tx)
            .await
            .map_err(|e| map_db_err(&self.state, "overview yesterday invoices", e))?,
        ));

        let today_cogs = round_2(decimal_to_f64(
            sqlx::query_scalar::<_, Option<Decimal>>(
                r#"
                SELECT COALESCE(SUM(ii.quantity * COALESCE(
                    NULLIF(oi.cost_price, 0),
                    mv.cost_price,
                    mi_direct.cost_price,
                    mi_var.cost_price,
                    0
                )), 0)
                FROM invoice_items ii
                INNER JOIN invoices i ON i.id = ii.invoice_id
                LEFT JOIN order_items oi ON oi.id = ii.order_item_id
                LEFT JOIN menu_items mi_direct ON mi_direct.id = COALESCE(oi.menu_item_id, oi.item_id, ii.item_id)
                LEFT JOIN menu_item_variations mv ON mv.id = oi.selected_variation_id
                LEFT JOIN menu_items mi_var ON mi_var.id = mv.menu_item_id
                WHERE i.cafe_id = $1 AND i.is_deleted = FALSE
                  AND i.created_at >= $2 AND i.created_at <= $3
                "#,
            )
            .bind(actor.cafe_id)
            .bind(today_start)
            .bind(today_end)
            .fetch_one(&mut *db.tx)
            .await
            .map_err(|e| map_db_err(&self.state, "overview today COGS", e))?,
        ));

        let exp_row = sqlx::query(
            r#"
            SELECT
                COALESCE(SUM(CASE WHEN type = 'INCOME' THEN amount ELSE 0 END), 0) AS other_income,
                COALESCE(SUM(CASE WHEN type = 'EXPENSE' THEN amount ELSE 0 END), 0) AS expenses
            FROM expenditures
            WHERE cafe_id = $1 AND is_deleted = FALSE
              AND date >= $2 AND date <= $3
            "#,
        )
        .bind(actor.cafe_id)
        .bind(today_start)
        .bind(today_end)
        .fetch_one(&mut *db.tx)
        .await
        .map_err(|e| map_db_err(&self.state, "overview expenditures", e))?;

        let stock_row = sqlx::query(
            r#"
            SELECT
                COUNT(*) FILTER (
                    WHERE inv.current_stock > 0
                      AND inv.current_stock <= COALESCE(st.min_threshold, 5)
                )::BIGINT AS low_stock_count,
                COUNT(*) FILTER (WHERE inv.current_stock <= 0)::BIGINT AS out_of_stock_count
            FROM inventory inv
            LEFT JOIN stock_thresholds st
                ON st.inventory_id = inv.id AND st.cafe_id = inv.cafe_id
            WHERE inv.cafe_id = $1 AND inv.is_enabled = TRUE
            "#,
        )
        .bind(actor.cafe_id)
        .fetch_one(&mut *db.tx)
        .await
        .map_err(|e| map_db_err(&self.state, "overview stock alerts", e))?;

        db.finish().await?;

        let today_orders: i64 = today_inv
            .try_get("today_orders")
            .map_err(|e| map_db_err(&self.state, "read today_orders", e))?;
        let today_revenue = round_2(decimal_to_f64(
            today_inv
                .try_get::<Option<Decimal>, _>("today_revenue")
                .map_err(|e| map_db_err(&self.state, "read today_revenue", e))?,
        ));
        let other_income = round_2(decimal_to_f64(
            exp_row
                .try_get::<Option<Decimal>, _>("other_income")
                .map_err(|e| map_db_err(&self.state, "read other_income", e))?,
        ));
        let today_expenses = round_2(decimal_to_f64(
            exp_row
                .try_get::<Option<Decimal>, _>("expenses")
                .map_err(|e| map_db_err(&self.state, "read expenses", e))?,
        ));
        let low_stock_count: i64 = stock_row
            .try_get("low_stock_count")
            .map_err(|e| map_db_err(&self.state, "read low_stock_count", e))?;
        let out_of_stock_count: i64 = stock_row
            .try_get("out_of_stock_count")
            .map_err(|e| map_db_err(&self.state, "read out_of_stock_count", e))?;

        let today_aov = if today_orders > 0 {
            round_2(today_revenue / today_orders as f64)
        } else {
            0.0
        };
        let today_net_profit = round_2(today_revenue + other_income - today_cogs - today_expenses);
        let revenue_change_pct = if yesterday_revenue > 0.0 {
            round_2(((today_revenue - yesterday_revenue) / yesterday_revenue) * 100.0)
        } else {
            0.0
        };

        json_tool_result(json!({
            "scope": "global_server_snapshot",
            "server_time": now,
            "today_orders": today_orders,
            "today_revenue": today_revenue,
            "yesterday_revenue": yesterday_revenue,
            "revenue_change_pct": revenue_change_pct,
            "today_aov": today_aov,
            "today_cogs": today_cogs,
            "today_other_income": other_income,
            "today_expenses": today_expenses,
            "today_net_profit": today_net_profit,
            "low_stock_count": low_stock_count,
            "out_of_stock_count": out_of_stock_count,
        }))
    }

    #[tool(
        name = "query_global_report",
        description = "Runs an authoritative global backend report (sales-trends, profit-loss, top-selling-items, demand-insights, menu-engineering, customer-insights, inventory-stock, staff-attendance, expenditures, purchases, peak-hours, order-types, discount-tax, category-sales, payment-modes).",
        annotations(
            title = "Query Global Analytics Report",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn query_global_report(
        &self,
        McpExtension(parts): McpExtension<Parts>,
        Parameters(params): Parameters<ReportParams>,
    ) -> Result<CallToolResult, McpError> {
        let actor = McpActor::from_parts(&parts)?;
        actor.require_permission("reports:read")?;
        let meta = meta_from_parts(&parts);

        let report_name = params.report_name.trim().to_ascii_lowercase();
        let query = ReportQuery {
            from: params.from,
            to: params.to,
            limit: Some(clamp_limit(params.limit, 20, MCP_MAX_LIMIT)),
            forecast_days: params.forecast_days.map(|d| d.clamp(1, 30)),
            format: params.format,
            ..Default::default()
        };
        enforce_max_report_days(&query, self.state.max_report_days, meta)
            .map_err(|e| map_api_err(&self.state, e))?;

        if self.state.db_breaker().allow_request().is_err() {
            return Err(McpError::internal_error(
                "Database circuit breaker is open; retry shortly.",
                None,
            ));
        }
        let _permit = tokio::time::timeout(
            MCP_DB_ACQUIRE_TIMEOUT,
            self.state.mcp_db_semaphore().acquire(),
        )
        .await
        .map_err(|_| McpError::internal_error("Database busy; please retry shortly.", None))?
        .map_err(|_| McpError::internal_error("MCP concurrency gate closed.", None))?;

        let value = match report_name.as_str() {
            "top-selling-items" => reports::top_selling_items_report(
                self.state.pool(),
                &actor.auth_context,
                &query,
                meta,
            )
            .await
            .map_err(|e| map_api_err(&self.state, e))?,
            "demand-insights" => reports::demand_insights_report(
                self.state.pool(),
                &actor.auth_context,
                &query,
                meta,
            )
            .await
            .map_err(|e| map_api_err(&self.state, e))?,
            other => reports::analytics::handle_report(
                self.state.pool(),
                &actor.auth_context,
                other,
                &query,
                self.state.max_report_days,
                meta,
            )
            .await
            .map_err(|e| map_api_err(&self.state, e))?
            .ok_or_else(|| {
                McpError::invalid_params(format!("Unknown report_name `{other}`."), None)
            })?,
        };

        self.state.db_breaker().record_success();
        json_tool_result(json!({
            "report_name": report_name,
            "data": value,
        }))
    }

    #[tool(
        name = "search_global_records",
        description = "Searches the global server catalog, customers, users, and void/refund logs (useful when local DB lacks records or when matching text/items extracted from an image).",
        annotations(
            title = "Search Global Cafe Records",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn search_global_records(
        &self,
        McpExtension(parts): McpExtension<Parts>,
        Parameters(params): Parameters<SearchRecordsParams>,
    ) -> Result<CallToolResult, McpError> {
        let actor = McpActor::from_parts(&parts)?;
        let meta = meta_from_parts(&parts);

        if self.state.db_breaker().allow_request().is_err() {
            return Err(McpError::internal_error(
                "Database circuit breaker is open; retry shortly.",
                None,
            ));
        }
        let _permit = tokio::time::timeout(
            MCP_DB_ACQUIRE_TIMEOUT,
            self.state.mcp_db_semaphore().acquire(),
        )
        .await
        .map_err(|_| McpError::internal_error("Database busy; please retry shortly.", None))?
        .map_err(|_| McpError::internal_error("MCP concurrency gate closed.", None))?;

        let backend = PostgresSearchBackend {
            pool: self.state.pool(),
            redis: self.state.redis(),
        };
        let response = search::execute_suggestions(
            &backend,
            &self.state.search,
            &actor.auth_context,
            SuggestionQuery {
                q: Some(params.query),
                scope: params.scope,
                limit: Some(clamp_limit(params.limit, 10, 25)),
            },
            meta,
        )
        .await
        .map_err(|e| map_api_err(&self.state, e))?;

        self.state.db_breaker().record_success();
        json_tool_result(
            serde_json::to_value(response)
                .map_err(|e| McpError::internal_error(e.to_string(), None))?,
        )
    }

    #[tool(
        name = "get_global_inventory_status",
        description = "Returns live global inventory stock levels, reorder thresholds, and active stock alerts across all terminals.",
        annotations(
            title = "Global Inventory & Stock Alerts",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_global_inventory_status(
        &self,
        McpExtension(parts): McpExtension<Parts>,
        Parameters(params): Parameters<InventoryStatusParams>,
    ) -> Result<CallToolResult, McpError> {
        let actor = McpActor::from_parts(&parts)?;
        actor.require_permission("inventory:read")?;

        let limit = clamp_limit(params.limit, MCP_DEFAULT_LIMIT, MCP_MAX_LIMIT);
        let only_low = params.only_low_stock.unwrap_or(false);
        let like_filter = sanitize_like_query(params.query.as_deref());

        let mut db = McpReadTx::begin(&self.state).await?;

        let items_rows = sqlx::query(
            r#"
            SELECT i.hash_id, i.name, i.short_description, i.purchase_unit,
                   i.current_stock, i.cost_per_unit,
                   COALESCE(st.min_threshold, 5) AS min_threshold,
                   st.reorder_quantity, st.preferred_supplier, i.updated_at
            FROM inventory i
            LEFT JOIN stock_thresholds st
                ON st.inventory_id = i.id AND st.cafe_id = i.cafe_id
            WHERE i.cafe_id = $1
              AND i.is_enabled = TRUE
              AND ($2::text IS NULL OR i.name ILIKE $2 ESCAPE '\' OR COALESCE(i.short_description, '') ILIKE $2 ESCAPE '\')
              AND ($3::boolean = FALSE OR i.current_stock <= COALESCE(st.min_threshold, 5))
            ORDER BY (i.current_stock - COALESCE(st.min_threshold, 5)) ASC, i.name ASC
            LIMIT $4
            "#,
        )
        .bind(actor.cafe_id)
        .bind(&like_filter)
        .bind(only_low)
        .bind(limit)
        .fetch_all(&mut *db.tx)
        .await
        .map_err(|e| map_db_err(&self.state, "inventory items", e))?;

        let alerts_rows = sqlx::query(
            r#"
            SELECT hash_id, inventory_name, current_stock, min_threshold, purchase_unit,
                   severity, status, created_date, remarks
            FROM stock_alerts
            WHERE cafe_id = $1
              AND status IN ('ACTIVE', 'ACKNOWLEDGED')
            ORDER BY created_date DESC, id DESC
            LIMIT 25
            "#,
        )
        .bind(actor.cafe_id)
        .fetch_all(&mut *db.tx)
        .await
        .map_err(|e| map_db_err(&self.state, "stock alerts", e))?;

        db.finish().await?;

        let items: Vec<Value> = items_rows
            .iter()
            .map(|row| {
                let stock = decimal_to_f64(row.try_get::<Option<Decimal>, _>("current_stock")?);
                let threshold = decimal_to_f64(row.try_get::<Option<Decimal>, _>("min_threshold")?);
                Ok(json!({
                    "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                    "name": row.try_get::<String, _>("name")?,
                    "short_description": row.try_get::<Option<String>, _>("short_description")?,
                    "purchase_unit": row.try_get::<String, _>("purchase_unit")?,
                    "current_stock": round_2(stock),
                    "min_threshold": round_2(threshold),
                    "deficit": round_2((threshold - stock).max(0.0)),
                    "cost_per_unit": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("cost_per_unit")?)),
                    "reorder_quantity": row.try_get::<Option<Decimal>, _>("reorder_quantity")?.and_then(|d| d.to_f64()).map(round_2),
                    "preferred_supplier": row.try_get::<Option<String>, _>("preferred_supplier")?,
                    "updated_at": row.try_get::<DateTime<Utc>, _>("updated_at")?,
                }))
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(|e| map_db_err(&self.state, "map inventory rows", e))?;

        let alerts: Vec<Value> = alerts_rows
            .iter()
            .map(|row| {
                Ok(json!({
                    "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                    "inventory_name": row.try_get::<String, _>("inventory_name")?,
                    "current_stock": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("current_stock")?)),
                    "min_threshold": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("min_threshold")?)),
                    "purchase_unit": row.try_get::<String, _>("purchase_unit")?,
                    "severity": row.try_get::<String, _>("severity")?,
                    "status": row.try_get::<String, _>("status")?,
                    "created_date": row.try_get::<DateTime<Utc>, _>("created_date")?,
                    "remarks": row.try_get::<Option<String>, _>("remarks")?,
                }))
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(|e| map_db_err(&self.state, "map stock alert rows", e))?;

        json_tool_result(json!({
            "items_count": items.len(),
            "items": items,
            "active_alerts_count": alerts.len(),
            "active_alerts": alerts,
        }))
    }

    #[tool(
        name = "get_global_customer_loyalty",
        description = "Looks up global customer profiles, loyalty points balance, tier, total spend, and visit history across terminals.",
        annotations(
            title = "Global Customer & Loyalty Lookup",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_global_customer_loyalty(
        &self,
        McpExtension(parts): McpExtension<Parts>,
        Parameters(params): Parameters<CustomerLoyaltyParams>,
    ) -> Result<CallToolResult, McpError> {
        let actor = McpActor::from_parts(&parts)?;
        actor.require_permission("customers:read")?;

        let limit = clamp_limit(params.limit, 10, 25);
        let like_filter = sanitize_like_query(params.query.as_deref());

        let mut db = McpReadTx::begin(&self.state).await?;

        let rows = sqlx::query(
            r#"
            SELECT c.hash_id, c.name, c.phone_number, c.iso_code, c.email, c.updated_at,
                   cl.points_balance, cl.lifetime_points_earned, cl.lifetime_points_redeemed,
                   cl.tier, cl.total_spent, cl.total_visits, cl.last_visit_date
            FROM customers c
            LEFT JOIN customer_loyalty cl
                ON cl.customer_id = c.id AND cl.cafe_id = c.cafe_id
            WHERE c.cafe_id = $1
              AND c.is_deleted = FALSE
              AND ($2::uuid IS NULL OR c.hash_id = $2)
              AND (
                  $3::text IS NULL
                  OR c.name ILIKE $3 ESCAPE '\'
                  OR COALESCE(c.phone_number, '') ILIKE $3 ESCAPE '\'
                  OR COALESCE(c.email, '') ILIKE $3 ESCAPE '\'
              )
            ORDER BY COALESCE(cl.total_spent, 0) DESC, c.updated_at DESC
            LIMIT $4
            "#,
        )
        .bind(actor.cafe_id)
        .bind(params.customer_hash_id)
        .bind(&like_filter)
        .bind(limit)
        .fetch_all(&mut *db.tx)
        .await
        .map_err(|e| map_db_err(&self.state, "customer loyalty lookup", e))?;

        db.finish().await?;

        let customers: Vec<Value> = rows
            .iter()
            .map(|row| {
                Ok(json!({
                    "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                    "name": row.try_get::<String, _>("name")?,
                    "phone_number": row.try_get::<Option<String>, _>("phone_number")?,
                    "iso_code": row.try_get::<Option<String>, _>("iso_code")?,
                    "email": row.try_get::<Option<String>, _>("email")?,
                    "points_balance": row.try_get::<Option<i64>, _>("points_balance")?.unwrap_or(0),
                    "lifetime_points_earned": row.try_get::<Option<i64>, _>("lifetime_points_earned")?.unwrap_or(0),
                    "lifetime_points_redeemed": row.try_get::<Option<i64>, _>("lifetime_points_redeemed")?.unwrap_or(0),
                    "tier": row.try_get::<Option<String>, _>("tier")?,
                    "total_spent": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_spent")?)),
                    "total_visits": row.try_get::<Option<i64>, _>("total_visits")?.unwrap_or(0),
                    "last_visit_date": row.try_get::<Option<DateTime<Utc>>, _>("last_visit_date")?,
                    "updated_at": row.try_get::<DateTime<Utc>, _>("updated_at")?,
                }))
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(|e| map_db_err(&self.state, "map customer loyalty rows", e))?;

        json_tool_result(json!({
            "count": customers.len(),
            "customers": customers,
        }))
    }

    #[tool(
        name = "get_global_orders_and_invoices",
        description = "Queries global orders and invoices across terminals (helpful when matching receipt/invoice numbers or customer orders from an image or cross-terminal sync).",
        annotations(
            title = "Global Orders & Invoices",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_global_orders_and_invoices(
        &self,
        McpExtension(parts): McpExtension<Parts>,
        Parameters(params): Parameters<OrdersInvoicesParams>,
    ) -> Result<CallToolResult, McpError> {
        let actor = McpActor::from_parts(&parts)?;
        let can_orders = actor.auth_context.has_permission("orders:read");
        let can_invoices = actor.auth_context.has_permission("invoices:read");
        if !can_orders && !can_invoices {
            return Err(McpError::invalid_request(
                "Insufficient permissions: `orders:read` or `invoices:read` is required.",
                None,
            ));
        }

        let limit = clamp_limit(params.limit, 10, 25);
        let like_filter = sanitize_like_query(params.query.as_deref());
        let status_filter = params
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase());
        let only_open = params.only_open_orders.unwrap_or(false);

        let mut db = McpReadTx::begin(&self.state).await?;

        let orders = if can_orders {
            let rows = sqlx::query(
                r#"
                SELECT hash_id, table_name_text, customer_name, phone_number,
                       order_type, status, grand_total, placed_at, updated_at
                FROM orders
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND ($2::text IS NULL OR status = $2)
                  AND ($3::boolean = FALSE OR status NOT IN ('COMPLETED', 'CANCELLED'))
                  AND (
                      $4::text IS NULL
                      OR COALESCE(table_name_text, '') ILIKE $4 ESCAPE '\'
                      OR COALESCE(customer_name, '') ILIKE $4 ESCAPE '\'
                      OR COALESCE(phone_number, '') ILIKE $4 ESCAPE '\'
                      OR hash_id::text ILIKE $4 ESCAPE '\'
                  )
                ORDER BY updated_at DESC, id DESC
                LIMIT $5
                "#,
            )
            .bind(actor.cafe_id)
            .bind(&status_filter)
            .bind(only_open)
            .bind(&like_filter)
            .bind(limit)
            .fetch_all(&mut *db.tx)
            .await
            .map_err(|e| map_db_err(&self.state, "global orders", e))?;

            rows.iter()
                .map(|row| {
                    Ok(json!({
                        "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                        "table_name": row.try_get::<Option<String>, _>("table_name_text")?,
                        "customer_name": row.try_get::<Option<String>, _>("customer_name")?,
                        "phone_number": row.try_get::<Option<String>, _>("phone_number")?,
                        "order_type": row.try_get::<String, _>("order_type")?,
                        "status": row.try_get::<String, _>("status")?,
                        "grand_total": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("grand_total")?)),
                        "placed_at": row.try_get::<Option<DateTime<Utc>>, _>("placed_at")?,
                        "updated_at": row.try_get::<DateTime<Utc>, _>("updated_at")?,
                    }))
                })
                .collect::<Result<Vec<Value>, sqlx::Error>>()
                .map_err(|e| map_db_err(&self.state, "map global orders", e))?
        } else {
            Vec::new()
        };

        let invoices = if can_invoices && !only_open {
            let rows = sqlx::query(
                r#"
                SELECT hash_id, invoice_number, customer_name, phone_number,
                       payment_method_name, net_payment_amount, record_amount_paid,
                       tip_amount, created_at, updated_at
                FROM invoices
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND (
                      $2::text IS NULL
                      OR invoice_number ILIKE $2 ESCAPE '\'
                      OR COALESCE(customer_name, '') ILIKE $2 ESCAPE '\'
                      OR COALESCE(phone_number, '') ILIKE $2 ESCAPE '\'
                      OR hash_id::text ILIKE $2 ESCAPE '\'
                  )
                ORDER BY created_at DESC, id DESC
                LIMIT $3
                "#,
            )
            .bind(actor.cafe_id)
            .bind(&like_filter)
            .bind(limit)
            .fetch_all(&mut *db.tx)
            .await
            .map_err(|e| map_db_err(&self.state, "global invoices", e))?;

            rows.iter()
                .map(|row| {
                    Ok(json!({
                        "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                        "invoice_number": row.try_get::<String, _>("invoice_number")?,
                        "customer_name": row.try_get::<Option<String>, _>("customer_name")?,
                        "phone_number": row.try_get::<Option<String>, _>("phone_number")?,
                        "payment_method": row.try_get::<Option<String>, _>("payment_method_name")?,
                        "net_payment_amount": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("net_payment_amount")?)),
                        "amount_paid": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("record_amount_paid")?)),
                        "tip_amount": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("tip_amount")?)),
                        "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?,
                        "updated_at": row.try_get::<DateTime<Utc>, _>("updated_at")?,
                    }))
                })
                .collect::<Result<Vec<Value>, sqlx::Error>>()
                .map_err(|e| map_db_err(&self.state, "map global invoices", e))?
        } else {
            Vec::new()
        };

        db.finish().await?;

        json_tool_result(json!({
            "orders_count": orders.len(),
            "orders": orders,
            "invoices_count": invoices.len(),
            "invoices": invoices,
        }))
    }

    #[tool(
        name = "get_global_sync_status",
        description = "Inspects global synchronization freshness: server timestamp, unresolved sync conflicts, recent tombstones, and saved per-entity cursors for a terminal device.",
        annotations(
            title = "Global Sync Status & Conflicts",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_global_sync_status(
        &self,
        McpExtension(parts): McpExtension<Parts>,
        Parameters(params): Parameters<SyncStatusParams>,
    ) -> Result<CallToolResult, McpError> {
        let actor = McpActor::from_parts(&parts)?;
        let meta = meta_from_parts(&parts);
        require_sync_permission(&actor.auth_context, "sync:read", meta)
            .map_err(|e| map_api_err(&self.state, e))?;

        let mut requested: Vec<String> = Vec::new();
        if let Some(ref multi) = params.entity_types {
            for raw in multi.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                requested.push(normalize_entity_type(raw).to_owned());
            }
        }

        let mut db = McpReadTx::begin(&self.state).await?;

        let open_conflicts_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)::BIGINT FROM sync_conflicts WHERE cafe_id = $1 AND conflict_state = 'open'",
        )
        .bind(actor.cafe_id)
        .fetch_one(&mut *db.tx)
        .await
        .map_err(|e| map_db_err(&self.state, "count open sync conflicts", e))?;

        let tombstone_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM sync_tombstones WHERE cafe_id = $1")
                .bind(actor.cafe_id)
                .fetch_one(&mut *db.tx)
                .await
                .map_err(|e| map_db_err(&self.state, "count sync tombstones", e))?;

        let recent_conflicts_rows = sqlx::query(
            r#"
            SELECT sc.id, sd.device_id AS device_name, sc.entity_type, sc.record_hash_id,
                   sc.conflict_state, sc.created_at
            FROM sync_conflicts sc
            LEFT JOIN sync_devices sd ON sd.id = sc.device_id
            WHERE sc.cafe_id = $1 AND sc.conflict_state = 'open'
            ORDER BY sc.created_at DESC, sc.id DESC
            LIMIT 10
            "#,
        )
        .bind(actor.cafe_id)
        .fetch_all(&mut *db.tx)
        .await
        .map_err(|e| map_db_err(&self.state, "list open sync conflicts", e))?;

        let mut device_cursors = serde_json::Map::new();
        if let Some(raw_device) = params
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let cursor_rows = sqlx::query(
                r#"
                SELECT sc.entity_type, sc.last_synced_at, sc.last_synced_id
                FROM sync_cursors sc
                JOIN sync_devices sd ON sd.id = sc.device_id
                WHERE sc.cafe_id = $1 AND sd.cafe_id = $1 AND sd.device_id = $2
                ORDER BY sc.entity_type ASC
                "#,
            )
            .bind(actor.cafe_id)
            .bind(raw_device)
            .fetch_all(&mut *db.tx)
            .await
            .map_err(|e| map_db_err(&self.state, "read device sync cursors", e))?;

            for row in cursor_rows {
                let entity_type: String = row
                    .try_get("entity_type")
                    .map_err(|e| map_db_err(&self.state, "read cursor entity_type", e))?;
                if !requested.is_empty() && !requested.iter().any(|r| r == &entity_type) {
                    continue;
                }
                let last_synced_at: DateTime<Utc> = row
                    .try_get("last_synced_at")
                    .map_err(|e| map_db_err(&self.state, "read cursor last_synced_at", e))?;
                let last_synced_id: i64 = row
                    .try_get("last_synced_id")
                    .map_err(|e| map_db_err(&self.state, "read cursor last_synced_id", e))?;
                device_cursors.insert(
                    entity_type,
                    json!({
                        "last_synced_at": last_synced_at,
                        "last_synced_id": last_synced_id,
                    }),
                );
            }
        }

        db.finish().await?;

        let open_conflicts: Vec<Value> = recent_conflicts_rows
            .iter()
            .map(|row| {
                Ok(json!({
                    "id": row.try_get::<i64, _>("id")?,
                    "device_id": row.try_get::<Option<String>, _>("device_name")?,
                    "entity_type": row.try_get::<String, _>("entity_type")?,
                    "record_hash_id": row.try_get::<Uuid, _>("record_hash_id")?,
                    "conflict_state": row.try_get::<String, _>("conflict_state")?,
                    "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?,
                }))
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(|e| map_db_err(&self.state, "map conflict rows", e))?;

        json_tool_result(json!({
            "server_time": Utc::now(),
            "open_conflicts_count": open_conflicts_count,
            "open_conflicts": open_conflicts,
            "total_tombstones": tombstone_count,
            "device_cursors": Value::Object(device_cursors),
        }))
    }

    #[tool(
        name = "pull_sync_delta",
        description = "Pulls a snapshot-consistent incremental delta of modified records and tombstones from the global server so the Flutter app can sync unobtainable/stale data without race conditions.",
        annotations(
            title = "Pull Global Sync Delta",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn pull_sync_delta(
        &self,
        McpExtension(parts): McpExtension<Parts>,
        Parameters(params): Parameters<PullSyncDeltaParams>,
    ) -> Result<CallToolResult, McpError> {
        let actor = McpActor::from_parts(&parts)?;
        let meta = meta_from_parts(&parts);
        require_sync_permission(&actor.auth_context, "sync:read", meta)
            .map_err(|e| map_api_err(&self.state, e))?;

        let limit = clamp_limit(params.limit, 100, MCP_MAX_SYNC_DELTA_LIMIT);
        let epoch = DateTime::<Utc>::from_timestamp(0, 0).unwrap_or_else(Utc::now);

        let explicit_cursor = match params
            .since_cursor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(
                parse_date_bound(raw, false, meta, "since_cursor")
                    .map_err(|e| map_api_err(&self.state, e))?,
            ),
            None => None,
        };

        let mut requested: Vec<String> = Vec::new();
        if let Some(ref multi) = params.entity_types {
            for raw in multi.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                requested.push(normalize_entity_type(raw).to_owned());
            }
        }

        let specs: Vec<_> = PULL_ENTITY_SPECS
            .iter()
            .filter(|spec| {
                has_pull_permission(&actor.auth_context, spec.permission)
                    && (requested.is_empty() || requested.iter().any(|r| r == spec.entity_type))
            })
            .collect();

        let mut db = McpReadTx::begin(&self.state).await?;

        let mut saved_cursors: std::collections::HashMap<String, (DateTime<Utc>, i64)> =
            std::collections::HashMap::new();
        if explicit_cursor.is_none()
            && let Some(raw_device) = params
                .device_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let cursor_rows = sqlx::query(
                r#"
                SELECT sc.entity_type, sc.last_synced_at, sc.last_synced_id
                FROM sync_cursors sc
                JOIN sync_devices sd ON sd.id = sc.device_id
                WHERE sc.cafe_id = $1 AND sd.cafe_id = $1 AND sd.device_id = $2
                "#,
            )
            .bind(actor.cafe_id)
            .bind(raw_device)
            .fetch_all(&mut *db.tx)
            .await
            .map_err(|e| map_db_err(&self.state, "read saved cursors", e))?;

            for row in cursor_rows {
                let et: String = row
                    .try_get("entity_type")
                    .map_err(|e| map_db_err(&self.state, "read entity_type", e))?;
                let at: DateTime<Utc> = row
                    .try_get("last_synced_at")
                    .map_err(|e| map_db_err(&self.state, "read last_synced_at", e))?;
                let id: i64 = row
                    .try_get("last_synced_id")
                    .map_err(|e| map_db_err(&self.state, "read last_synced_id", e))?;
                saved_cursors.insert(et, (at, id));
            }
        }

        struct DeltaItem {
            id: i64,
            entity_type: &'static str,
            record_hash_id: Option<Uuid>,
            payload: Value,
            sync_ts: DateTime<Utc>,
        }

        let mut all_changes: Vec<DeltaItem> = Vec::new();
        let per_table_fetch = limit + 1;
        let mut min_since_for_tombstones: Option<DateTime<Utc>> = None;

        for spec in &specs {
            let (since_ts, since_id) = if let Some(explicit) = explicit_cursor {
                (explicit, params.cursor_id.unwrap_or(0))
            } else if let Some(&(ts, id)) = saved_cursors.get(spec.entity_type) {
                (ts, id)
            } else {
                (epoch, 0)
            };
            min_since_for_tombstones = Some(match min_since_for_tombstones {
                Some(prev) => prev.min(since_ts),
                None => since_ts,
            });

            let sql = format!(
                r#"
                SELECT id, record_hash_id, _sync_ts, row_to_json(row_data)::jsonb AS row_json
                FROM (
                    SELECT {hash_select} AS record_hash_id, {ts_expr} AS _sync_ts, {select_cols}
                    FROM {from_clause}
                ) row_data
                WHERE _sync_ts > $2 OR (_sync_ts = $2 AND id > $3)
                ORDER BY _sync_ts ASC, id ASC
                LIMIT $4
                "#,
                hash_select = spec.hash_select,
                ts_expr = spec.ts_expr,
                select_cols = spec.select_cols,
                from_clause = spec.from_clause,
            );
            let rows = sqlx::query(&sql)
                .bind(actor.cafe_id)
                .bind(since_ts)
                .bind(since_id)
                .bind(per_table_fetch)
                .fetch_all(&mut *db.tx)
                .await
                .map_err(|e| map_db_err(&self.state, "pull sync entity", e))?;

            for row in rows {
                all_changes.push(DeltaItem {
                    id: row
                        .try_get("id")
                        .map_err(|e| map_db_err(&self.state, "read delta id", e))?,
                    entity_type: spec.entity_type,
                    record_hash_id: row
                        .try_get("record_hash_id")
                        .map_err(|e| map_db_err(&self.state, "read delta hash_id", e))?,
                    sync_ts: row
                        .try_get("_sync_ts")
                        .map_err(|e| map_db_err(&self.state, "read delta sync_ts", e))?,
                    payload: transform_snapshot_row(
                        row.try_get("row_json")
                            .map_err(|e| map_db_err(&self.state, "read delta row_json", e))?,
                    ),
                });
            }
        }

        all_changes.sort_by(|a, b| {
            a.sync_ts
                .cmp(&b.sync_ts)
                .then_with(|| a.entity_type.cmp(b.entity_type))
                .then_with(|| a.id.cmp(&b.id))
        });
        let has_more = (all_changes.len() as i64) > limit;
        if has_more {
            all_changes.truncate(limit as usize);
        }

        let tombstone_since = min_since_for_tombstones
            .or(explicit_cursor)
            .unwrap_or(epoch);
        let tombstones = if requested.is_empty() {
            sqlx::query(
                r#"
                SELECT entity_type, record_hash_id, deleted_at
                FROM sync_tombstones
                WHERE cafe_id = $1 AND deleted_at > $2
                ORDER BY deleted_at ASC, id ASC
                LIMIT 200
                "#,
            )
            .bind(actor.cafe_id)
            .bind(tombstone_since)
            .fetch_all(&mut *db.tx)
            .await
            .map_err(|e| map_db_err(&self.state, "pull tombstones", e))?
        } else {
            sqlx::query(
                r#"
                SELECT entity_type, record_hash_id, deleted_at
                FROM sync_tombstones
                WHERE cafe_id = $1 AND deleted_at > $2 AND entity_type = ANY($3)
                ORDER BY deleted_at ASC, id ASC
                LIMIT 200
                "#,
            )
            .bind(actor.cafe_id)
            .bind(tombstone_since)
            .bind(&requested)
            .fetch_all(&mut *db.tx)
            .await
            .map_err(|e| map_db_err(&self.state, "pull filtered tombstones", e))?
        };

        db.finish().await?;

        let tombstone_items: Vec<Value> = tombstones
            .iter()
            .map(|row| {
                Ok(json!({
                    "entity_type": row.try_get::<String, _>("entity_type")?,
                    "record_hash_id": row.try_get::<Uuid, _>("record_hash_id")?,
                    "deleted_at": row.try_get::<DateTime<Utc>, _>("deleted_at")?,
                }))
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(|e| map_db_err(&self.state, "map tombstones", e))?;

        let mut per_entity_max: BTreeMap<&'static str, (DateTime<Utc>, i64)> = BTreeMap::new();
        for item in &all_changes {
            per_entity_max
                .entry(item.entity_type)
                .and_modify(|entry| {
                    if (item.sync_ts, item.id) > *entry {
                        *entry = (item.sync_ts, item.id);
                    }
                })
                .or_insert((item.sync_ts, item.id));
        }

        let now = Utc::now();
        let (next_cursor, next_cursor_id) = all_changes
            .last()
            .map(|last| (last.sync_ts, last.id))
            .unwrap_or((explicit_cursor.unwrap_or(now), 0));

        let items: Vec<Value> = all_changes
            .into_iter()
            .map(|row| {
                json!({
                    "id": row.id,
                    "entity_type": row.entity_type,
                    "operation": "UPSERT",
                    "record_hash_id": row.record_hash_id,
                    "payload": row.payload,
                    "updated_at": row.sync_ts,
                })
            })
            .collect();

        json_tool_result(json!({
            "items": items,
            "tombstones": tombstone_items,
            "has_more": has_more,
            "cursor": next_cursor,
            "next_cursor_id": next_cursor_id,
            "entity_cursors": per_entity_max
                .into_iter()
                .map(|(k, (ts, id))| (k.to_owned(), json!({ "last_synced_at": ts, "last_synced_id": id })))
                .collect::<serde_json::Map<String, Value>>(),
            "server_time": now,
        }))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for CoozyMcpServer {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .build();
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new(
                "coozy-backend-mcp",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Read-only + sync-pull MCP server for Coozy The Cafe. All queries are tenant-scoped and executed under bounded MVCC read snapshots so local clients can fetch unobtainable global data and stay synced without database race conditions.",
            )
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let _parts = context
            .extensions
            .get::<Parts>()
            .ok_or_else(|| McpError::invalid_request("Missing HTTP request context", None))?;
        let resources = vec![
            Resource::new("coozy://cafe/capabilities", "capabilities")
                .with_title("Coozy Backend MCP Capabilities")
                .with_description(
                    "Active cafe context, safety bounds, and concurrency pool configuration.",
                )
                .with_mime_type("application/json"),
            Resource::new("coozy://cafe/sync-entities", "sync-entities")
                .with_title("Supported Sync Entity Types")
                .with_description("List of global entity types available via pull_sync_delta.")
                .with_mime_type("application/json"),
        ];
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let parts = context
            .extensions
            .get::<Parts>()
            .ok_or_else(|| McpError::invalid_request("Missing HTTP request context", None))?;
        let actor = McpActor::from_parts(parts)?;

        let payload = match request.uri.as_str() {
            "coozy://cafe/capabilities" => json!({
                "cafe_id": actor.cafe_id,
                "user_id": actor.user_id,
                "is_api_key": actor.is_api_key,
                "api_key_public_id": actor.api_key_public_id,
                "db_max_connections": self.state.database_max_connections(),
                "mcp_concurrency_permits": (self.state.database_max_connections().saturating_sub(2)).max(1),
                "statement_timeout_ms": MCP_STATEMENT_TIMEOUT_MS,
                "isolation_level": "REPEATABLE READ READ ONLY",
            }),
            "coozy://cafe/sync-entities" => {
                let entities: Vec<Value> = PULL_ENTITY_SPECS
                    .iter()
                    .map(|spec| {
                        json!({
                            "entity_type": spec.entity_type,
                            "required_permission": spec.permission,
                            "permitted": has_pull_permission(&actor.auth_context, spec.permission),
                        })
                    })
                    .collect();
                json!({ "entities": entities })
            }
            _ => {
                return Err(McpError::resource_not_found(
                    format!("Unknown resource URI: {}", request.uri),
                    None,
                ));
            }
        };

        let text = serde_json::to_string_pretty(&payload)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(ReadResourceResult::new(vec![
            ResourceContents::text(text, request.uri).with_mime_type("application/json"),
        ])
        .into())
    }
}

async fn authenticate_mcp(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let meta = request
        .extensions()
        .get::<RequestMeta>()
        .copied()
        .unwrap_or(RequestMeta {
            transaction_id: Uuid::new_v4(),
        });

    if request.headers().contains_key(header::AUTHORIZATION) {
        return authenticate(State(state), request, next).await;
    }
    if request.headers().contains_key("x-api-key") {
        return authenticate_api_key(State(state), request, next).await;
    }
    ApiError::unauthenticated(meta).into_response()
}

pub fn routes(state: AppState) -> Router<AppState> {
    let mcp_state = state.clone();
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .disable_allowed_hosts()
        .disable_allowed_origins();

    let service: StreamableHttpService<CoozyMcpServer, NeverSessionManager> =
        StreamableHttpService::new(
            move || Ok(CoozyMcpServer::new(mcp_state.clone())),
            Arc::new(NeverSessionManager::default()),
            config,
        );

    Router::new()
        .route("/api/v1/mcp", any_service(service))
        .route_layer(middleware::from_fn_with_state(state, authenticate_mcp))
}

#[cfg(test)]
mod tests {
    use axum::{body::to_bytes, http::Method};
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;

    use super::*;
    use crate::{config::RateLimitConfig, security::TokenService};

    fn test_state() -> AppState {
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
        AppState::new(pool, redis, tokens, RateLimitConfig::default(), Vec::new())
    }

    fn stateless_mcp_router(state: AppState, inject_auth: Option<AuthContext>) -> Router {
        let mcp_state = state.clone();
        let config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .disable_allowed_hosts()
            .disable_allowed_origins();
        let service: StreamableHttpService<CoozyMcpServer, NeverSessionManager> =
            StreamableHttpService::new(
                move || Ok(CoozyMcpServer::new(mcp_state.clone())),
                Arc::new(NeverSessionManager::default()),
                config,
            );
        Router::new()
            .route("/api/v1/mcp", any_service(service))
            .layer(middleware::from_fn(
                move |mut req: Request<Body>, next: Next| {
                    let auth = inject_auth.clone();
                    async move {
                        req.extensions_mut().insert(RequestMeta {
                            transaction_id: Uuid::new_v4(),
                        });
                        if let Some(auth) = auth {
                            req.extensions_mut().insert(auth);
                        }
                        next.run(req).await
                    }
                },
            ))
    }

    #[tokio::test]
    async fn mcp_route_rejects_unauthenticated_requests() {
        let state = test_state();
        let app =
            routes(state.clone())
                .with_state(state.clone())
                .layer(middleware::from_fn_with_state(
                    state,
                    crate::http::request_context,
                ));

        let response = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
                    ))
                    .expect("valid request"),
            )
            .await
            .expect("router should respond");

        assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn mcp_stateless_initialize_tools_and_resources_work_without_sessions() {
        let state = test_state();
        let auth = AuthContext::for_test(
            7,
            &["owner"],
            &[
                "reports:read",
                "sync:read",
                "inventory:read",
                "customers:read",
            ],
        );
        let app = stateless_mcp_router(state, Some(auth));

        // 1. Initialize
        let init_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .body(Body::from(
                        r#"{
                            "jsonrpc": "2.0",
                            "id": 1,
                            "method": "initialize",
                            "params": {
                                "protocolVersion": "2025-06-18",
                                "capabilities": {},
                                "clientInfo": { "name": "test-client", "version": "1.0.0" }
                            }
                        }"#,
                    ))
                    .expect("valid init request"),
            )
            .await
            .expect("init response");
        assert_eq!(init_res.status(), axum::http::StatusCode::OK);
        let init_body = to_bytes(init_res.into_body(), 16_384)
            .await
            .expect("init body");
        let init_json: Value = serde_json::from_slice(&init_body).expect("init json");
        assert_eq!(
            init_json["result"]["serverInfo"]["name"],
            "coozy-backend-mcp"
        );

        // 1b. Initialized notification (202 Accepted)
        let notif_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-06-18")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                    ))
                    .expect("valid initialized notification"),
            )
            .await
            .expect("notification response");
        assert_eq!(notif_res.status(), axum::http::StatusCode::ACCEPTED);

        // 2. List tools
        let tools_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-06-18")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
                    ))
                    .expect("valid tools/list request"),
            )
            .await
            .expect("tools/list response");
        assert_eq!(tools_res.status(), axum::http::StatusCode::OK);
        let tools_body = to_bytes(tools_res.into_body(), 65_536)
            .await
            .expect("tools body");
        let tools_json: Value = serde_json::from_slice(&tools_body).expect("tools json");
        let tool_names: Vec<&str> = tools_json["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for expected in [
            "get_global_business_overview",
            "query_global_report",
            "search_global_records",
            "get_global_inventory_status",
            "get_global_customer_loyalty",
            "get_global_orders_and_invoices",
            "get_global_sync_status",
            "pull_sync_delta",
        ] {
            assert!(
                tool_names.contains(&expected),
                "missing MCP tool `{expected}` in {tool_names:?}"
            );
        }

        // 3. List & read resources
        let res_list = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-06-18")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{}}"#,
                    ))
                    .expect("valid resources/list request"),
            )
            .await
            .expect("resources/list response");
        assert_eq!(res_list.status(), axum::http::StatusCode::OK);

        let res_read = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-06-18")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"coozy://cafe/capabilities"}}"#,
                    ))
                    .expect("valid resources/read request"),
            )
            .await
            .expect("resources/read response");
        assert_eq!(res_read.status(), axum::http::StatusCode::OK);
        let res_body = to_bytes(res_read.into_body(), 16_384)
            .await
            .expect("resource body");
        let res_json: Value = serde_json::from_slice(&res_body).expect("resource json");
        let text = res_json["result"]["contents"][0]["text"]
            .as_str()
            .expect("resource text");
        assert!(text.contains("REPEATABLE READ READ ONLY"));
    }

    #[tokio::test]
    async fn mcp_tool_enforces_rbac_before_touching_database() {
        let state = test_state();
        let limited_auth = AuthContext::for_test(9, &["waiter"], &["orders:read"]);
        let app = stateless_mcp_router(state, Some(limited_auth));

        let call_res = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-06-18")
                    .body(Body::from(
                        r#"{
                            "jsonrpc": "2.0",
                            "id": 5,
                            "method": "tools/call",
                            "params": {
                                "name": "get_global_business_overview",
                                "arguments": {}
                            }
                        }"#,
                    ))
                    .expect("valid call request"),
            )
            .await
            .expect("call response");
        assert_eq!(call_res.status(), axum::http::StatusCode::OK);
        let body = to_bytes(call_res.into_body(), 16_384)
            .await
            .expect("call body");
        let json: Value = serde_json::from_slice(&body).expect("call json");
        assert_eq!(json["error"]["code"], -32600);
        assert!(
            json["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("reports:read")
        );
    }

    #[tokio::test]
    async fn mcp_concurrency_semaphore_reserves_pool_headroom() {
        let state = test_state();
        assert_eq!(state.database_max_connections(), 5);
        assert_eq!(state.mcp_db_semaphore().available_permits(), 3);
    }
}
