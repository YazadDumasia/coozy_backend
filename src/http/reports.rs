pub(super) mod analytics;
mod drill_down;
mod forecasting;

use axum::{
    Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::get,
};
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

use self::forecasting::{
    CoOrderedPairRawRow, ConsumptionRow, DailySalesRow, DemandInsightsInput, HourlyRawRow,
    InventoryItemRow, MenuEngineeringRawRow, MenuItemDailyRow, ReservationRawRow,
    compute_demand_insights,
};
use super::{
    AppState,
    auth::{AuthContext, authenticate},
    success,
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Default, Deserialize)]
pub(super) struct ReportQuery {
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: Option<i64>,
    pub forecast_days: Option<usize>,
    pub format: Option<String>,
    pub item_name: Option<String>,
    pub status: Option<String>,
    pub today_start: Option<String>,
    pub today_end: Option<String>,
    pub yesterday_start: Option<String>,
    pub yesterday_end: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReportFormat {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl ReportFormat {
    pub fn from_opt(raw: Option<&str>) -> Self {
        match raw
            .map(str::trim)
            .unwrap_or("daily")
            .to_lowercase()
            .as_str()
        {
            "weekly" => Self::Weekly,
            "monthly" => Self::Monthly,
            "yearly" => Self::Yearly,
            _ => Self::Daily,
        }
    }
}

pub(super) fn period_sql(format: ReportFormat, col: &str) -> String {
    match format {
        ReportFormat::Daily => format!("TO_CHAR(DATE({col} AT TIME ZONE 'UTC'), 'DD-MM-YYYY')"),
        ReportFormat::Weekly => {
            format!("TO_CHAR(DATE_TRUNC('week', {col} AT TIME ZONE 'UTC'), 'IYYY-\"W\"IW')")
        }
        ReportFormat::Monthly => format!("TO_CHAR({col} AT TIME ZONE 'UTC', 'YYYY-MM')"),
        ReportFormat::Yearly => format!("TO_CHAR({col} AT TIME ZONE 'UTC', 'YYYY')"),
    }
}

#[derive(Debug, Clone, Serialize)]
struct TopItemEntry {
    item_name: String,
    total_quantity: i64,
    total_revenue: f64,
    total_cost: f64,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/reports/{report_name}", get(report))
        .route(
            "/api/v1/reports/drill-down/{drill_down_name}",
            get(drill_down),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

pub(super) fn decimal_to_f64(value: Option<Decimal>) -> f64 {
    value.and_then(|d| d.to_f64()).unwrap_or(0.0)
}

pub(super) fn round_1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

pub(super) fn round_2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

pub(super) fn parse_date_bound(
    raw: &str,
    is_end: bool,
    meta: RequestMeta,
    field: &'static str,
) -> Result<DateTime<Utc>, ApiError> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%d-%m-%Y") {
        let time = if is_end {
            NaiveTime::from_hms_nano_opt(23, 59, 59, 999_999_999).expect("valid end of day")
        } else {
            NaiveTime::MIN
        };
        return Ok(DateTime::<Utc>::from_naive_utc_and_offset(
            date.and_time(time),
            Utc,
        ));
    }
    Err(ApiError::validation(
        meta,
        "Date parameter must be RFC3339 or DD-MM-YYYY.",
        field,
    ))
}

pub(super) fn resolve_date_range(
    query: &ReportQuery,
    meta: RequestMeta,
    default_days: i64,
) -> Result<(DateTime<Utc>, DateTime<Utc>), ApiError> {
    let now = Utc::now();
    let default_to = DateTime::<Utc>::from_naive_utc_and_offset(
        now.date_naive().and_time(
            NaiveTime::from_hms_nano_opt(23, 59, 59, 999_999_999).expect("valid end of day"),
        ),
        Utc,
    );
    let default_from = DateTime::<Utc>::from_naive_utc_and_offset(
        (now.date_naive() - Duration::days(default_days)).and_time(NaiveTime::MIN),
        Utc,
    );

    let from = match query.from.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(raw) => parse_date_bound(raw, false, meta, "from")?,
        None => default_from,
    };
    let to = match query.to.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(raw) => parse_date_bound(raw, true, meta, "to")?,
        None => default_to,
    };
    if from > to {
        return Err(ApiError::validation(
            meta,
            "`from` date must be on or before `to` date.",
            "from",
        ));
    }
    Ok((from, to))
}

pub(super) fn enforce_max_report_days(
    query: &ReportQuery,
    max_days: i64,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let max_days = max_days.max(1);
    let (from, to) = resolve_date_range(query, meta, 30.min(max_days))?;
    if (to - from) > Duration::days(max_days) + Duration::seconds(86_399) {
        return Err(ApiError::validation(
            meta,
            "Requested date range exceeds maximum allowed report span.",
            "from",
        ));
    }
    for (raw, field) in [
        (query.today_start.as_deref(), "today_start"),
        (query.today_end.as_deref(), "today_end"),
        (query.yesterday_start.as_deref(), "yesterday_start"),
        (query.yesterday_end.as_deref(), "yesterday_end"),
    ] {
        if let Some(value) = raw.filter(|s| !s.trim().is_empty()) {
            let is_end = field.ends_with("_end");
            parse_date_bound(value, is_end, meta, field)?;
        }
    }
    Ok(())
}

async fn report(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(report_name): Path<String>,
    Query(query): Query<ReportQuery>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("reports:read") {
        return Err(ApiError::forbidden(meta));
    }
    enforce_max_report_days(&query, state.max_report_days, meta)?;
    let data = match report_name.as_str() {
        "top-selling-items" => top_selling_items_report(&state.pool, &auth, &query, meta).await?,
        "demand-insights" => demand_insights_report(&state.pool, &auth, &query, meta).await?,
        other => {
            match analytics::handle_report(
                &state.pool,
                &auth,
                other,
                &query,
                state.max_report_days,
                meta,
            )
            .await?
            {
                Some(val) => val,
                None => return Err(ApiError::not_found(meta)),
            }
        }
    };
    Ok(success(
        meta,
        StatusCode::OK,
        "Report retrieved successfully.",
        data,
    ))
}

pub(super) async fn top_selling_items_report(
    pool: &PgPool,
    auth: &AuthContext,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let limit = query.limit.unwrap_or(15).clamp(1, 100);

    let rows = sqlx::query(
        r#"
        WITH item_agg AS (
            SELECT
                ii.item_name AS item_name,
                COALESCE(SUM(ii.quantity), 0)::BIGINT AS total_quantity,
                COALESCE(SUM(ii.total_price), 0) AS total_revenue,
                COALESCE(SUM(ii.quantity * COALESCE(
                    NULLIF(oi.cost_price, 0),
                    mv.cost_price,
                    mi_direct.cost_price,
                    mi_var.cost_price,
                    0
                )), 0) AS total_cost
            FROM invoice_items ii
            INNER JOIN invoices i ON ii.invoice_id = i.id
            LEFT JOIN order_items oi ON oi.id = ii.order_item_id
            LEFT JOIN menu_items mi_direct ON mi_direct.id = COALESCE(oi.menu_item_id, oi.item_id, ii.item_id)
            LEFT JOIN menu_item_variations mv ON mv.id = oi.selected_variation_id
            LEFT JOIN menu_items mi_var ON mi_var.id = mv.menu_item_id
            WHERE i.cafe_id = $1
              AND i.is_deleted = FALSE
              AND i.created_at >= $2
              AND i.created_at <= $3
            GROUP BY ii.item_name
        ),
        ranked AS (
            SELECT
                item_name,
                total_quantity,
                total_revenue,
                total_cost,
                ROW_NUMBER() OVER (ORDER BY total_quantity DESC, total_revenue DESC) AS qty_rank,
                ROW_NUMBER() OVER (ORDER BY total_revenue DESC, total_quantity DESC) AS rev_rank,
                COALESCE(SUM(total_quantity) OVER (), 0)::BIGINT AS total_menu_quantity,
                COALESCE(SUM(total_revenue) OVER (), 0) AS total_menu_revenue
            FROM item_agg
        )
        SELECT
            item_name,
            total_quantity,
            total_revenue,
            total_cost,
            qty_rank,
            rev_rank,
            total_menu_quantity,
            total_menu_revenue
        FROM ranked
        WHERE qty_rank <= $4 OR rev_rank <= $4
        "#,
    )
    .bind(auth.cafe_id)
    .bind(from)
    .bind(to)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let mut total_menu_quantity = 0_i64;
    let mut total_menu_revenue = 0.0_f64;
    let mut by_qty: Vec<(i64, TopItemEntry)> = Vec::new();
    let mut by_rev: Vec<(i64, TopItemEntry)> = Vec::new();

    for row in &rows {
        total_menu_quantity = row
            .try_get::<i64, _>("total_menu_quantity")
            .map_err(|error| ApiError::internal(meta, error))?;
        total_menu_revenue = round_2(decimal_to_f64(
            row.try_get::<Option<Decimal>, _>("total_menu_revenue")
                .map_err(|error| ApiError::internal(meta, error))?,
        ));
        let entry = TopItemEntry {
            item_name: row
                .try_get::<String, _>("item_name")
                .map_err(|error| ApiError::internal(meta, error))?,
            total_quantity: row
                .try_get::<i64, _>("total_quantity")
                .map_err(|error| ApiError::internal(meta, error))?,
            total_revenue: round_2(decimal_to_f64(
                row.try_get::<Option<Decimal>, _>("total_revenue")
                    .map_err(|error| ApiError::internal(meta, error))?,
            )),
            total_cost: round_2(decimal_to_f64(
                row.try_get::<Option<Decimal>, _>("total_cost")
                    .map_err(|error| ApiError::internal(meta, error))?,
            )),
        };
        let qty_rank = row
            .try_get::<i64, _>("qty_rank")
            .map_err(|error| ApiError::internal(meta, error))?;
        let rev_rank = row
            .try_get::<i64, _>("rev_rank")
            .map_err(|error| ApiError::internal(meta, error))?;
        if qty_rank <= limit {
            by_qty.push((qty_rank, entry.clone()));
        }
        if rev_rank <= limit {
            by_rev.push((rev_rank, entry));
        }
    }

    by_qty.sort_by_key(|(rank, _)| *rank);
    by_rev.sort_by_key(|(rank, _)| *rank);

    Ok(json!({
        "top_by_quantity": by_qty.into_iter().map(|(_, e)| e).collect::<Vec<_>>(),
        "top_by_revenue": by_rev.into_iter().map(|(_, e)| e).collect::<Vec<_>>(),
        "total_menu_quantity": total_menu_quantity,
        "total_menu_revenue": total_menu_revenue
    }))
}

pub(super) async fn demand_insights_report(
    pool: &PgPool,
    auth: &AuthContext,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let forecast_days = query.forecast_days.unwrap_or(7).clamp(1, 30);
    let now = Utc::now();
    let anchor_today = now.date_naive();
    let today_start =
        DateTime::<Utc>::from_naive_utc_and_offset(anchor_today.and_time(NaiveTime::MIN), Utc);
    let seven_days_out_end = DateTime::<Utc>::from_naive_utc_and_offset(
        (anchor_today + Duration::days(7)).and_time(
            NaiveTime::from_hms_nano_opt(23, 59, 59, 999_999_999).expect("valid end of day"),
        ),
        Utc,
    );
    let reservation_end = if to > seven_days_out_end {
        to
    } else {
        seven_days_out_end
    };
    let days_analyzed = ((to.date_naive() - from.date_naive()).num_days() + 1).max(1);

    let (
        sales_history,
        hourly_distribution,
        current_inventory,
        recent_consumption,
        (menu_item_daily_history, menu_raw_data),
        co_ordered_pairs,
        upcoming_reservations,
    ) = tokio::try_join!(
        fetch_daily_sales_history(pool, auth.cafe_id, from, to, meta),
        fetch_hourly_distribution(pool, auth.cafe_id, from, to, meta),
        fetch_inventory_for_forecast(pool, auth.cafe_id, meta),
        fetch_inventory_consumption(pool, auth.cafe_id, from, to, meta),
        fetch_menu_item_daily_and_engineering(pool, auth.cafe_id, from, to, meta),
        fetch_co_ordered_pairs(pool, auth.cafe_id, from, to, 12, meta),
        fetch_upcoming_reservations(pool, auth.cafe_id, today_start, reservation_end, meta),
    )?;

    let response = compute_demand_insights(DemandInsightsInput {
        sales_history,
        hourly_distribution,
        current_inventory,
        recent_consumption,
        menu_raw_data,
        menu_item_daily_history,
        co_ordered_pairs,
        upcoming_reservations,
        days_analyzed,
        forecast_days,
        analysis_end_date: Some(to.date_naive()),
        anchor_today,
    });

    serde_json::to_value(response).map_err(|error| ApiError::internal(meta, error))
}

async fn fetch_daily_sales_history(
    pool: &PgPool,
    cafe_id: i64,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    meta: RequestMeta,
) -> Result<Vec<DailySalesRow>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT
            DATE(created_at AT TIME ZONE 'UTC') AS sale_date,
            COALESCE(SUM(net_payment_amount), 0) AS sales,
            COUNT(*)::BIGINT AS orders
        FROM invoices
        WHERE cafe_id = $1
          AND is_deleted = FALSE
          AND created_at >= $2
          AND created_at <= $3
        GROUP BY DATE(created_at AT TIME ZONE 'UTC')
        ORDER BY sale_date ASC
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    rows.iter()
        .map(|row| {
            Ok(DailySalesRow {
                date: row.try_get::<NaiveDate, _>("sale_date")?,
                sales: decimal_to_f64(row.try_get::<Option<Decimal>, _>("sales")?),
                orders: row.try_get::<i64, _>("orders")? as f64,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))
}

async fn fetch_hourly_distribution(
    pool: &PgPool,
    cafe_id: i64,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    meta: RequestMeta,
) -> Result<Vec<HourlyRawRow>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT
            EXTRACT(HOUR FROM created_at AT TIME ZONE 'UTC')::INT AS hour_of_day,
            COUNT(*)::BIGINT AS orders,
            COALESCE(SUM(net_payment_amount), 0) AS sales
        FROM invoices
        WHERE cafe_id = $1
          AND is_deleted = FALSE
          AND created_at >= $2
          AND created_at <= $3
        GROUP BY EXTRACT(HOUR FROM created_at AT TIME ZONE 'UTC')::INT
        ORDER BY hour_of_day ASC
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    rows.iter()
        .map(|row| {
            Ok(HourlyRawRow {
                hour: row.try_get::<i32, _>("hour_of_day")?,
                orders: row.try_get::<i64, _>("orders")?,
                sales: decimal_to_f64(row.try_get::<Option<Decimal>, _>("sales")?),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))
}

async fn fetch_inventory_for_forecast(
    pool: &PgPool,
    cafe_id: i64,
    meta: RequestMeta,
) -> Result<Vec<InventoryItemRow>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT
            inv.id,
            inv.name,
            inv.current_stock,
            inv.purchase_unit,
            COALESCE(st.min_threshold, 5) AS min_threshold,
            COALESCE(st.reorder_quantity, 20) AS reorder_quantity,
            COALESCE(st.preferred_supplier, '') AS preferred_supplier,
            COALESCE(st.preferred_unit_cost, 0) AS preferred_unit_cost,
            COALESCE(lp.unit_cost, inv.cost_per_unit, 0) AS last_purchase_unit_cost
        FROM inventory inv
        LEFT JOIN stock_thresholds st
            ON st.inventory_id = inv.id AND st.cafe_id = inv.cafe_id
        LEFT JOIN LATERAL (
            SELECT
                CASE
                    WHEN p.purchase_qty > 0 THEN p.purchase_price / p.purchase_qty
                    ELSE 0
                END AS unit_cost
            FROM purchase p
            WHERE p.cafe_id = inv.cafe_id
              AND p.inventory_id = inv.id
            ORDER BY p.purchase_date_time DESC, p.id DESC
            LIMIT 1
        ) lp ON TRUE
        WHERE inv.cafe_id = $1
          AND inv.is_enabled = TRUE
        ORDER BY inv.name ASC
        "#,
    )
    .bind(cafe_id)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    rows.iter()
        .map(|row| {
            Ok(InventoryItemRow {
                id: row.try_get::<i64, _>("id")?,
                name: row.try_get::<String, _>("name")?,
                current_stock: decimal_to_f64(row.try_get::<Option<Decimal>, _>("current_stock")?),
                purchase_unit: row.try_get::<String, _>("purchase_unit")?,
                min_threshold: decimal_to_f64(row.try_get::<Option<Decimal>, _>("min_threshold")?),
                reorder_quantity: decimal_to_f64(
                    row.try_get::<Option<Decimal>, _>("reorder_quantity")?,
                ),
                preferred_supplier: row.try_get::<String, _>("preferred_supplier")?,
                preferred_unit_cost: decimal_to_f64(
                    row.try_get::<Option<Decimal>, _>("preferred_unit_cost")?,
                ),
                last_purchase_unit_cost: decimal_to_f64(
                    row.try_get::<Option<Decimal>, _>("last_purchase_unit_cost")?,
                ),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))
}

async fn fetch_inventory_consumption(
    pool: &PgPool,
    cafe_id: i64,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    meta: RequestMeta,
) -> Result<Vec<ConsumptionRow>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT
            inventory_id,
            COALESCE(SUM(adjusted_qty), 0) AS consumed_qty,
            COALESCE(SUM(
                CASE
                    WHEN kind = 'waste'
                      OR LOWER(COALESCE(reason, '')) LIKE '%waste%'
                      OR LOWER(COALESCE(reason, '')) LIKE '%spoil%'
                      OR LOWER(COALESCE(reason, '')) LIKE '%expir%'
                      OR LOWER(COALESCE(reason, '')) LIKE '%damag%'
                      OR LOWER(COALESCE(reason, '')) LIKE '%spill%'
                      OR LOWER(COALESCE(reason, '')) LIKE '%broken%'
                      OR LOWER(COALESCE(reason, '')) LIKE '%discard%'
                    THEN adjusted_qty
                    ELSE 0
                END
            ), 0) AS waste_qty
        FROM inventory_stock_adjustments
        WHERE cafe_id = $1
          AND created_at >= $2
          AND created_at <= $3
          AND adjustment_type = 'remove'
        GROUP BY inventory_id
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    rows.iter()
        .map(|row| {
            Ok(ConsumptionRow {
                inventory_id: row.try_get::<i64, _>("inventory_id")?,
                consumed_qty: decimal_to_f64(row.try_get::<Option<Decimal>, _>("consumed_qty")?),
                waste_qty: decimal_to_f64(row.try_get::<Option<Decimal>, _>("waste_qty")?),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))
}

async fn fetch_menu_item_daily_and_engineering(
    pool: &PgPool,
    cafe_id: i64,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    meta: RequestMeta,
) -> Result<(Vec<MenuItemDailyRow>, Vec<MenuEngineeringRawRow>), ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT
            COALESCE(oi.menu_item_id, oi.item_id, ii.item_id, 0)::BIGINT AS item_id,
            COALESCE(mi_direct.name, mi_var.name, ii.item_name, 'Menu Item') AS item_name,
            DATE(inv.created_at AT TIME ZONE 'UTC') AS sale_date,
            COALESCE(SUM(ii.quantity), 0)::BIGINT AS total_quantity,
            COALESCE(SUM(ii.total_price), 0) AS total_revenue,
            COALESCE(SUM(ii.quantity * COALESCE(
                NULLIF(oi.cost_price, 0),
                mv.cost_price,
                mi_direct.cost_price,
                mi_var.cost_price,
                0
            )), 0) AS total_cost
        FROM invoice_items ii
        INNER JOIN invoices inv ON inv.id = ii.invoice_id
        LEFT JOIN order_items oi ON oi.id = ii.order_item_id
        LEFT JOIN menu_items mi_direct ON mi_direct.id = COALESCE(oi.menu_item_id, oi.item_id, ii.item_id)
        LEFT JOIN menu_item_variations mv ON mv.id = oi.selected_variation_id
        LEFT JOIN menu_items mi_var ON mi_var.id = mv.menu_item_id
        WHERE inv.cafe_id = $1
          AND inv.is_deleted = FALSE
          AND inv.created_at >= $2
          AND inv.created_at <= $3
          AND ii.quantity > 0
        GROUP BY
            COALESCE(oi.menu_item_id, oi.item_id, ii.item_id, 0),
            COALESCE(mi_direct.name, mi_var.name, ii.item_name, 'Menu Item'),
            DATE(inv.created_at AT TIME ZONE 'UTC')
        ORDER BY sale_date ASC
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let mut daily_rows = Vec::with_capacity(rows.len());
    let mut eng_map: std::collections::HashMap<(i64, String), MenuEngineeringRawRow> =
        std::collections::HashMap::new();

    for row in &rows {
        let item_id = row
            .try_get::<i64, _>("item_id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let item_name = row
            .try_get::<String, _>("item_name")
            .map_err(|error| ApiError::internal(meta, error))?;
        let sale_date = row
            .try_get::<NaiveDate, _>("sale_date")
            .map_err(|error| ApiError::internal(meta, error))?;
        let total_quantity = row
            .try_get::<i64, _>("total_quantity")
            .map_err(|error| ApiError::internal(meta, error))?;
        let total_revenue = decimal_to_f64(
            row.try_get::<Option<Decimal>, _>("total_revenue")
                .map_err(|error| ApiError::internal(meta, error))?,
        );
        let total_cost = decimal_to_f64(
            row.try_get::<Option<Decimal>, _>("total_cost")
                .map_err(|error| ApiError::internal(meta, error))?,
        );

        daily_rows.push(MenuItemDailyRow {
            item_id,
            item_name: item_name.clone(),
            sale_date,
            total_quantity,
        });

        let entry = eng_map
            .entry((item_id, item_name.clone()))
            .or_insert_with(|| MenuEngineeringRawRow {
                item_id,
                item_name,
                total_quantity: 0,
                total_revenue: 0.0,
                total_cost: 0.0,
            });
        entry.total_quantity += total_quantity;
        entry.total_revenue += total_revenue;
        entry.total_cost += total_cost;
    }

    Ok((daily_rows, eng_map.into_values().collect()))
}

async fn fetch_co_ordered_pairs(
    pool: &PgPool,
    cafe_id: i64,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
    meta: RequestMeta,
) -> Result<Vec<CoOrderedPairRawRow>, ApiError> {
    let rows = sqlx::query(
        r#"
        WITH invoice_resolved_items AS (
            SELECT
                ii.invoice_id AS invoice_id,
                COALESCE(oi.menu_item_id, oi.item_id, ii.item_id, 0)::BIGINT AS item_id,
                COALESCE(mi_direct.name, mi_var.name, ii.item_name, 'Menu Item') AS item_name,
                SUM(ii.quantity)::BIGINT AS qty,
                SUM(ii.total_price) AS line_revenue
            FROM invoice_items ii
            INNER JOIN invoices inv ON inv.id = ii.invoice_id
            LEFT JOIN order_items oi ON oi.id = ii.order_item_id
            LEFT JOIN menu_items mi_direct ON mi_direct.id = COALESCE(oi.menu_item_id, oi.item_id, ii.item_id)
            LEFT JOIN menu_item_variations mv ON mv.id = oi.selected_variation_id
            LEFT JOIN menu_items mi_var ON mi_var.id = mv.menu_item_id
            WHERE inv.cafe_id = $1
              AND inv.is_deleted = FALSE
              AND inv.created_at >= $2
              AND inv.created_at <= $3
              AND ii.quantity > 0
            GROUP BY
                ii.invoice_id,
                COALESCE(oi.menu_item_id, oi.item_id, ii.item_id, 0),
                COALESCE(mi_direct.name, mi_var.name, ii.item_name, 'Menu Item')
        ),
        item_order_counts AS (
            SELECT item_id, item_name, COUNT(DISTINCT invoice_id)::BIGINT AS item_orders
            FROM invoice_resolved_items
            GROUP BY item_id, item_name
        )
        SELECT
            a.item_id AS item_a_id,
            a.item_name AS item_a_name,
            b.item_id AS item_b_id,
            b.item_name AS item_b_name,
            COUNT(DISTINCT a.invoice_id)::BIGINT AS pair_orders,
            COALESCE(ia.item_orders, 0)::BIGINT AS item_a_orders,
            COALESCE(ib.item_orders, 0)::BIGINT AS item_b_orders,
            COALESCE(AVG(CASE WHEN a.qty > 0 THEN a.line_revenue / a.qty ELSE 0 END), 0) AS item_a_avg_price,
            COALESCE(AVG(CASE WHEN b.qty > 0 THEN b.line_revenue / b.qty ELSE 0 END), 0) AS item_b_avg_price,
            (a.item_id > 0 AND b.item_id > 0 AND EXISTS (
                SELECT 1
                FROM combos c
                INNER JOIN combo_items ci1 ON ci1.combo_id = c.id AND ci1.menu_item_id = a.item_id
                INNER JOIN combo_items ci2 ON ci2.combo_id = c.id AND ci2.menu_item_id = b.item_id
                WHERE c.cafe_id = $1 AND c.is_active = TRUE
            )) AS already_in_combo
        FROM invoice_resolved_items a
        INNER JOIN invoice_resolved_items b
            ON a.invoice_id = b.invoice_id
            AND (a.item_id < b.item_id OR (a.item_id = b.item_id AND a.item_name < b.item_name))
        LEFT JOIN item_order_counts ia ON ia.item_id = a.item_id AND ia.item_name = a.item_name
        LEFT JOIN item_order_counts ib ON ib.item_id = b.item_id AND ib.item_name = b.item_name
        GROUP BY a.item_id, a.item_name, b.item_id, b.item_name, ia.item_orders, ib.item_orders
        HAVING COUNT(DISTINCT a.invoice_id) >= 2
        ORDER BY pair_orders DESC, COALESCE(SUM(a.line_revenue + b.line_revenue), 0) DESC
        LIMIT $4
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    rows.iter()
        .map(|row| {
            Ok(CoOrderedPairRawRow {
                item_a_id: row.try_get::<i64, _>("item_a_id")?,
                item_a_name: row.try_get::<String, _>("item_a_name")?,
                item_b_id: row.try_get::<i64, _>("item_b_id")?,
                item_b_name: row.try_get::<String, _>("item_b_name")?,
                pair_orders: row.try_get::<i64, _>("pair_orders")?,
                item_a_orders: row.try_get::<i64, _>("item_a_orders")?,
                item_b_orders: row.try_get::<i64, _>("item_b_orders")?,
                item_a_avg_price: decimal_to_f64(
                    row.try_get::<Option<Decimal>, _>("item_a_avg_price")?,
                ),
                item_b_avg_price: decimal_to_f64(
                    row.try_get::<Option<Decimal>, _>("item_b_avg_price")?,
                ),
                already_in_combo: row.try_get::<bool, _>("already_in_combo")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))
}

async fn fetch_upcoming_reservations(
    pool: &PgPool,
    cafe_id: i64,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    meta: RequestMeta,
) -> Result<Vec<ReservationRawRow>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT
            TO_CHAR(DATE(reservation_date_time AT TIME ZONE 'UTC'), 'DD-MM-YYYY') AS date_iso,
            EXTRACT(HOUR FROM reservation_date_time AT TIME ZONE 'UTC')::INT AS hour_of_day,
            COUNT(*)::BIGINT AS reservation_count,
            COALESCE(SUM(COALESCE(number_of_people, 1)), 0)::BIGINT AS total_guests
        FROM reservations
        WHERE cafe_id = $1
          AND reservation_date_time >= $2
          AND reservation_date_time <= $3
          AND status IN (0, 1)
        GROUP BY
            DATE(reservation_date_time AT TIME ZONE 'UTC'),
            EXTRACT(HOUR FROM reservation_date_time AT TIME ZONE 'UTC')::INT
        ORDER BY date_iso ASC, hour_of_day ASC
        "#,
    )
    .bind(cafe_id)
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    rows.iter()
        .map(|row| {
            Ok(ReservationRawRow {
                date_iso: row.try_get::<String, _>("date_iso")?,
                hour_of_day: row.try_get::<i32, _>("hour_of_day")?,
                reservation_count: row.try_get::<i64, _>("reservation_count")?,
                total_guests: row.try_get::<i64, _>("total_guests")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))
}

async fn drill_down(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(drill_down_name): Path<String>,
    Query(query): Query<drill_down::DrillDownQuery>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("reports:read") {
        return Err(ApiError::forbidden(meta));
    }
    let span_query = ReportQuery {
        from: query.from.clone(),
        to: query.to.clone(),
        ..Default::default()
    };
    enforce_max_report_days(&span_query, state.max_report_days, meta)?;
    let data = drill_down::handle_drill_down(&state.pool, &auth, &drill_down_name, &query, meta)
        .await?
        .ok_or_else(|| ApiError::not_found(meta))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Report drill-down retrieved successfully.",
        data,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn test_meta() -> RequestMeta {
        RequestMeta {
            transaction_id: Uuid::new_v4(),
        }
    }

    #[test]
    fn parse_date_bound_handles_rfc3339_and_date_only() {
        let meta = test_meta();
        let start = parse_date_bound("01-10-2026", false, meta, "from").unwrap();
        assert_eq!(
            start.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-01 00:00:00"
        );

        let end = parse_date_bound("18-10-2026", true, meta, "to").unwrap();
        assert_eq!(
            end.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-18 23:59:59"
        );

        let rfc = parse_date_bound("2026-10-18T14:30:00Z", false, meta, "from").unwrap();
        assert_eq!(rfc.format("%H:%M:%S").to_string(), "14:30:00");

        assert!(parse_date_bound("2026-10-18", false, meta, "from").is_err());
    }

    #[test]
    fn resolve_date_range_rejects_inverted_bounds() {
        let valid = ReportQuery {
            from: Some("10-10-2026".to_string()),
            to: Some("20-10-2026".to_string()),
            ..Default::default()
        };
        assert!(resolve_date_range(&valid, test_meta(), 30).is_ok());

        let query = ReportQuery {
            from: Some("20-10-2026".to_string()),
            to: Some("10-10-2026".to_string()),
            ..Default::default()
        };
        assert!(resolve_date_range(&query, test_meta(), 30).is_err());

        let over = ReportQuery {
            from: Some("01-01-2024".to_owned()),
            to: Some("01-06-2025".to_owned()),
            ..Default::default()
        };
        assert!(enforce_max_report_days(&over, 366, test_meta()).is_err());
        assert!(enforce_max_report_days(&valid, 366, test_meta()).is_ok());
    }

    #[test]
    fn period_sql_formats_supported_granularities() {
        assert!(period_sql(ReportFormat::Daily, "created_at").contains("DD-MM-YYYY"));
        assert!(period_sql(ReportFormat::Weekly, "created_at").contains("DATE_TRUNC('week'"));
        assert!(period_sql(ReportFormat::Monthly, "created_at").contains("YYYY-MM"));
        assert!(period_sql(ReportFormat::Yearly, "created_at").contains("YYYY"));
    }
}
