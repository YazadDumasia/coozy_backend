use std::collections::HashMap;

use chrono::{DateTime, Duration, NaiveTime, Utc};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

use super::forecasting::{MenuEngineeringRawRow, compute_menu_engineering};
use super::{
    ReportFormat, ReportQuery, decimal_to_f64, parse_date_bound, period_sql, resolve_date_range,
    round_1, round_2,
};
use crate::error::{ApiError, RequestMeta};
use crate::http::auth::AuthContext;

const COST_EXPR: &str =
    "COALESCE(NULLIF(oi.cost_price, 0), mv.cost_price, mi_direct.cost_price, mi_var.cost_price, 0)";
const ITEM_COST_JOINS: &str = r#"
    LEFT JOIN order_items oi ON oi.id = ii.order_item_id
    LEFT JOIN menu_items mi_direct ON mi_direct.id = COALESCE(oi.menu_item_id, oi.item_id, ii.item_id)
    LEFT JOIN menu_item_variations mv ON mv.id = oi.selected_variation_id
    LEFT JOIN menu_items mi_var ON mi_var.id = mv.menu_item_id
"#;

pub async fn handle_report(
    pool: &PgPool,
    auth: &AuthContext,
    report_name: &str,
    query: &ReportQuery,
    max_report_days: i64,
    meta: RequestMeta,
) -> Result<Option<Value>, ApiError> {
    let val = match report_name {
        "sales-trends" => sales_trends(pool, auth.cafe_id, query, meta).await?,
        "daily-sales" => daily_sales(pool, auth.cafe_id, query, meta).await?,
        "monthly-sales" => monthly_sales(pool, auth.cafe_id, query, max_report_days, meta).await?,
        "menu-item-sales" => menu_item_sales(pool, auth.cafe_id, query, meta).await?,
        "payment-modes" => payment_modes(pool, auth.cafe_id, query, meta).await?,
        "sales-dashboard" => sales_dashboard(pool, auth.cafe_id, query, meta).await?,
        "business-overview" => business_overview(pool, auth.cafe_id, query, meta).await?,
        "profit-loss" => profit_loss(pool, auth.cafe_id, query, meta).await?,
        "menu-engineering" => menu_engineering(pool, auth.cafe_id, query, meta).await?,
        "peak-hours" => peak_hours(pool, auth.cafe_id, query, meta).await?,
        "category-sales" => category_sales(pool, auth.cafe_id, query, meta).await?,
        "order-types" => order_types(pool, auth.cafe_id, query, meta).await?,
        "customer-insights" => customer_insights(pool, auth.cafe_id, query, meta).await?,
        "table-performance" => table_performance(pool, auth.cafe_id, query, meta).await?,
        "discount-tax" => discount_tax(pool, auth.cafe_id, query, meta).await?,
        "staff-attendance" => staff_attendance(pool, auth.cafe_id, query, meta).await?,
        "inventory-stock" => inventory_stock(pool, auth.cafe_id, query, meta).await?,
        "purchases" => purchases(pool, auth.cafe_id, query, meta).await?,
        "expenditures" => expenditures(pool, auth.cafe_id, query, meta).await?,
        "stock-adjustments" => stock_adjustments(pool, auth.cafe_id, query, meta).await?,
        _ => return Ok(None),
    };
    Ok(Some(val))
}

async fn sales_trends(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let format = ReportFormat::from_opt(query.format.as_deref());
    let p_expr = period_sql(format, "created_at");
    let p_expr_i = period_sql(format, "i.created_at");
    let sql = format!(
        r#"
        WITH invoice_periods AS (
            SELECT
                {p_expr} AS period,
                COUNT(*)::BIGINT AS invoice_count,
                COALESCE(SUM(total_cost), 0) AS gross_sales,
                COALESCE(SUM(tax_cost), 0) AS total_tax,
                COALESCE(SUM(discount_amount), 0) AS total_discount,
                COALESCE(SUM(net_payment_amount), 0) AS net_total
            FROM invoices
            WHERE cafe_id = $1
              AND is_deleted = FALSE
              AND created_at >= $2
              AND created_at <= $3
            GROUP BY period
        ),
        cogs_periods AS (
            SELECT
                {p_expr_i} AS period,
                COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS total_cost
            FROM invoice_items ii
            INNER JOIN invoices i ON i.id = ii.invoice_id
            {ITEM_COST_JOINS}
            WHERE i.cafe_id = $1
              AND i.is_deleted = FALSE
              AND i.created_at >= $2
              AND i.created_at <= $3
            GROUP BY period
        )
        SELECT
            ip.period,
            ip.invoice_count,
            ip.gross_sales,
            ip.total_tax,
            ip.total_discount,
            ip.net_total,
            COALESCE(cp.total_cost, 0) AS total_cost
        FROM invoice_periods ip
        LEFT JOIN cogs_periods cp ON cp.period = ip.period
        ORDER BY ip.period ASC
        "#
    );

    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let period = row.try_get::<String, _>("period")?;
            let invoice_count = row.try_get::<i64, _>("invoice_count")?;
            let gross_sales = decimal_to_f64(row.try_get::<Option<Decimal>, _>("gross_sales")?);
            let total_tax = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_tax")?);
            let total_discount =
                decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_discount")?);
            let net_total = decimal_to_f64(row.try_get::<Option<Decimal>, _>("net_total")?);
            let total_cost = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_cost")?);
            let profit = net_total - total_cost;
            let profit_margin_pct = if net_total > 0.0 {
                (profit / net_total) * 100.0
            } else {
                0.0
            };
            Ok(json!({
                "period": period,
                "invoice_count": invoice_count,
                "gross_sales": round_2(gross_sales),
                "total_tax": round_2(total_tax),
                "total_discount": round_2(total_discount),
                "net_total": round_2(net_total),
                "total_cost": round_2(total_cost),
                "profit": round_2(profit),
                "profit_margin_pct": round_1(profit_margin_pct),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn daily_sales(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let sql = format!(
        r#"
        WITH invoice_days AS (
            SELECT
                TO_CHAR(DATE(created_at AT TIME ZONE 'UTC'), 'DD-MM-YYYY') AS sale_date,
                COUNT(*)::BIGINT AS total_invoices,
                COALESCE(SUM(net_payment_amount), 0) AS daily_sales
            FROM invoices
            WHERE cafe_id = $1
              AND is_deleted = FALSE
              AND created_at >= $2
              AND created_at <= $3
            GROUP BY DATE(created_at AT TIME ZONE 'UTC')
        ),
        cogs_days AS (
            SELECT
                TO_CHAR(DATE(i.created_at AT TIME ZONE 'UTC'), 'DD-MM-YYYY') AS sale_date,
                COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS daily_cost
            FROM invoice_items ii
            INNER JOIN invoices i ON i.id = ii.invoice_id
            {ITEM_COST_JOINS}
            WHERE i.cafe_id = $1
              AND i.is_deleted = FALSE
              AND i.created_at >= $2
              AND i.created_at <= $3
            GROUP BY DATE(i.created_at AT TIME ZONE 'UTC')
        )
        SELECT
            id.sale_date,
            id.total_invoices,
            id.daily_sales,
            COALESCE(cd.daily_cost, 0) AS daily_cost
        FROM invoice_days id
        LEFT JOIN cogs_days cd ON cd.sale_date = id.sale_date
        ORDER BY id.sale_date ASC
        "#
    );
    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let sale_date = row.try_get::<String, _>("sale_date")?;
            let total_invoices = row.try_get::<i64, _>("total_invoices")?;
            let daily_sales = decimal_to_f64(row.try_get::<Option<Decimal>, _>("daily_sales")?);
            let daily_cost = decimal_to_f64(row.try_get::<Option<Decimal>, _>("daily_cost")?);
            let daily_profit = daily_sales - daily_cost;
            let profit_margin_pct = if daily_sales > 0.0 {
                (daily_profit / daily_sales) * 100.0
            } else {
                0.0
            };
            Ok(json!({
                "sale_date": sale_date,
                "total_invoices": total_invoices,
                "daily_sales": round_2(daily_sales),
                "daily_cost": round_2(daily_cost),
                "daily_profit": round_2(daily_profit),
                "profit_margin_pct": round_1(profit_margin_pct),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn monthly_sales(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    max_report_days: i64,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 365.min(max_report_days.max(1)))?;
    let sql = format!(
        r#"
        WITH invoice_months AS (
            SELECT
                TO_CHAR(created_at AT TIME ZONE 'UTC', 'YYYY-MM') AS sale_month,
                COUNT(*)::BIGINT AS total_invoices,
                COALESCE(SUM(net_payment_amount), 0) AS monthly_sales
            FROM invoices
            WHERE cafe_id = $1
              AND is_deleted = FALSE
              AND created_at >= $2
              AND created_at <= $3
            GROUP BY sale_month
        ),
        cogs_months AS (
            SELECT
                TO_CHAR(i.created_at AT TIME ZONE 'UTC', 'YYYY-MM') AS sale_month,
                COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS monthly_cost
            FROM invoice_items ii
            INNER JOIN invoices i ON i.id = ii.invoice_id
            {ITEM_COST_JOINS}
            WHERE i.cafe_id = $1
              AND i.is_deleted = FALSE
              AND i.created_at >= $2
              AND i.created_at <= $3
            GROUP BY sale_month
        )
        SELECT
            im.sale_month,
            im.total_invoices,
            im.monthly_sales,
            COALESCE(cm.monthly_cost, 0) AS monthly_cost
        FROM invoice_months im
        LEFT JOIN cogs_months cm ON cm.sale_month = im.sale_month
        ORDER BY im.sale_month ASC
        "#
    );
    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let sale_month = row.try_get::<String, _>("sale_month")?;
            let total_invoices = row.try_get::<i64, _>("total_invoices")?;
            let monthly_sales = decimal_to_f64(row.try_get::<Option<Decimal>, _>("monthly_sales")?);
            let monthly_cost = decimal_to_f64(row.try_get::<Option<Decimal>, _>("monthly_cost")?);
            let monthly_profit = monthly_sales - monthly_cost;
            let profit_margin_pct = if monthly_sales > 0.0 {
                (monthly_profit / monthly_sales) * 100.0
            } else {
                0.0
            };
            Ok(json!({
                "sale_month": sale_month,
                "total_invoices": total_invoices,
                "monthly_sales": round_2(monthly_sales),
                "monthly_cost": round_2(monthly_cost),
                "monthly_profit": round_2(monthly_profit),
                "profit_margin_pct": round_1(profit_margin_pct),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn menu_item_sales(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let format = ReportFormat::from_opt(query.format.as_deref());
    let p_expr = period_sql(format, "i.created_at");
    let item_filter = query
        .item_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let sql = format!(
        r#"
        SELECT
            ii.item_name AS item_name,
            {p_expr} AS period,
            COALESCE(SUM(ii.quantity), 0)::BIGINT AS quantity_sold,
            COALESCE(SUM(ii.total_price), 0) AS total_amount,
            COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS total_cost
        FROM invoice_items ii
        INNER JOIN invoices i ON i.id = ii.invoice_id
        {ITEM_COST_JOINS}
        WHERE i.cafe_id = $1
          AND i.is_deleted = FALSE
          AND i.created_at >= $2
          AND i.created_at <= $3
          AND ($4::TEXT IS NULL OR LOWER(ii.item_name) = LOWER($4))
        GROUP BY ii.item_name, period
        ORDER BY period ASC, total_amount DESC
        "#
    );

    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .bind(item_filter)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let item_name = row.try_get::<String, _>("item_name")?;
            let period = row.try_get::<String, _>("period")?;
            let quantity_sold = row.try_get::<i64, _>("quantity_sold")?;
            let total_amount = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_amount")?);
            let total_cost = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_cost")?);
            let total_profit = total_amount - total_cost;
            let profit_percentage = if total_amount > 0.0 {
                (total_profit / total_amount) * 100.0
            } else {
                0.0
            };
            Ok(json!({
                "item_name": item_name,
                "period": period,
                "quantity_sold": quantity_sold,
                "total_amount": round_2(total_amount),
                "total_cost": round_2(total_cost),
                "total_profit": round_2(total_profit),
                "profit_percentage": round_1(profit_percentage),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn payment_modes(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let rows = sqlx::query(
        r#"
        WITH split_payments AS (
            SELECT
                COALESCE(NULLIF(TRIM(pt.payment_method_name), ''), pm.payment_method_name, 'Other') AS payment_method,
                pt.invoice_id,
                pt.amount AS amount
            FROM payment_transactions pt
            INNER JOIN invoices i ON i.id = pt.invoice_id
            LEFT JOIN payment_modes pm ON pm.id = pt.payment_mode_id
            WHERE i.cafe_id = $1
              AND i.is_deleted = FALSE
              AND i.created_at >= $2
              AND i.created_at <= $3
              AND pt.payment_status = 'success'
            UNION ALL
            SELECT
                COALESCE(NULLIF(TRIM(i.payment_method_name), ''), pm.payment_method_name, 'Cash') AS payment_method,
                i.id AS invoice_id,
                i.net_payment_amount AS amount
            FROM invoices i
            LEFT JOIN payment_modes pm ON pm.id = i.payment_mode_id
            WHERE i.cafe_id = $1
              AND i.is_deleted = FALSE
              AND i.created_at >= $2
              AND i.created_at <= $3
              AND NOT EXISTS (
                  SELECT 1 FROM payment_transactions pt
                  WHERE pt.invoice_id = i.id AND pt.payment_status = 'success'
              )
        )
        SELECT
            payment_method,
            COUNT(DISTINCT invoice_id)::BIGINT AS transaction_count,
            COALESCE(SUM(amount), 0) AS total_amount
        FROM split_payments
        GROUP BY payment_method
        ORDER BY total_amount DESC
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::internal(meta, e))?;

    let grand_total: f64 = rows
        .iter()
        .map(|r| {
            decimal_to_f64(
                r.try_get::<Option<Decimal>, _>("total_amount")
                    .ok()
                    .flatten(),
            )
        })
        .sum();

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let payment_method = row.try_get::<String, _>("payment_method")?;
            let transaction_count = row.try_get::<i64, _>("transaction_count")?;
            let total_amount = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_amount")?);
            let percentage = if grand_total > 0.0 {
                (total_amount / grand_total) * 100.0
            } else {
                0.0
            };
            Ok(json!({
                "payment_method": payment_method,
                "transaction_count": transaction_count,
                "total_amount": round_2(total_amount),
                "percentage": round_1(percentage),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn sales_dashboard(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let (inv_row, total_cost) = tokio::try_join!(
        async {
            sqlx::query(
                r#"
                SELECT
                    COUNT(*)::BIGINT AS total_invoices,
                    COALESCE(SUM(net_payment_amount), 0) AS total_revenue,
                    COALESCE(SUM(tax_cost), 0) AS total_tax,
                    COALESCE(SUM(discount_amount), 0) AS total_discount
                FROM invoices
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND created_at >= $2
                  AND created_at <= $3
                "#,
            )
            .bind(cafe_id)
            .bind(from)
            .bind(to)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            let sql = format!(
                r#"
                SELECT COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS total_cost
                FROM invoice_items ii
                INNER JOIN invoices i ON i.id = ii.invoice_id
                {ITEM_COST_JOINS}
                WHERE i.cafe_id = $1
                  AND i.is_deleted = FALSE
                  AND i.created_at >= $2
                  AND i.created_at <= $3
                "#
            );
            sqlx::query_scalar::<_, Option<Decimal>>(&sql)
                .bind(cafe_id)
                .bind(from)
                .bind(to)
                .fetch_one(pool)
                .await
                .map(decimal_to_f64)
                .map_err(|e| ApiError::internal(meta, e))
        }
    )?;

    let total_invoices = inv_row
        .try_get::<i64, _>("total_invoices")
        .map_err(|e| ApiError::internal(meta, e))?;
    let total_revenue = decimal_to_f64(
        inv_row
            .try_get::<Option<Decimal>, _>("total_revenue")
            .map_err(|e| ApiError::internal(meta, e))?,
    );
    let total_tax = decimal_to_f64(
        inv_row
            .try_get::<Option<Decimal>, _>("total_tax")
            .map_err(|e| ApiError::internal(meta, e))?,
    );
    let total_discount = decimal_to_f64(
        inv_row
            .try_get::<Option<Decimal>, _>("total_discount")
            .map_err(|e| ApiError::internal(meta, e))?,
    );

    let net_profit = total_revenue - total_cost;
    let aov = if total_invoices > 0 {
        total_revenue / total_invoices as f64
    } else {
        0.0
    };

    Ok(json!({
        "total_revenue": round_2(total_revenue),
        "net_profit": round_2(net_profit),
        "total_cost": round_2(total_cost),
        "total_invoices": total_invoices,
        "average_order_value": round_2(aov),
        "total_tax": round_2(total_tax),
        "total_discount": round_2(total_discount),
    }))
}

async fn business_overview(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let today_date = Utc::now().date_naive();
    let default_today_start =
        DateTime::<Utc>::from_naive_utc_and_offset(today_date.and_time(NaiveTime::MIN), Utc);
    let default_today_end = DateTime::<Utc>::from_naive_utc_and_offset(
        today_date.and_time(
            NaiveTime::from_hms_nano_opt(23, 59, 59, 999_999_999).expect("valid end of day"),
        ),
        Utc,
    );
    let yesterday_date = today_date - Duration::days(1);
    let default_yesterday_start =
        DateTime::<Utc>::from_naive_utc_and_offset(yesterday_date.and_time(NaiveTime::MIN), Utc);
    let default_yesterday_end = DateTime::<Utc>::from_naive_utc_and_offset(
        yesterday_date.and_time(
            NaiveTime::from_hms_nano_opt(23, 59, 59, 999_999_999).expect("valid end of day"),
        ),
        Utc,
    );

    let today_start = match query
        .today_start
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        Some(raw) => parse_date_bound(raw, false, meta, "today_start")?,
        None => default_today_start,
    };
    let today_end = match query.today_end.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(raw) => parse_date_bound(raw, true, meta, "today_end")?,
        None => default_today_end,
    };
    let yesterday_start = match query
        .yesterday_start
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        Some(raw) => parse_date_bound(raw, false, meta, "yesterday_start")?,
        None => default_yesterday_start,
    };
    let yesterday_end = match query
        .yesterday_end
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        Some(raw) => parse_date_bound(raw, true, meta, "yesterday_end")?,
        None => default_yesterday_end,
    };

    let (today_inv, yesterday_rev, today_cogs, today_exp_row, stock_alerts) = tokio::try_join!(
        async {
            sqlx::query(
                r#"
                SELECT
                    COUNT(*)::BIGINT AS today_orders,
                    COALESCE(SUM(net_payment_amount), 0) AS today_revenue
                FROM invoices
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND created_at >= $2
                  AND created_at <= $3
                "#,
            )
            .bind(cafe_id)
            .bind(today_start)
            .bind(today_end)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query_scalar::<_, Option<Decimal>>(
                r#"
                SELECT COALESCE(SUM(net_payment_amount), 0)
                FROM invoices
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND created_at >= $2
                  AND created_at <= $3
                "#,
            )
            .bind(cafe_id)
            .bind(yesterday_start)
            .bind(yesterday_end)
            .fetch_one(pool)
            .await
            .map(decimal_to_f64)
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            let sql = format!(
                r#"
                SELECT COALESCE(SUM(ii.quantity * {COST_EXPR}), 0)
                FROM invoice_items ii
                INNER JOIN invoices i ON i.id = ii.invoice_id
                {ITEM_COST_JOINS}
                WHERE i.cafe_id = $1
                  AND i.is_deleted = FALSE
                  AND i.created_at >= $2
                  AND i.created_at <= $3
                "#
            );
            sqlx::query_scalar::<_, Option<Decimal>>(&sql)
                .bind(cafe_id)
                .bind(today_start)
                .bind(today_end)
                .fetch_one(pool)
                .await
                .map(decimal_to_f64)
                .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    COALESCE(SUM(CASE WHEN type = 'INCOME' THEN amount ELSE 0 END), 0) AS other_income,
                    COALESCE(SUM(CASE WHEN type = 'EXPENSE' THEN amount ELSE 0 END), 0) AS expenses
                FROM expenditures
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND date >= $2
                  AND date <= $3
                "#,
            )
            .bind(cafe_id)
            .bind(today_start)
            .bind(today_end)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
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
            .bind(cafe_id)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        }
    )?;

    let today_orders = today_inv
        .try_get::<i64, _>("today_orders")
        .map_err(|e| ApiError::internal(meta, e))?;
    let today_revenue = decimal_to_f64(
        today_inv
            .try_get::<Option<Decimal>, _>("today_revenue")
            .map_err(|e| ApiError::internal(meta, e))?,
    );
    let today_other_income = decimal_to_f64(
        today_exp_row
            .try_get::<Option<Decimal>, _>("other_income")
            .map_err(|e| ApiError::internal(meta, e))?,
    );
    let today_expenses = decimal_to_f64(
        today_exp_row
            .try_get::<Option<Decimal>, _>("expenses")
            .map_err(|e| ApiError::internal(meta, e))?,
    );
    let low_stock_count = stock_alerts
        .try_get::<i64, _>("low_stock_count")
        .map_err(|e| ApiError::internal(meta, e))?;
    let out_of_stock_count = stock_alerts
        .try_get::<i64, _>("out_of_stock_count")
        .map_err(|e| ApiError::internal(meta, e))?;

    let revenue_change_pct = if yesterday_rev > 0.0 {
        ((today_revenue - yesterday_rev) / yesterday_rev) * 100.0
    } else if today_revenue > 0.0 {
        100.0
    } else {
        0.0
    };
    let today_aov = if today_orders > 0 {
        today_revenue / today_orders as f64
    } else {
        0.0
    };
    let today_net_profit = today_revenue - today_cogs + today_other_income - today_expenses;
    let total_inflow = today_revenue + today_other_income;
    let today_net_margin_pct = if total_inflow > 0.0 {
        (today_net_profit / total_inflow) * 100.0
    } else {
        0.0
    };

    Ok(json!({
        "today_revenue": round_2(today_revenue),
        "yesterday_revenue": round_2(yesterday_rev),
        "revenue_change_pct": round_1(revenue_change_pct),
        "today_orders": today_orders,
        "today_aov": round_2(today_aov),
        "today_other_income": round_2(today_other_income),
        "today_expenses": round_2(today_expenses),
        "today_net_profit": round_2(today_net_profit),
        "today_net_margin_pct": round_1(today_net_margin_pct),
        "low_stock_count": low_stock_count,
        "out_of_stock_count": out_of_stock_count,
    }))
}

async fn profit_loss(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let (inv_row, total_cogs, exp_row, total_purchases) = tokio::try_join!(
        async {
            sqlx::query(
                r#"
                SELECT
                    COUNT(*)::BIGINT AS total_invoices,
                    COALESCE(SUM(total_cost), 0) AS gross_sales,
                    COALESCE(SUM(discount_amount), 0) AS total_discount,
                    COALESCE(SUM(tax_cost), 0) AS total_tax,
                    COALESCE(SUM(net_payment_amount), 0) AS net_revenue
                FROM invoices
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND created_at >= $2
                  AND created_at <= $3
                "#,
            )
            .bind(cafe_id)
            .bind(from)
            .bind(to)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            let sql = format!(
                r#"
                SELECT COALESCE(SUM(ii.quantity * {COST_EXPR}), 0)
                FROM invoice_items ii
                INNER JOIN invoices i ON i.id = ii.invoice_id
                {ITEM_COST_JOINS}
                WHERE i.cafe_id = $1
                  AND i.is_deleted = FALSE
                  AND i.created_at >= $2
                  AND i.created_at <= $3
                "#
            );
            sqlx::query_scalar::<_, Option<Decimal>>(&sql)
                .bind(cafe_id)
                .bind(from)
                .bind(to)
                .fetch_one(pool)
                .await
                .map(decimal_to_f64)
                .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    COALESCE(SUM(CASE WHEN type = 'INCOME' THEN amount ELSE 0 END), 0) AS other_income,
                    COALESCE(SUM(CASE WHEN type = 'EXPENSE' THEN amount ELSE 0 END), 0) AS total_expenditure
                FROM expenditures
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND date >= $2
                  AND date <= $3
                "#,
            )
            .bind(cafe_id)
            .bind(from)
            .bind(to)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query_scalar::<_, Option<Decimal>>(
                r#"
                SELECT COALESCE(SUM(purchase_price), 0)
                FROM purchase
                WHERE cafe_id = $1
                  AND purchase_date_time >= $2
                  AND purchase_date_time <= $3
                "#,
            )
            .bind(cafe_id)
            .bind(from)
            .bind(to)
            .fetch_one(pool)
            .await
            .map(decimal_to_f64)
            .map_err(|e| ApiError::internal(meta, e))
        }
    )?;

    let total_invoices = inv_row
        .try_get::<i64, _>("total_invoices")
        .map_err(|e| ApiError::internal(meta, e))?;
    let gross_sales = decimal_to_f64(
        inv_row
            .try_get::<Option<Decimal>, _>("gross_sales")
            .map_err(|e| ApiError::internal(meta, e))?,
    );
    let total_discount = decimal_to_f64(
        inv_row
            .try_get::<Option<Decimal>, _>("total_discount")
            .map_err(|e| ApiError::internal(meta, e))?,
    );
    let total_tax = decimal_to_f64(
        inv_row
            .try_get::<Option<Decimal>, _>("total_tax")
            .map_err(|e| ApiError::internal(meta, e))?,
    );
    let net_revenue = decimal_to_f64(
        inv_row
            .try_get::<Option<Decimal>, _>("net_revenue")
            .map_err(|e| ApiError::internal(meta, e))?,
    );
    let other_income = decimal_to_f64(
        exp_row
            .try_get::<Option<Decimal>, _>("other_income")
            .map_err(|e| ApiError::internal(meta, e))?,
    );
    let total_expenditure = decimal_to_f64(
        exp_row
            .try_get::<Option<Decimal>, _>("total_expenditure")
            .map_err(|e| ApiError::internal(meta, e))?,
    );

    let gross_profit = net_revenue - total_cogs;
    let gross_margin_pct = if net_revenue > 0.0 {
        (gross_profit / net_revenue) * 100.0
    } else {
        0.0
    };
    let net_profit = gross_profit + other_income - total_expenditure;
    let total_inflow = net_revenue + other_income;
    let net_margin_pct = if total_inflow > 0.0 {
        (net_profit / total_inflow) * 100.0
    } else {
        0.0
    };

    Ok(json!({
        "total_invoices": total_invoices,
        "gross_sales": round_2(gross_sales),
        "total_discount": round_2(total_discount),
        "total_tax": round_2(total_tax),
        "net_revenue": round_2(net_revenue),
        "total_cogs": round_2(total_cogs),
        "gross_profit": round_2(gross_profit),
        "gross_margin_pct": round_1(gross_margin_pct),
        "other_income": round_2(other_income),
        "total_purchases": round_2(total_purchases),
        "total_expenditure": round_2(total_expenditure),
        "net_profit": round_2(net_profit),
        "net_margin_pct": round_1(net_margin_pct),
    }))
}

async fn menu_engineering(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let sql = format!(
        r#"
        SELECT
            COALESCE(oi.menu_item_id, oi.item_id, ii.item_id, 0)::BIGINT AS item_id,
            COALESCE(mi_direct.name, mi_var.name, ii.item_name, 'Menu Item') AS item_name,
            COALESCE(SUM(ii.quantity), 0)::BIGINT AS total_quantity,
            COALESCE(SUM(ii.total_price), 0) AS total_revenue,
            COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS total_cost
        FROM invoice_items ii
        INNER JOIN invoices i ON i.id = ii.invoice_id
        {ITEM_COST_JOINS}
        WHERE i.cafe_id = $1
          AND i.is_deleted = FALSE
          AND i.created_at >= $2
          AND i.created_at <= $3
          AND ii.quantity > 0
        GROUP BY
            COALESCE(oi.menu_item_id, oi.item_id, ii.item_id, 0),
            COALESCE(mi_direct.name, mi_var.name, ii.item_name, 'Menu Item')
        ORDER BY total_revenue DESC
        "#
    );

    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let raw: Vec<MenuEngineeringRawRow> = rows
        .iter()
        .map(|row| {
            Ok(MenuEngineeringRawRow {
                item_id: row.try_get::<i64, _>("item_id")?,
                item_name: row.try_get::<String, _>("item_name")?,
                total_quantity: row.try_get::<i64, _>("total_quantity")?,
                total_revenue: decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_revenue")?),
                total_cost: decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_cost")?),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    let cost_by_key: HashMap<(i64, String), f64> = raw
        .iter()
        .map(|r| ((r.item_id, r.item_name.clone()), r.total_cost))
        .collect();
    let bcg = compute_menu_engineering(&raw);

    let items: Vec<Value> = bcg
        .into_iter()
        .map(|item| {
            let cost = cost_by_key
                .get(&(item.item_id, item.name.clone()))
                .copied()
                .unwrap_or(0.0);
            let profit = item.total_revenue - cost;
            json!({
                "item_name": item.name,
                "quantity_sold": item.total_quantity_sold,
                "revenue": round_2(item.total_revenue),
                "cost": round_2(cost),
                "profit": round_2(profit),
                "profit_margin_pct": item.margin_percentage,
                "quadrant": item.category,
            })
        })
        .collect();

    Ok(Value::Array(items))
}

async fn peak_hours(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let rows = sqlx::query(
        r#"
        SELECT
            EXTRACT(HOUR FROM created_at AT TIME ZONE 'UTC')::INT AS hour,
            COUNT(*)::BIGINT AS order_count,
            COALESCE(SUM(net_payment_amount), 0) AS total_revenue
        FROM invoices
        WHERE cafe_id = $1
          AND is_deleted = FALSE
          AND created_at >= $2
          AND created_at <= $3
        GROUP BY hour
        ORDER BY hour ASC
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let hour = row.try_get::<i32, _>("hour")?;
            let order_count = row.try_get::<i64, _>("order_count")?;
            let total_revenue = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_revenue")?);
            let aov = if order_count > 0 {
                total_revenue / order_count as f64
            } else {
                0.0
            };
            Ok(json!({
                "hour": hour,
                "order_count": order_count,
                "total_revenue": round_2(total_revenue),
                "average_order_value": round_2(aov),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn category_sales(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let sql = format!(
        r#"
        SELECT
            COALESCE(mc.name, 'Uncategorized') AS category_name,
            COALESCE(SUM(ii.quantity), 0)::BIGINT AS quantity_sold,
            COALESCE(SUM(ii.total_price), 0) AS total_amount,
            COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS total_cost
        FROM invoice_items ii
        INNER JOIN invoices i ON i.id = ii.invoice_id
        {ITEM_COST_JOINS}
        LEFT JOIN menu_categories mc ON mc.id = COALESCE(mi_direct.category_id, mi_var.category_id)
        WHERE i.cafe_id = $1
          AND i.is_deleted = FALSE
          AND i.created_at >= $2
          AND i.created_at <= $3
        GROUP BY COALESCE(mc.name, 'Uncategorized')
        ORDER BY total_amount DESC
        "#
    );

    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let category_name = row.try_get::<String, _>("category_name")?;
            let quantity_sold = row.try_get::<i64, _>("quantity_sold")?;
            let total_amount = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_amount")?);
            let total_cost = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_cost")?);
            Ok(json!({
                "category_name": category_name,
                "quantity_sold": quantity_sold,
                "total_amount": round_2(total_amount),
                "total_cost": round_2(total_cost),
                "profit": round_2(total_amount - total_cost),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn order_types(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let rows = sqlx::query(
        r#"
        SELECT
            order_type,
            COUNT(*) FILTER (WHERE is_canceled = FALSE AND status <> 'cancelled')::BIGINT AS completed_orders,
            COUNT(*) FILTER (WHERE is_canceled = TRUE OR status = 'cancelled')::BIGINT AS canceled_orders,
            COALESCE(SUM(CASE WHEN is_canceled = FALSE AND status <> 'cancelled' THEN grand_total ELSE 0 END), 0) AS total_revenue,
            COALESCE(SUM(CASE WHEN is_canceled = TRUE OR status = 'cancelled' THEN grand_total ELSE 0 END), 0) AS canceled_amount
        FROM orders
        WHERE cafe_id = $1
          AND is_deleted = FALSE
          AND created_at >= $2
          AND created_at <= $3
        GROUP BY order_type
        ORDER BY total_revenue DESC
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let order_type = row.try_get::<String, _>("order_type")?;
            let completed_orders = row.try_get::<i64, _>("completed_orders")?;
            let canceled_orders = row.try_get::<i64, _>("canceled_orders")?;
            let total_revenue = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_revenue")?);
            let canceled_amount =
                decimal_to_f64(row.try_get::<Option<Decimal>, _>("canceled_amount")?);
            let aov = if completed_orders > 0 {
                total_revenue / completed_orders as f64
            } else {
                0.0
            };
            Ok(json!({
                "order_type": order_type,
                "completed_orders": completed_orders,
                "canceled_orders": canceled_orders,
                "total_revenue": round_2(total_revenue),
                "canceled_amount": round_2(canceled_amount),
                "average_order_value": round_2(aov),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn customer_insights(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let rows = sqlx::query(
        r#"
        SELECT
            c.id AS customer_id,
            COALESCE(NULLIF(TRIM(c.name), ''), c.phone_number) AS customer_name,
            c.phone_number,
            COUNT(i.id)::BIGINT AS order_count,
            COALESCE(SUM(i.net_payment_amount), 0) AS total_spent,
            COALESCE(cl.tier, 'Bronze') AS loyalty_tier,
            COALESCE(cl.points_balance, 0)::BIGINT AS points_balance
        FROM invoices i
        INNER JOIN customers c ON c.id = i.customer_id
        LEFT JOIN customer_loyalty cl ON cl.customer_id = c.id AND cl.cafe_id = i.cafe_id
        WHERE i.cafe_id = $1
          AND i.is_deleted = FALSE
          AND i.created_at >= $2
          AND i.created_at <= $3
        GROUP BY c.id, c.name, c.phone_number, cl.tier, cl.points_balance
        ORDER BY total_spent DESC
        LIMIT 100
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let customer_id = row.try_get::<i64, _>("customer_id")?;
            let customer_name = row.try_get::<String, _>("customer_name")?;
            let phone_number = row.try_get::<String, _>("phone_number")?;
            let order_count = row.try_get::<i64, _>("order_count")?;
            let total_spent = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_spent")?);
            let loyalty_tier = row.try_get::<String, _>("loyalty_tier")?;
            let points_balance = row.try_get::<i64, _>("points_balance")?;
            let aov = if order_count > 0 {
                total_spent / order_count as f64
            } else {
                0.0
            };
            Ok(json!({
                "customer_id": customer_id,
                "customer_name": customer_name,
                "phone_number": phone_number,
                "order_count": order_count,
                "total_spent": round_2(total_spent),
                "avg_order_value": round_2(aov),
                "loyalty_tier": loyalty_tier,
                "points_balance": points_balance,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn table_performance(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let rows = sqlx::query(
        r#"
        SELECT
            COALESCE(ti.table_label, ti.table_no, o.table_name_text, 'Unassigned') AS table_name,
            COALESCE(MAX(ti.nos_of_chairs), 0)::INT AS seat_count,
            COUNT(o.id)::BIGINT AS order_count,
            COALESCE(SUM(o.grand_total), 0) AS total_revenue
        FROM orders o
        LEFT JOIN table_info ti ON ti.id = o.table_info_id
        WHERE o.cafe_id = $1
          AND o.is_deleted = FALSE
          AND o.is_canceled = FALSE
          AND o.status <> 'cancelled'
          AND o.created_at >= $2
          AND o.created_at <= $3
          AND (o.table_info_id IS NOT NULL OR NULLIF(TRIM(o.table_name_text), '') IS NOT NULL)
        GROUP BY COALESCE(ti.table_label, ti.table_no, o.table_name_text, 'Unassigned')
        ORDER BY total_revenue DESC
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let table_name = row.try_get::<String, _>("table_name")?;
            let seat_count = row.try_get::<i32, _>("seat_count")?;
            let order_count = row.try_get::<i64, _>("order_count")?;
            let total_revenue = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_revenue")?);
            let aov = if order_count > 0 {
                total_revenue / order_count as f64
            } else {
                0.0
            };
            Ok(json!({
                "table_name": table_name,
                "seat_count": seat_count,
                "order_count": order_count,
                "total_revenue": round_2(total_revenue),
                "avg_order_value": round_2(aov),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn discount_tax(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let format = ReportFormat::from_opt(query.format.as_deref());
    let p_expr = period_sql(format, "created_at");
    let sql = format!(
        r#"
        SELECT
            {p_expr} AS period,
            COUNT(*)::BIGINT AS invoice_count,
            COALESCE(SUM(total_cost), 0) AS gross_sales,
            COALESCE(SUM(discount_amount), 0) AS total_discount,
            COALESCE(SUM(taxable_amount), 0) AS taxable_amount,
            COALESCE(SUM(tax_cost), 0) AS total_tax,
            COALESCE(SUM(net_payment_amount), 0) AS net_total
        FROM invoices
        WHERE cafe_id = $1
          AND is_deleted = FALSE
          AND created_at >= $2
          AND created_at <= $3
        GROUP BY period
        ORDER BY period ASC
        "#
    );

    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let period = row.try_get::<String, _>("period")?;
            let invoice_count = row.try_get::<i64, _>("invoice_count")?;
            let gross_sales = decimal_to_f64(row.try_get::<Option<Decimal>, _>("gross_sales")?);
            let total_discount =
                decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_discount")?);
            let taxable_amount =
                decimal_to_f64(row.try_get::<Option<Decimal>, _>("taxable_amount")?);
            let total_tax = decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_tax")?);
            let net_total = decimal_to_f64(row.try_get::<Option<Decimal>, _>("net_total")?);
            let discount_rate_pct = if gross_sales > 0.0 {
                (total_discount / gross_sales) * 100.0
            } else {
                0.0
            };
            Ok(json!({
                "period": period,
                "invoice_count": invoice_count,
                "gross_sales": round_2(gross_sales),
                "total_discount": round_2(total_discount),
                "taxable_amount": round_2(taxable_amount),
                "total_tax": round_2(total_tax),
                "net_total": round_2(net_total),
                "discount_rate_pct": round_1(discount_rate_pct),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn staff_attendance(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let rows = sqlx::query(
        r#"
        SELECT
            e.id AS employee_id,
            e.name AS employee_name,
            COALESCE(e.position, '') AS position,
            COALESCE(e.salary, 0) AS monthly_salary,
            COUNT(a.id) FILTER (WHERE a.current_status = 0)::BIGINT AS present_days,
            COUNT(a.id) FILTER (WHERE a.current_status = 1)::BIGINT AS half_days,
            COUNT(a.id) FILTER (WHERE a.current_status = 2)::BIGINT AS absent_days,
            COUNT(a.id)::BIGINT AS total_records
        FROM employees e
        LEFT JOIN attendance a
            ON a.employee_id = e.id
           AND a.cafe_id = e.cafe_id
           AND a.is_deleted = FALSE
           AND COALESCE(a.check_in, a.created_at) >= $2
           AND COALESCE(a.check_in, a.created_at) <= $3
        WHERE e.cafe_id = $1
          AND e.is_deleted = FALSE
        GROUP BY e.id, e.name, e.position, e.salary
        ORDER BY e.name ASC
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let employee_id = row.try_get::<i64, _>("employee_id")?;
            let employee_name = row.try_get::<String, _>("employee_name")?;
            let position = row.try_get::<String, _>("position")?;
            let monthly_salary =
                decimal_to_f64(row.try_get::<Option<Decimal>, _>("monthly_salary")?);
            let present_days = row.try_get::<i64, _>("present_days")?;
            let half_days = row.try_get::<i64, _>("half_days")?;
            let absent_days = row.try_get::<i64, _>("absent_days")?;
            let total_records = row.try_get::<i64, _>("total_records")?;
            let attendance_rate_pct = if total_records > 0 {
                ((present_days as f64 + (half_days as f64 * 0.5)) / total_records as f64) * 100.0
            } else {
                0.0
            };
            Ok(json!({
                "employee_id": employee_id,
                "employee_name": employee_name,
                "position": position,
                "monthly_salary": round_2(monthly_salary),
                "present_days": present_days,
                "half_days": half_days,
                "absent_days": absent_days,
                "total_records": total_records,
                "attendance_rate_pct": round_1(attendance_rate_pct),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn inventory_stock(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let status_filter = query
        .status
        .as_deref()
        .map(str::trim)
        .unwrap_or("all")
        .to_lowercase();

    let rows = sqlx::query(
        r#"
        SELECT
            inv.id AS inventory_id,
            inv.name AS item_name,
            inv.purchase_unit,
            inv.current_stock,
            COALESCE(st.min_threshold, 5) AS min_threshold,
            COALESCE(st.reorder_quantity, 20) AS reorder_quantity,
            sa.severity AS active_alert_severity
        FROM inventory inv
        LEFT JOIN stock_thresholds st
            ON st.inventory_id = inv.id AND st.cafe_id = inv.cafe_id
        LEFT JOIN LATERAL (
            SELECT severity
            FROM stock_alerts
            WHERE cafe_id = inv.cafe_id
              AND inventory_id = inv.id
              AND status = 'active'
            ORDER BY created_date DESC
            LIMIT 1
        ) sa ON TRUE
        WHERE inv.cafe_id = $1
          AND inv.is_enabled = TRUE
          AND (
              $2 = 'all'
              OR ($2 = 'out' AND inv.current_stock <= 0)
              OR ($2 = 'low' AND inv.current_stock > 0 AND inv.current_stock <= COALESCE(st.min_threshold, 5))
          )
        ORDER BY inv.current_stock ASC, inv.name ASC
        "#,
    )
    .bind(cafe_id)
    .bind(status_filter)
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let inventory_id = row.try_get::<i64, _>("inventory_id")?;
            let item_name = row.try_get::<String, _>("item_name")?;
            let purchase_unit = row.try_get::<String, _>("purchase_unit")?;
            let current_stock = decimal_to_f64(row.try_get::<Option<Decimal>, _>("current_stock")?);
            let min_threshold = decimal_to_f64(row.try_get::<Option<Decimal>, _>("min_threshold")?);
            let reorder_quantity =
                decimal_to_f64(row.try_get::<Option<Decimal>, _>("reorder_quantity")?);
            let db_severity = row.try_get::<Option<String>, _>("active_alert_severity")?;
            let alert_severity = db_severity.unwrap_or_else(|| {
                if current_stock <= 0.0 {
                    "out_of_stock".to_string()
                } else if current_stock <= min_threshold {
                    "critical".to_string()
                } else {
                    "ok".to_string()
                }
            });
            Ok(json!({
                "inventory_id": inventory_id,
                "item_name": item_name,
                "purchase_unit": purchase_unit,
                "current_stock": current_stock,
                "min_threshold": min_threshold,
                "reorder_quantity": reorder_quantity,
                "alert_severity": alert_severity,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn purchases(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let format = ReportFormat::from_opt(query.format.as_deref());
    let p_expr = period_sql(format, "p.purchase_date_time");
    let sql = format!(
        r#"
        SELECT
            COALESCE(p.name, inv.name, 'Unknown Item') AS item_name,
            COALESCE(p.purchase_unit, inv.purchase_unit, 'units') AS purchase_unit,
            COALESCE(SUM(p.purchase_qty), 0) AS total_qty,
            COALESCE(SUM(p.purchase_price), 0) AS total_cost,
            {p_expr} AS period
        FROM purchase p
        LEFT JOIN inventory inv ON inv.id = p.inventory_id
        WHERE p.cafe_id = $1
          AND p.purchase_date_time >= $2
          AND p.purchase_date_time <= $3
        GROUP BY
            COALESCE(p.name, inv.name, 'Unknown Item'),
            COALESCE(p.purchase_unit, inv.purchase_unit, 'units'),
            period
        ORDER BY period ASC, total_cost DESC
        "#
    );

    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            Ok(json!({
                "item_name": row.try_get::<String, _>("item_name")?,
                "purchase_unit": row.try_get::<String, _>("purchase_unit")?,
                "total_qty": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_qty")?)),
                "total_cost": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_cost")?)),
                "period": row.try_get::<String, _>("period")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn expenditures(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let format = ReportFormat::from_opt(query.format.as_deref());
    let p_expr = period_sql(format, "date");
    let sql = format!(
        r#"
        SELECT
            category_name,
            type,
            COALESCE(SUM(amount), 0) AS total_amount,
            COUNT(*)::BIGINT AS entry_count,
            {p_expr} AS period
        FROM expenditures
        WHERE cafe_id = $1
          AND is_deleted = FALSE
          AND date >= $2
          AND date <= $3
        GROUP BY category_name, type, period
        ORDER BY period ASC, total_amount DESC
        "#
    );

    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            Ok(json!({
                "category_name": row.try_get::<String, _>("category_name")?,
                "type": row.try_get::<String, _>("type")?,
                "total_amount": round_2(decimal_to_f64(row.try_get::<Option<Decimal>, _>("total_amount")?)),
                "entry_count": row.try_get::<i64, _>("entry_count")?,
                "period": row.try_get::<String, _>("period")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}

async fn stock_adjustments(
    pool: &PgPool,
    cafe_id: i64,
    query: &ReportQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let (from, to) = resolve_date_range(query, meta, 30)?;
    let rows = sqlx::query(
        r#"
        SELECT
            sa.id,
            sa.inventory_id,
            COALESCE(sa.inventory_name, inv.name, 'Unknown Item') AS inventory_name,
            (sa.adjustment_type = 'add') AS is_addition,
            sa.adjusted_qty,
            sa.previous_stock,
            sa.new_stock,
            COALESCE(sa.reason, '') AS reason,
            sa.created_at AS created_date
        FROM inventory_stock_adjustments sa
        LEFT JOIN inventory inv ON inv.id = sa.inventory_id
        WHERE sa.cafe_id = $1
          AND sa.created_at >= $2
          AND sa.created_at <= $3
        ORDER BY sa.created_at DESC
        LIMIT 500
        "#,
    )
    .bind(cafe_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::internal(meta, e))?;

    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            Ok(json!({
                "id": row.try_get::<i64, _>("id")?,
                "inventory_id": row.try_get::<i64, _>("inventory_id")?,
                "inventory_name": row.try_get::<String, _>("inventory_name")?,
                "is_addition": row.try_get::<bool, _>("is_addition")?,
                "adjusted_qty": decimal_to_f64(row.try_get::<Option<Decimal>, _>("adjusted_qty")?),
                "previous_stock": decimal_to_f64(row.try_get::<Option<Decimal>, _>("previous_stock")?),
                "new_stock": decimal_to_f64(row.try_get::<Option<Decimal>, _>("new_stock")?),
                "reason": row.try_get::<String, _>("reason")?,
                "created_date": row.try_get::<DateTime<Utc>, _>("created_date")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(Value::Array(items))
}
