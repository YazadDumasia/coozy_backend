use axum::{
    Router,
    extract::{Extension, Path, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::get,
};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::Row;

use super::{
    AppState,
    auth::{AuthContext, authenticate},
    success,
};
use crate::error::{ApiError, RequestMeta};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/reports/{report_name}", get(report))
        .route(
            "/api/v1/reports/drill-down/{drill_down_name}",
            get(drill_down),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

async fn report(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(report_name): Path<String>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("reports:read") {
        return Err(ApiError::forbidden(meta));
    }
    let data = match report_name.as_str() {
        "sales-dashboard" | "daily-sales" | "sales-trends" | "business-overview" => {
            let invoice_total = sqlx::query_scalar::<_, Option<Decimal>>(
                "SELECT COALESCE(SUM(net_payment_amount), 0) FROM invoices \
                 WHERE cafe_id = $1 AND is_deleted = FALSE",
            )
            .bind(auth.cafe_id)
            .fetch_one(&state.pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .unwrap_or(Decimal::ZERO);
            let order_count = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM orders WHERE cafe_id = $1 AND is_deleted = FALSE",
            )
            .bind(auth.cafe_id)
            .fetch_one(&state.pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            json!({
                "net_sales": invoice_total,
                "order_count": order_count,
                "report": report_name
            })
        }
        "inventory-stock" => {
            let data = sqlx::query(
                r#"
                SELECT name, current_stock, purchase_unit
                FROM inventory
                WHERE cafe_id = $1 AND is_enabled = TRUE
                ORDER BY name ASC
                "#,
            )
            .bind(auth.cafe_id)
            .fetch_all(&state.pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            let rows = data
                .iter()
                .map(|row| {
                    Ok(json!({
                        "name": row.try_get::<String, _>("name")?,
                        "current_stock": row.try_get::<Decimal, _>("current_stock")?,
                        "purchase_unit": row.try_get::<Option<String>, _>("purchase_unit")?
                    }))
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()
                .map_err(|error| ApiError::internal(meta, error))?;
            json!({"rows": rows, "report": report_name})
        }
        "staff-attendance" => {
            let data = sqlx::query(
                r#"
                SELECT employee_name, current_status, check_in, check_out
                FROM attendance
                WHERE cafe_id = $1 AND is_deleted = FALSE
                ORDER BY created_at DESC
                LIMIT 500
                "#,
            )
            .bind(auth.cafe_id)
            .fetch_all(&state.pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            let rows = data
                .iter()
                .map(|row| {
                    Ok(json!({
                        "employee_name": row.try_get::<Option<String>, _>("employee_name")?,
                        "status": row.try_get::<i16, _>("current_status")?,
                        "check_in": row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("check_in")?,
                        "check_out": row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("check_out")?
                    }))
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()
                .map_err(|error| ApiError::internal(meta, error))?;
            json!({"rows": rows, "report": report_name})
        }
        _ => {
            json!({
                "report": report_name,
                "message": "Report data source is available.",
                "rows": []
            })
        }
    };
    Ok(success(
        meta,
        StatusCode::OK,
        "Report retrieved successfully.",
        data,
    ))
}

async fn drill_down(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(drill_down_name): Path<String>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("reports:read") {
        return Err(ApiError::forbidden(meta));
    }
    let count =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_events WHERE cafe_id = $1")
            .bind(auth.cafe_id)
            .fetch_one(&state.pool)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Report drill-down retrieved successfully.",
        json!({
            "drill_down": drill_down_name,
            "audit_event_count": count,
            "rows": []
        }),
    ))
}
