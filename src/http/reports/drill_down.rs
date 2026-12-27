use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

use super::{ReportFormat, ReportQuery, decimal_to_f64, period_sql, resolve_date_range, round_2};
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

#[derive(Debug, Default, Deserialize)]
pub struct DrillDownQuery {
    pub from: Option<String>,
    pub to: Option<String>,
    pub kind: Option<String>,
    pub period: Option<String>,
    pub format: Option<String>,
    pub payment_method: Option<String>,
    pub hour: Option<i32>,
    pub category_name: Option<String>,
    pub item_name: Option<String>,
    pub order_type: Option<String>,
    pub customer_id: Option<i64>,
    pub table_name: Option<String>,
    pub employee_id: Option<i64>,
    pub inventory_id: Option<i64>,
    #[serde(rename = "type")]
    pub entry_type: Option<String>,
}

impl DrillDownQuery {
    fn as_report_query(&self) -> ReportQuery {
        ReportQuery {
            from: self.from.clone(),
            to: self.to.clone(),
            limit: None,
            forecast_days: None,
            format: self.format.clone(),
            item_name: self.item_name.clone(),
            status: None,
            today_start: None,
            today_end: None,
            yesterday_start: None,
            yesterday_end: None,
        }
    }
}

pub async fn handle_drill_down(
    pool: &PgPool,
    auth: &AuthContext,
    drill_down_name: &str,
    query: &DrillDownQuery,
    meta: RequestMeta,
) -> Result<Option<Value>, ApiError> {
    let val = match drill_down_name {
        "period-sales" => period_sales(pool, auth.cafe_id, query, meta).await?,
        "category-items" => category_items(pool, auth.cafe_id, query, meta).await?,
        "menu-item" => menu_item(pool, auth.cafe_id, query, meta).await?,
        "order-channel" => order_channel(pool, auth.cafe_id, query, meta).await?,
        "customer" => customer(pool, auth.cafe_id, query, meta).await?,
        "table" => table(pool, auth.cafe_id, query, meta).await?,
        "staff-shift" => staff_shift(pool, auth.cafe_id, query, meta).await?,
        "inventory-ledger" => inventory_ledger(pool, auth.cafe_id, query, meta).await?,
        "expenditure" => expenditure(pool, auth.cafe_id, query, meta).await?,
        _ => return Ok(None),
    };
    Ok(Some(val))
}

fn normalize_order_type(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "dine-in" | "dine_in" | "dinein" => "dine_in".to_string(),
        "takeaway" | "take-away" | "take_away" => "takeaway".to_string(),
        "delivery" => "delivery".to_string(),
        other => other.to_string(),
    }
}

async fn period_sales(
    pool: &PgPool,
    cafe_id: i64,
    query: &DrillDownQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let rq = query.as_report_query();
    let (from, to) = resolve_date_range(&rq, meta, 30)?;
    let kind = query
        .kind
        .as_deref()
        .map(str::trim)
        .unwrap_or("period")
        .to_lowercase();
    let format = ReportFormat::from_opt(query.format.as_deref());
    let p_expr = period_sql(format, "i.created_at");

    let period_filter = if kind == "period" {
        query
            .period
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let payment_filter = if kind == "paymentmode" {
        query
            .payment_method
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let hour_filter = if kind == "peakhour" { query.hour } else { None };

    let where_clause = format!(
        r#"
        i.cafe_id = $1
        AND i.is_deleted = FALSE
        AND i.created_at >= $2
        AND i.created_at <= $3
        AND ($4::TEXT IS NULL OR {p_expr} = $4)
        AND ($5::INT IS NULL OR EXTRACT(HOUR FROM i.created_at AT TIME ZONE 'UTC')::INT = $5)
        AND (
            $6::TEXT IS NULL
            OR EXISTS (
                SELECT 1 FROM payment_transactions pt
                LEFT JOIN payment_modes pm ON pm.id = pt.payment_mode_id
                WHERE pt.invoice_id = i.id
                  AND pt.payment_status = 'success'
                  AND LOWER(COALESCE(NULLIF(TRIM(pt.payment_method_name), ''), pm.payment_method_name, 'Other')) = LOWER($6)
            )
            OR (
                NOT EXISTS (
                    SELECT 1 FROM payment_transactions pt
                    WHERE pt.invoice_id = i.id AND pt.payment_status = 'success'
                )
                AND LOWER(COALESCE(NULLIF(TRIM(i.payment_method_name), ''), 'Cash')) = LOWER($6)
            )
        )
        "#
    );

    let summary_sql = format!(
        r#"
        SELECT
            COUNT(*)::BIGINT AS total_invoices,
            COALESCE(SUM(i.total_cost), 0) AS gross_sales,
            COALESCE(SUM(i.discount_amount), 0) AS total_discount,
            COALESCE(SUM(i.taxable_amount), 0) AS taxable_amount,
            COALESCE(SUM(i.tax_cost), 0) AS total_tax,
            COALESCE(SUM(i.net_payment_amount), 0) AS net_total
        FROM invoices i
        WHERE {where_clause}
        "#
    );
    let cost_sql = format!(
        r#"
        SELECT COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS total_cost
        FROM invoice_items ii
        INNER JOIN invoices i ON i.id = ii.invoice_id
        {ITEM_COST_JOINS}
        WHERE {where_clause}
        "#
    );
    let invoices_sql = format!(
        r#"
        SELECT
            i.id,
            i.invoice_number,
            i.customer_name,
            COALESCE(NULLIF(TRIM(i.payment_method_name), ''), 'Cash') AS payment_method,
            i.net_payment_amount,
            i.discount_amount,
            i.tax_cost,
            i.created_at
        FROM invoices i
        WHERE {where_clause}
        ORDER BY i.created_at DESC
        LIMIT 100
        "#
    );
    let top_items_sql = format!(
        r#"
        SELECT
            ii.item_name,
            COALESCE(SUM(ii.quantity), 0)::BIGINT AS total_quantity,
            COALESCE(SUM(ii.total_price), 0) AS total_revenue,
            COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS total_cost
        FROM invoice_items ii
        INNER JOIN invoices i ON i.id = ii.invoice_id
        {ITEM_COST_JOINS}
        WHERE {where_clause}
        GROUP BY ii.item_name
        ORDER BY total_revenue DESC
        LIMIT 15
        "#
    );
    let splits_sql = format!(
        r#"
        WITH filtered_invoices AS (
            SELECT i.id, i.payment_method_name, i.payment_mode_id, i.net_payment_amount
            FROM invoices i
            WHERE {where_clause}
        ),
        splits AS (
            SELECT
                COALESCE(NULLIF(TRIM(pt.payment_method_name), ''), pm.payment_method_name, 'Other') AS payment_method,
                pt.invoice_id,
                pt.amount
            FROM payment_transactions pt
            INNER JOIN filtered_invoices fi ON fi.id = pt.invoice_id
            LEFT JOIN payment_modes pm ON pm.id = pt.payment_mode_id
            WHERE pt.payment_status = 'success'
            UNION ALL
            SELECT
                COALESCE(NULLIF(TRIM(fi.payment_method_name), ''), pm.payment_method_name, 'Cash') AS payment_method,
                fi.id AS invoice_id,
                fi.net_payment_amount AS amount
            FROM filtered_invoices fi
            LEFT JOIN payment_modes pm ON pm.id = fi.payment_mode_id
            WHERE NOT EXISTS (
                SELECT 1 FROM payment_transactions pt
                WHERE pt.invoice_id = fi.id AND pt.payment_status = 'success'
            )
        )
        SELECT
            payment_method,
            COUNT(DISTINCT invoice_id)::BIGINT AS invoice_count,
            COALESCE(SUM(amount), 0) AS total_amount
        FROM splits
        GROUP BY payment_method
        ORDER BY total_amount DESC
        "#
    );

    let (summary_row, total_cost, invoice_rows, top_item_rows, split_rows) = tokio::try_join!(
        async {
            sqlx::query(&summary_sql)
                .bind(cafe_id)
                .bind(from)
                .bind(to)
                .bind(period_filter)
                .bind(hour_filter)
                .bind(payment_filter)
                .fetch_one(pool)
                .await
                .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query_scalar::<_, Option<Decimal>>(&cost_sql)
                .bind(cafe_id)
                .bind(from)
                .bind(to)
                .bind(period_filter)
                .bind(hour_filter)
                .bind(payment_filter)
                .fetch_one(pool)
                .await
                .map(decimal_to_f64)
                .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(&invoices_sql)
                .bind(cafe_id)
                .bind(from)
                .bind(to)
                .bind(period_filter)
                .bind(hour_filter)
                .bind(payment_filter)
                .fetch_all(pool)
                .await
                .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(&top_items_sql)
                .bind(cafe_id)
                .bind(from)
                .bind(to)
                .bind(period_filter)
                .bind(hour_filter)
                .bind(payment_filter)
                .fetch_all(pool)
                .await
                .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(&splits_sql)
                .bind(cafe_id)
                .bind(from)
                .bind(to)
                .bind(period_filter)
                .bind(hour_filter)
                .bind(payment_filter)
                .fetch_all(pool)
                .await
                .map_err(|e| ApiError::internal(meta, e))
        }
    )?;

    let invoices: Vec<Value> = invoice_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "invoice_number": r.try_get::<String, _>("invoice_number")?,
                "customer_name": r.try_get::<Option<String>, _>("customer_name")?,
                "payment_method": r.try_get::<String, _>("payment_method")?,
                "net_total": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("net_payment_amount")?)),
                "discount_amount": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("discount_amount")?)),
                "tax_cost": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("tax_cost")?)),
                "created_at": r.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    let top_items: Vec<Value> = top_item_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "item_name": r.try_get::<String, _>("item_name")?,
                "total_quantity": r.try_get::<i64, _>("total_quantity")?,
                "total_revenue": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("total_revenue")?)),
                "total_cost": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("total_cost")?)),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    let payment_splits: Vec<Value> = split_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "payment_method": r.try_get::<String, _>("payment_method")?,
                "invoice_count": r.try_get::<i64, _>("invoice_count")?,
                "total_amount": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("total_amount")?)),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(json!({
        "total_invoices": summary_row.try_get::<i64, _>("total_invoices").map_err(|e| ApiError::internal(meta, e))?,
        "gross_sales": round_2(decimal_to_f64(summary_row.try_get::<Option<Decimal>, _>("gross_sales").map_err(|e| ApiError::internal(meta, e))?)),
        "total_discount": round_2(decimal_to_f64(summary_row.try_get::<Option<Decimal>, _>("total_discount").map_err(|e| ApiError::internal(meta, e))?)),
        "taxable_amount": round_2(decimal_to_f64(summary_row.try_get::<Option<Decimal>, _>("taxable_amount").map_err(|e| ApiError::internal(meta, e))?)),
        "total_tax": round_2(decimal_to_f64(summary_row.try_get::<Option<Decimal>, _>("total_tax").map_err(|e| ApiError::internal(meta, e))?)),
        "net_total": round_2(decimal_to_f64(summary_row.try_get::<Option<Decimal>, _>("net_total").map_err(|e| ApiError::internal(meta, e))?)),
        "total_cost": round_2(total_cost),
        "invoices": invoices,
        "top_items": top_items,
        "payment_splits": payment_splits,
    }))
}

async fn category_items(
    pool: &PgPool,
    cafe_id: i64,
    query: &DrillDownQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let rq = query.as_report_query();
    let (from, to) = resolve_date_range(&rq, meta, 30)?;
    let category_name = query
        .category_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::validation(meta, "`category_name` is required.", "category_name")
        })?;

    let sql = format!(
        r#"
        SELECT
            ii.item_name,
            COALESCE(SUM(ii.quantity), 0)::BIGINT AS total_quantity,
            COALESCE(SUM(ii.total_price), 0) AS total_revenue,
            COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS total_cost
        FROM invoice_items ii
        INNER JOIN invoices i ON i.id = ii.invoice_id
        {ITEM_COST_JOINS}
        LEFT JOIN menu_categories mc ON mc.id = COALESCE(mi_direct.category_id, mi_var.category_id)
        WHERE i.cafe_id = $1
          AND i.is_deleted = FALSE
          AND i.created_at >= $2
          AND i.created_at <= $3
          AND LOWER(COALESCE(mc.name, 'Uncategorized')) = LOWER($4)
        GROUP BY ii.item_name
        ORDER BY total_revenue DESC
        LIMIT 100
        "#
    );

    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .bind(category_name)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let mut total_quantity = 0_i64;
    let mut total_revenue = 0.0_f64;
    let mut total_cost = 0.0_f64;
    let mut items = Vec::with_capacity(rows.len());

    for r in rows {
        let qty = r
            .try_get::<i64, _>("total_quantity")
            .map_err(|e| ApiError::internal(meta, e))?;
        let rev = decimal_to_f64(
            r.try_get::<Option<Decimal>, _>("total_revenue")
                .map_err(|e| ApiError::internal(meta, e))?,
        );
        let cost = decimal_to_f64(
            r.try_get::<Option<Decimal>, _>("total_cost")
                .map_err(|e| ApiError::internal(meta, e))?,
        );
        total_quantity += qty;
        total_revenue += rev;
        total_cost += cost;
        items.push(json!({
            "item_name": r.try_get::<String, _>("item_name").map_err(|e| ApiError::internal(meta, e))?,
            "total_quantity": qty,
            "total_revenue": round_2(rev),
            "total_cost": round_2(cost),
            "profit": round_2(rev - cost),
        }));
    }

    Ok(json!({
        "category_name": category_name,
        "total_quantity": total_quantity,
        "total_revenue": round_2(total_revenue),
        "total_cost": round_2(total_cost),
        "items": items,
    }))
}

async fn menu_item(
    pool: &PgPool,
    cafe_id: i64,
    query: &DrillDownQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let rq = query.as_report_query();
    let (from, to) = resolve_date_range(&rq, meta, 30)?;
    let item_name = query
        .item_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::validation(meta, "`item_name` is required.", "item_name"))?;

    let summary_sql = format!(
        r#"
        SELECT
            COALESCE(MAX(mc.name), 'Uncategorized') AS category_name,
            COALESCE(SUM(ii.quantity), 0)::BIGINT AS total_quantity,
            COALESCE(SUM(ii.total_price), 0) AS total_revenue,
            COALESCE(SUM(ii.quantity * {COST_EXPR}), 0) AS total_cost,
            COUNT(DISTINCT i.id)::BIGINT AS invoice_count
        FROM invoice_items ii
        INNER JOIN invoices i ON i.id = ii.invoice_id
        {ITEM_COST_JOINS}
        LEFT JOIN menu_categories mc ON mc.id = COALESCE(mi_direct.category_id, mi_var.category_id)
        WHERE i.cafe_id = $1
          AND i.is_deleted = FALSE
          AND i.created_at >= $2
          AND i.created_at <= $3
          AND LOWER(ii.item_name) = LOWER($4)
        "#
    );

    let lines_sql = format!(
        r#"
        SELECT
            i.id AS invoice_id,
            i.invoice_number,
            i.customer_name,
            ii.quantity,
            ii.selling_price,
            ii.total_price,
            (ii.quantity * {COST_EXPR}) AS line_cost,
            (ii.order_item_id IS NULL) AS is_direct_checkout,
            i.created_at
        FROM invoice_items ii
        INNER JOIN invoices i ON i.id = ii.invoice_id
        {ITEM_COST_JOINS}
        WHERE i.cafe_id = $1
          AND i.is_deleted = FALSE
          AND i.created_at >= $2
          AND i.created_at <= $3
          AND LOWER(ii.item_name) = LOWER($4)
        ORDER BY i.created_at DESC
        LIMIT 100
        "#
    );

    let (summary_row, line_rows) = tokio::try_join!(
        async {
            sqlx::query(&summary_sql)
                .bind(cafe_id)
                .bind(from)
                .bind(to)
                .bind(item_name)
                .fetch_one(pool)
                .await
                .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(&lines_sql)
                .bind(cafe_id)
                .bind(from)
                .bind(to)
                .bind(item_name)
                .fetch_all(pool)
                .await
                .map_err(|e| ApiError::internal(meta, e))
        }
    )?;

    let recent_lines: Vec<Value> = line_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "invoice_id": r.try_get::<i64, _>("invoice_id")?,
                "invoice_number": r.try_get::<String, _>("invoice_number")?,
                "customer_name": r.try_get::<Option<String>, _>("customer_name")?,
                "quantity": r.try_get::<i32, _>("quantity")?,
                "selling_price": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("selling_price")?)),
                "total_price": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("total_price")?)),
                "line_cost": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("line_cost")?)),
                "is_direct_checkout": r.try_get::<bool, _>("is_direct_checkout")?,
                "created_at": r.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(json!({
        "item_name": item_name,
        "category_name": summary_row.try_get::<String, _>("category_name").map_err(|e| ApiError::internal(meta, e))?,
        "total_quantity": summary_row.try_get::<i64, _>("total_quantity").map_err(|e| ApiError::internal(meta, e))?,
        "total_revenue": round_2(decimal_to_f64(summary_row.try_get::<Option<Decimal>, _>("total_revenue").map_err(|e| ApiError::internal(meta, e))?)),
        "total_cost": round_2(decimal_to_f64(summary_row.try_get::<Option<Decimal>, _>("total_cost").map_err(|e| ApiError::internal(meta, e))?)),
        "invoice_count": summary_row.try_get::<i64, _>("invoice_count").map_err(|e| ApiError::internal(meta, e))?,
        "recent_lines": recent_lines,
    }))
}

async fn order_channel(
    pool: &PgPool,
    cafe_id: i64,
    query: &DrillDownQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let rq = query.as_report_query();
    let (from, to) = resolve_date_range(&rq, meta, 30)?;
    let raw_type = query
        .order_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::validation(meta, "`order_type` is required.", "order_type"))?;
    let order_type = normalize_order_type(raw_type);

    let (summary_row, order_rows, top_item_rows) = tokio::try_join!(
        async {
            sqlx::query(
                r#"
                SELECT
                    COUNT(*) FILTER (WHERE is_canceled = FALSE AND status <> 'cancelled')::BIGINT AS completed_orders,
                    COUNT(*) FILTER (WHERE is_canceled = TRUE OR status = 'cancelled')::BIGINT AS canceled_orders,
                    COALESCE(SUM(CASE WHEN is_canceled = FALSE AND status <> 'cancelled' THEN grand_total ELSE 0 END), 0) AS total_revenue,
                    COALESCE(SUM(CASE WHEN is_canceled = TRUE OR status = 'cancelled' THEN grand_total ELSE 0 END), 0) AS canceled_amount
                FROM orders
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND order_type = $2
                  AND created_at >= $3
                  AND created_at <= $4
                "#,
            )
            .bind(cafe_id)
            .bind(&order_type)
            .bind(from)
            .bind(to)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    id,
                    table_name_text,
                    customer_name,
                    status,
                    is_canceled,
                    grand_total,
                    created_at
                FROM orders
                WHERE cafe_id = $1
                  AND is_deleted = FALSE
                  AND order_type = $2
                  AND created_at >= $3
                  AND created_at <= $4
                ORDER BY created_at DESC
                LIMIT 100
                "#,
            )
            .bind(cafe_id)
            .bind(&order_type)
            .bind(from)
            .bind(to)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    oi.item_name,
                    COALESCE(SUM(oi.quantity), 0)::BIGINT AS total_quantity,
                    COALESCE(SUM(oi.quantity * oi.selling_price), 0) AS total_revenue
                FROM order_items oi
                INNER JOIN orders o ON o.id = oi.order_id
                WHERE o.cafe_id = $1
                  AND o.is_deleted = FALSE
                  AND o.is_canceled = FALSE
                  AND o.status <> 'cancelled'
                  AND oi.status <> 'cancelled'
                  AND o.order_type = $2
                  AND o.created_at >= $3
                  AND o.created_at <= $4
                GROUP BY oi.item_name
                ORDER BY total_quantity DESC
                LIMIT 15
                "#,
            )
            .bind(cafe_id)
            .bind(&order_type)
            .bind(from)
            .bind(to)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        }
    )?;

    let orders: Vec<Value> = order_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "table_name": r.try_get::<Option<String>, _>("table_name_text")?,
                "customer_name": r.try_get::<Option<String>, _>("customer_name")?,
                "status": r.try_get::<String, _>("status")?,
                "is_canceled": r.try_get::<bool, _>("is_canceled")?,
                "grand_total": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("grand_total")?)),
                "created_at": r.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    let top_items: Vec<Value> = top_item_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "item_name": r.try_get::<String, _>("item_name")?,
                "total_quantity": r.try_get::<i64, _>("total_quantity")?,
                "total_revenue": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("total_revenue")?)),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(json!({
        "order_type": order_type,
        "completed_orders": summary_row.try_get::<i64, _>("completed_orders").map_err(|e| ApiError::internal(meta, e))?,
        "canceled_orders": summary_row.try_get::<i64, _>("canceled_orders").map_err(|e| ApiError::internal(meta, e))?,
        "total_revenue": round_2(decimal_to_f64(summary_row.try_get::<Option<Decimal>, _>("total_revenue").map_err(|e| ApiError::internal(meta, e))?)),
        "canceled_amount": round_2(decimal_to_f64(summary_row.try_get::<Option<Decimal>, _>("canceled_amount").map_err(|e| ApiError::internal(meta, e))?)),
        "orders": orders,
        "top_items": top_items,
    }))
}

async fn customer(
    pool: &PgPool,
    cafe_id: i64,
    query: &DrillDownQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let rq = query.as_report_query();
    let (from, to) = resolve_date_range(&rq, meta, 30)?;
    let customer_id = query
        .customer_id
        .ok_or_else(|| ApiError::validation(meta, "`customer_id` is required.", "customer_id"))?;

    let (profile_row, period_row, invoice_rows, favorite_rows, loyalty_rows) = tokio::try_join!(
        async {
            sqlx::query(
                r#"
                SELECT
                    c.id,
                    COALESCE(NULLIF(TRIM(c.name), ''), c.phone_number) AS customer_name,
                    c.phone_number,
                    COALESCE(cl.tier, 'Bronze') AS loyalty_tier,
                    COALESCE(cl.points_balance, 0)::BIGINT AS points_balance,
                    COALESCE(cl.lifetime_points_earned, 0)::BIGINT AS lifetime_earned,
                    COALESCE(cl.lifetime_points_redeemed, 0)::BIGINT AS lifetime_redeemed,
                    COALESCE(cl.total_spent, 0) AS all_time_spent,
                    COALESCE(cl.total_visits, 0)::BIGINT AS all_time_visits
                FROM customers c
                LEFT JOIN customer_loyalty cl ON cl.customer_id = c.id AND cl.cafe_id = c.cafe_id
                WHERE c.cafe_id = $1 AND c.id = $2
                "#,
            )
            .bind(cafe_id)
            .bind(customer_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    COUNT(*)::BIGINT AS period_orders,
                    COALESCE(SUM(net_payment_amount), 0) AS period_spent
                FROM invoices
                WHERE cafe_id = $1
                  AND customer_id = $2
                  AND is_deleted = FALSE
                  AND created_at >= $3
                  AND created_at <= $4
                "#,
            )
            .bind(cafe_id)
            .bind(customer_id)
            .bind(from)
            .bind(to)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    id,
                    invoice_number,
                    COALESCE(NULLIF(TRIM(payment_method_name), ''), 'Cash') AS payment_method,
                    net_payment_amount,
                    created_at
                FROM invoices
                WHERE cafe_id = $1
                  AND customer_id = $2
                  AND is_deleted = FALSE
                  AND created_at >= $3
                  AND created_at <= $4
                ORDER BY created_at DESC
                LIMIT 100
                "#,
            )
            .bind(cafe_id)
            .bind(customer_id)
            .bind(from)
            .bind(to)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    ii.item_name,
                    COALESCE(SUM(ii.quantity), 0)::BIGINT AS total_quantity,
                    COALESCE(SUM(ii.total_price), 0) AS total_revenue
                FROM invoice_items ii
                INNER JOIN invoices i ON i.id = ii.invoice_id
                WHERE i.cafe_id = $1
                  AND i.customer_id = $2
                  AND i.is_deleted = FALSE
                  AND i.created_at >= $3
                  AND i.created_at <= $4
                GROUP BY ii.item_name
                ORDER BY total_quantity DESC
                LIMIT 15
                "#,
            )
            .bind(cafe_id)
            .bind(customer_id)
            .bind(from)
            .bind(to)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    id,
                    transaction_type,
                    points,
                    bill_amount,
                    notes,
                    created_date
                FROM loyalty_transactions
                WHERE cafe_id = $1 AND customer_id = $2
                ORDER BY created_date DESC
                LIMIT 50
                "#,
            )
            .bind(cafe_id)
            .bind(customer_id)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        }
    )?;

    let profile = profile_row.ok_or_else(|| ApiError::not_found(meta))?;

    let invoices: Vec<Value> = invoice_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "invoice_number": r.try_get::<String, _>("invoice_number")?,
                "payment_method": r.try_get::<String, _>("payment_method")?,
                "net_total": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("net_payment_amount")?)),
                "created_at": r.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    let favorite_items: Vec<Value> = favorite_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "item_name": r.try_get::<String, _>("item_name")?,
                "total_quantity": r.try_get::<i64, _>("total_quantity")?,
                "total_revenue": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("total_revenue")?)),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    let loyalty_history: Vec<Value> = loyalty_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "transaction_type": r.try_get::<String, _>("transaction_type")?,
                "points": r.try_get::<i64, _>("points")?,
                "bill_amount": r.try_get::<Option<Decimal>, _>("bill_amount")?.map(|d| round_2(decimal_to_f64(Some(d)))),
                "notes": r.try_get::<Option<String>, _>("notes")?,
                "created_date": r.try_get::<DateTime<Utc>, _>("created_date")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(json!({
        "customer_id": customer_id,
        "customer_name": profile.try_get::<String, _>("customer_name").map_err(|e| ApiError::internal(meta, e))?,
        "phone_number": profile.try_get::<String, _>("phone_number").map_err(|e| ApiError::internal(meta, e))?,
        "loyalty_tier": profile.try_get::<String, _>("loyalty_tier").map_err(|e| ApiError::internal(meta, e))?,
        "points_balance": profile.try_get::<i64, _>("points_balance").map_err(|e| ApiError::internal(meta, e))?,
        "lifetime_earned": profile.try_get::<i64, _>("lifetime_earned").map_err(|e| ApiError::internal(meta, e))?,
        "lifetime_redeemed": profile.try_get::<i64, _>("lifetime_redeemed").map_err(|e| ApiError::internal(meta, e))?,
        "all_time_spent": round_2(decimal_to_f64(profile.try_get::<Option<Decimal>, _>("all_time_spent").map_err(|e| ApiError::internal(meta, e))?)),
        "all_time_visits": profile.try_get::<i64, _>("all_time_visits").map_err(|e| ApiError::internal(meta, e))?,
        "period_orders": period_row.try_get::<i64, _>("period_orders").map_err(|e| ApiError::internal(meta, e))?,
        "period_spent": round_2(decimal_to_f64(period_row.try_get::<Option<Decimal>, _>("period_spent").map_err(|e| ApiError::internal(meta, e))?)),
        "invoices": invoices,
        "favorite_items": favorite_items,
        "loyalty_history": loyalty_history,
    }))
}

async fn table(
    pool: &PgPool,
    cafe_id: i64,
    query: &DrillDownQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let rq = query.as_report_query();
    let (from, to) = resolve_date_range(&rq, meta, 30)?;
    let table_name = query
        .table_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::validation(meta, "`table_name` is required.", "table_name"))?;

    let (summary_row, order_rows, top_item_rows) = tokio::try_join!(
        async {
            sqlx::query(
                r#"
                SELECT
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
                  AND LOWER(COALESCE(ti.table_label, ti.table_no, o.table_name_text, 'Unassigned')) = LOWER($4)
                "#,
            )
            .bind(cafe_id)
            .bind(from)
            .bind(to)
            .bind(table_name)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    o.id,
                    o.customer_name,
                    o.status,
                    o.grand_total,
                    o.created_at
                FROM orders o
                LEFT JOIN table_info ti ON ti.id = o.table_info_id
                WHERE o.cafe_id = $1
                  AND o.is_deleted = FALSE
                  AND o.is_canceled = FALSE
                  AND o.status <> 'cancelled'
                  AND o.created_at >= $2
                  AND o.created_at <= $3
                  AND LOWER(COALESCE(ti.table_label, ti.table_no, o.table_name_text, 'Unassigned')) = LOWER($4)
                ORDER BY o.created_at DESC
                LIMIT 100
                "#,
            )
            .bind(cafe_id)
            .bind(from)
            .bind(to)
            .bind(table_name)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    oi.item_name,
                    COALESCE(SUM(oi.quantity), 0)::BIGINT AS total_quantity,
                    COALESCE(SUM(oi.quantity * oi.selling_price), 0) AS total_revenue
                FROM order_items oi
                INNER JOIN orders o ON o.id = oi.order_id
                LEFT JOIN table_info ti ON ti.id = o.table_info_id
                WHERE o.cafe_id = $1
                  AND o.is_deleted = FALSE
                  AND o.is_canceled = FALSE
                  AND o.status <> 'cancelled'
                  AND oi.status <> 'cancelled'
                  AND o.created_at >= $2
                  AND o.created_at <= $3
                  AND LOWER(COALESCE(ti.table_label, ti.table_no, o.table_name_text, 'Unassigned')) = LOWER($4)
                GROUP BY oi.item_name
                ORDER BY total_quantity DESC
                LIMIT 15
                "#,
            )
            .bind(cafe_id)
            .bind(from)
            .bind(to)
            .bind(table_name)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        }
    )?;

    let orders: Vec<Value> = order_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "customer_name": r.try_get::<Option<String>, _>("customer_name")?,
                "status": r.try_get::<String, _>("status")?,
                "grand_total": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("grand_total")?)),
                "created_at": r.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    let top_items: Vec<Value> = top_item_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "item_name": r.try_get::<String, _>("item_name")?,
                "total_quantity": r.try_get::<i64, _>("total_quantity")?,
                "total_revenue": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("total_revenue")?)),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(json!({
        "table_name": table_name,
        "seat_count": summary_row.try_get::<i32, _>("seat_count").map_err(|e| ApiError::internal(meta, e))?,
        "order_count": summary_row.try_get::<i64, _>("order_count").map_err(|e| ApiError::internal(meta, e))?,
        "total_revenue": round_2(decimal_to_f64(summary_row.try_get::<Option<Decimal>, _>("total_revenue").map_err(|e| ApiError::internal(meta, e))?)),
        "orders": orders,
        "top_items": top_items,
    }))
}

async fn staff_shift(
    pool: &PgPool,
    cafe_id: i64,
    query: &DrillDownQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let rq = query.as_report_query();
    let (from, to) = resolve_date_range(&rq, meta, 30)?;
    let employee_id = query
        .employee_id
        .ok_or_else(|| ApiError::validation(meta, "`employee_id` is required.", "employee_id"))?;

    let (emp_row, summary_row, log_rows, leave_rows) = tokio::try_join!(
        async {
            sqlx::query(
                r#"
                SELECT
                    name,
                    COALESCE(position, '') AS position,
                    COALESCE(salary, 0) AS monthly_salary,
                    joining_date,
                    COALESCE(working_hours, '') AS working_hours
                FROM employees
                WHERE cafe_id = $1 AND id = $2 AND is_deleted = FALSE
                "#,
            )
            .bind(cafe_id)
            .bind(employee_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                WITH attendance_summary AS (
                    SELECT
                        COUNT(*) FILTER (WHERE current_status = 0)::BIGINT AS present_days,
                        COUNT(*) FILTER (WHERE current_status = 1)::BIGINT AS half_days,
                        COUNT(*) FILTER (WHERE current_status = 2)::BIGINT AS absent_days,
                        COUNT(*)::BIGINT AS total_records
                    FROM attendance
                    WHERE cafe_id = $1
                      AND employee_id = $2
                      AND is_deleted = FALSE
                      AND COALESCE(check_in, created_at) >= $3
                      AND COALESCE(check_in, created_at) <= $4
                )
                SELECT present_days, half_days, absent_days, total_records
                FROM attendance_summary
                "#,
            )
            .bind(cafe_id)
            .bind(employee_id)
            .bind(from)
            .bind(to)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    id,
                    current_status,
                    check_in,
                    check_out,
                    employee_working_durations,
                    created_at
                FROM attendance
                WHERE cafe_id = $1
                  AND employee_id = $2
                  AND is_deleted = FALSE
                  AND COALESCE(check_in, created_at) >= $3
                  AND COALESCE(check_in, created_at) <= $4
                ORDER BY COALESCE(check_in, created_at) DESC
                LIMIT 200
                "#,
            )
            .bind(cafe_id)
            .bind(employee_id)
            .bind(from)
            .bind(to)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    id,
                    current_status,
                    start_date,
                    end_date,
                    reason
                FROM leaves
                WHERE cafe_id = $1
                  AND employee_id = $2
                  AND is_deleted = FALSE
                  AND end_date >= $3::DATE
                  AND start_date <= $4::DATE
                ORDER BY start_date DESC
                LIMIT 200
                "#,
            )
            .bind(cafe_id)
            .bind(employee_id)
            .bind(from.date_naive())
            .bind(to.date_naive())
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        }
    )?;

    let emp = emp_row.ok_or_else(|| ApiError::not_found(meta))?;

    let attendance_logs: Vec<Value> = log_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "status": r.try_get::<i16, _>("current_status")?,
                "check_in": r.try_get::<Option<DateTime<Utc>>, _>("check_in")?,
                "check_out": r.try_get::<Option<DateTime<Utc>>, _>("check_out")?,
                "working_duration": r.try_get::<Option<String>, _>("employee_working_durations")?,
                "created_at": r.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    let leaves: Vec<Value> = leave_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "status": r.try_get::<i16, _>("current_status")?,
                "start_date": r.try_get::<NaiveDate, _>("start_date")?.to_string(),
                "end_date": r.try_get::<NaiveDate, _>("end_date")?.to_string(),
                "reason": r.try_get::<Option<String>, _>("reason")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(json!({
        "employee_id": employee_id,
        "employee_name": emp.try_get::<String, _>("name").map_err(|e| ApiError::internal(meta, e))?,
        "position": emp.try_get::<String, _>("position").map_err(|e| ApiError::internal(meta, e))?,
        "monthly_salary": round_2(decimal_to_f64(emp.try_get::<Option<Decimal>, _>("monthly_salary").map_err(|e| ApiError::internal(meta, e))?)),
        "joining_date": emp.try_get::<Option<NaiveDate>, _>("joining_date").map_err(|e| ApiError::internal(meta, e))?.map(|d| d.to_string()),
        "working_hours": emp.try_get::<String, _>("working_hours").map_err(|e| ApiError::internal(meta, e))?,
        "present_days": summary_row.try_get::<i64, _>("present_days").map_err(|e| ApiError::internal(meta, e))?,
        "half_days": summary_row.try_get::<i64, _>("half_days").map_err(|e| ApiError::internal(meta, e))?,
        "absent_days": summary_row.try_get::<i64, _>("absent_days").map_err(|e| ApiError::internal(meta, e))?,
        "total_records": summary_row.try_get::<i64, _>("total_records").map_err(|e| ApiError::internal(meta, e))?,
        "attendance_logs": attendance_logs,
        "leaves": leaves,
    }))
}

async fn inventory_ledger(
    pool: &PgPool,
    cafe_id: i64,
    query: &DrillDownQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let rq = query.as_report_query();
    let (from, to) = resolve_date_range(&rq, meta, 30)?;
    let inv_id_param = query.inventory_id;
    let item_name_param = query
        .item_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if inv_id_param.is_none() && item_name_param.is_none() {
        return Err(ApiError::validation(
            meta,
            "`inventory_id` or `item_name` is required.",
            "inventory_id",
        ));
    }

    let inv_row = sqlx::query(
        r#"
        SELECT
            inv.id,
            inv.name,
            inv.current_stock,
            inv.purchase_unit,
            COALESCE(st.min_threshold, 5) AS min_threshold,
            COALESCE(st.reorder_quantity, 20) AS reorder_quantity,
            COALESCE(st.preferred_supplier, '') AS preferred_supplier,
            (
                SELECT COUNT(*)::BIGINT
                FROM stock_alerts sa
                WHERE sa.cafe_id = inv.cafe_id
                  AND sa.inventory_id = inv.id
                  AND sa.status = 'active'
            ) AS active_alerts_count
        FROM inventory inv
        LEFT JOIN stock_thresholds st
            ON st.inventory_id = inv.id AND st.cafe_id = inv.cafe_id
        WHERE inv.cafe_id = $1
          AND (
              ($2::BIGINT IS NOT NULL AND inv.id = $2)
              OR ($2::BIGINT IS NULL AND LOWER(inv.name) = LOWER($3))
          )
        LIMIT 1
        "#,
    )
    .bind(cafe_id)
    .bind(inv_id_param)
    .bind(item_name_param)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::internal(meta, e))?
    .ok_or_else(|| ApiError::not_found(meta))?;

    let inventory_id = inv_row
        .try_get::<i64, _>("id")
        .map_err(|e| ApiError::internal(meta, e))?;

    let (purchase_rows, adjustment_rows) = tokio::try_join!(
        async {
            sqlx::query(
                r#"
                SELECT
                    id,
                    purchase_qty,
                    purchase_price,
                    vendor_name,
                    bill_number,
                    purchase_date_time
                FROM purchase
                WHERE cafe_id = $1
                  AND inventory_id = $2
                  AND purchase_date_time >= $3
                  AND purchase_date_time <= $4
                ORDER BY purchase_date_time DESC
                LIMIT 100
                "#,
            )
            .bind(cafe_id)
            .bind(inventory_id)
            .bind(from)
            .bind(to)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        },
        async {
            sqlx::query(
                r#"
                SELECT
                    id,
                    adjustment_type,
                    adjusted_qty,
                    previous_stock,
                    new_stock,
                    COALESCE(reason, '') AS reason,
                    kind,
                    created_at
                FROM inventory_stock_adjustments
                WHERE cafe_id = $1
                  AND inventory_id = $2
                  AND created_at >= $3
                  AND created_at <= $4
                ORDER BY created_at DESC
                LIMIT 100
                "#,
            )
            .bind(cafe_id)
            .bind(inventory_id)
            .bind(from)
            .bind(to)
            .fetch_all(pool)
            .await
            .map_err(|e| ApiError::internal(meta, e))
        }
    )?;

    let purchases: Vec<Value> = purchase_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "purchase_qty": decimal_to_f64(r.try_get::<Option<Decimal>, _>("purchase_qty")?),
                "purchase_price": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("purchase_price")?)),
                "vendor_name": r.try_get::<Option<String>, _>("vendor_name")?,
                "bill_number": r.try_get::<Option<String>, _>("bill_number")?,
                "purchase_date_time": r.try_get::<DateTime<Utc>, _>("purchase_date_time")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    let adjustments: Vec<Value> = adjustment_rows
        .iter()
        .map(|r| {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "adjustment_type": r.try_get::<String, _>("adjustment_type")?,
                "adjusted_qty": decimal_to_f64(r.try_get::<Option<Decimal>, _>("adjusted_qty")?),
                "previous_stock": decimal_to_f64(r.try_get::<Option<Decimal>, _>("previous_stock")?),
                "new_stock": decimal_to_f64(r.try_get::<Option<Decimal>, _>("new_stock")?),
                "reason": r.try_get::<String, _>("reason")?,
                "kind": r.try_get::<String, _>("kind")?,
                "created_at": r.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(json!({
        "inventory_id": inventory_id,
        "item_name": inv_row.try_get::<String, _>("name").map_err(|e| ApiError::internal(meta, e))?,
        "purchase_unit": inv_row.try_get::<String, _>("purchase_unit").map_err(|e| ApiError::internal(meta, e))?,
        "current_stock": decimal_to_f64(inv_row.try_get::<Option<Decimal>, _>("current_stock").map_err(|e| ApiError::internal(meta, e))?),
        "min_threshold": decimal_to_f64(inv_row.try_get::<Option<Decimal>, _>("min_threshold").map_err(|e| ApiError::internal(meta, e))?),
        "reorder_quantity": decimal_to_f64(inv_row.try_get::<Option<Decimal>, _>("reorder_quantity").map_err(|e| ApiError::internal(meta, e))?),
        "preferred_supplier": inv_row.try_get::<String, _>("preferred_supplier").map_err(|e| ApiError::internal(meta, e))?,
        "active_alerts_count": inv_row.try_get::<i64, _>("active_alerts_count").map_err(|e| ApiError::internal(meta, e))?,
        "purchases": purchases,
        "adjustments": adjustments,
    }))
}

async fn expenditure(
    pool: &PgPool,
    cafe_id: i64,
    query: &DrillDownQuery,
    meta: RequestMeta,
) -> Result<Value, ApiError> {
    let rq = query.as_report_query();
    let (from, to) = resolve_date_range(&rq, meta, 30)?;
    let format = ReportFormat::from_opt(query.format.as_deref());
    let p_expr = period_sql(format, "date");

    let category_filter = query
        .category_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let type_filter = query
        .entry_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let period_filter = query
        .period
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let sql = format!(
        r#"
        SELECT
            id,
            type,
            category_name,
            amount,
            party_name,
            date,
            payment_method,
            reference_type,
            notes
        FROM expenditures
        WHERE cafe_id = $1
          AND is_deleted = FALSE
          AND date >= $2
          AND date <= $3
          AND ($4::TEXT IS NULL OR LOWER(category_name) = LOWER($4))
          AND ($5::TEXT IS NULL OR UPPER(type) = UPPER($5))
          AND ($6::TEXT IS NULL OR {p_expr} = $6)
        ORDER BY date DESC, id DESC
        LIMIT 100
        "#
    );

    let rows = sqlx::query(&sql)
        .bind(cafe_id)
        .bind(from)
        .bind(to)
        .bind(category_filter)
        .bind(type_filter)
        .bind(period_filter)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::internal(meta, e))?;

    let vouchers: Vec<Value> = rows
        .iter()
        .map(|r| {
            Ok(json!({
                "id": r.try_get::<i64, _>("id")?,
                "type": r.try_get::<String, _>("type")?,
                "category_name": r.try_get::<String, _>("category_name")?,
                "amount": round_2(decimal_to_f64(r.try_get::<Option<Decimal>, _>("amount")?)),
                "party_name": r.try_get::<Option<String>, _>("party_name")?,
                "date": r.try_get::<DateTime<Utc>, _>("date")?,
                "payment_method": r.try_get::<Option<String>, _>("payment_method")?,
                "reference_type": r.try_get::<Option<String>, _>("reference_type")?,
                "notes": r.try_get::<Option<String>, _>("notes")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|e| ApiError::internal(meta, e))?;

    Ok(json!({
        "category_name": category_filter.unwrap_or("All"),
        "type_filter": type_filter.unwrap_or("ALL"),
        "period_label": period_filter.unwrap_or("All"),
        "vouchers": vouchers,
    }))
}
