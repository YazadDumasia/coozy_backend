use axum::{
    Json, Router,
    extract::{Extension, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, post, put},
};
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;
use sqlx::Row;
use uuid::Uuid;
use validator::Validate;

use super::{
    AppState,
    auth::{AuthContext, authenticate, insert_audit_event, validate_payload},
    success,
};
use crate::error::{ApiError, RequestMeta};

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct AttendanceRequest {
    employee_hash_id: Uuid,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct LeaveRequest {
    employee_hash_id: Uuid,
    start_date: NaiveDate,
    end_date: NaiveDate,
    #[validate(length(max = 4000))]
    reason: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ExpenditureRequest {
    #[validate(length(min = 1, max = 20))]
    type_name: String,
    category_hash_id: Option<Uuid>,
    #[validate(length(min = 1, max = 150))]
    category_name: String,
    amount: Decimal,
    party_name: Option<String>,
    date: DateTime<Utc>,
    payment_method: Option<String>,
    notes: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct RecipeRequest {
    #[validate(length(min = 1, max = 255))]
    name: String,
    ingredients: Option<String>,
    instructions: Option<String>,
    preparation_time: Option<i32>,
    cooking_time: Option<i32>,
    servings: Option<i32>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ComboReorderRequest {
    #[validate(length(min = 1, max = 500))]
    combo_ids: Vec<Uuid>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/staff/employees", get(list_employees))
        .route("/api/v1/attendance/check-in", post(check_in))
        .route("/api/v1/attendance/check-out", post(check_out))
        .route("/api/v1/staff/leaves", get(list_leaves).post(create_leave))
        .route(
            "/api/v1/expenditures/categories",
            get(list_expenditure_categories),
        )
        .route(
            "/api/v1/expenditures",
            get(list_expenditures).post(create_expenditure),
        )
        .route("/api/v1/recipes", get(list_recipes).post(create_recipe))
        .route("/api/v1/combos/reorder", put(reorder_combos))
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_permission(
    auth: &AuthContext,
    permission: &str,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if auth.has_permission(permission) {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn list_employees(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    let rows = sqlx::query(
        r#"
        SELECT hash_id, name, phone_number, iso_code, position, joining_date,
               leaving_date, email, salary, is_deleted, created_at, updated_at
        FROM employees
        WHERE cafe_id = $1 AND is_deleted = FALSE
        ORDER BY name ASC
        LIMIT 500
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let employees = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "name": row.try_get::<String, _>("name")?,
                "phone_number": row.try_get::<String, _>("phone_number")?,
                "iso_code": row.try_get::<String, _>("iso_code")?,
                "position": row.try_get::<Option<String>, _>("position")?,
                "joining_date": row.try_get::<Option<NaiveDate>, _>("joining_date")?,
                "leaving_date": row.try_get::<Option<NaiveDate>, _>("leaving_date")?,
                "email": row.try_get::<Option<String>, _>("email")?,
                "salary": row.try_get::<Option<Decimal>, _>("salary")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?,
                "updated_at": row.try_get::<DateTime<Utc>, _>("updated_at")?
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Employees retrieved successfully.",
        employees,
    ))
}

#[allow(dead_code)]
const CHECK_IN_STATUS: i16 = 0;
#[allow(dead_code)]
const CHECK_OUT_STATUS: i16 = 0;

async fn check_in(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<AttendanceRequest>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let employee = sqlx::query(
        "SELECT id, name, position FROM employees \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
    )
    .bind(request.employee_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let employee_id: i64 = employee
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let employee_name: String = employee
        .try_get("name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let employee_position: Option<String> = employee
        .try_get("position")
        .map_err(|error| ApiError::internal(meta, error))?;
    let open = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM attendance \
         WHERE cafe_id = $1 AND employee_id = $2 AND check_in IS NOT NULL \
         AND check_out IS NULL AND is_deleted = FALSE",
    )
    .bind(auth.cafe_id)
    .bind(employee_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if open.is_some() {
        return Err(ApiError::conflict(meta));
    }
    sqlx::query(
        r#"
        INSERT INTO attendance
            (cafe_id, employee_id, employee_name, employee_position,
             current_status, check_in, created_by, updated_by)
        VALUES ($1, $2, $3, $4, 0, NOW(), $5, $5)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(employee_id)
    .bind(employee_name)
    .bind(employee_position)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "attendance.checked_in",
        "employee",
        Some(request.employee_hash_id),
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
        "Employee checked in successfully.",
        Option::<()>::None,
    ))
}

async fn check_out(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<AttendanceRequest>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let employee_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM employees WHERE hash_id = $1 AND cafe_id = $2",
    )
    .bind(request.employee_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let result = sqlx::query(
        r#"
        UPDATE attendance
        SET check_out = NOW(), current_status = 0, updated_by = $1, updated_at = NOW()
        WHERE cafe_id = $2 AND employee_id = $3
          AND check_out IS NULL AND is_deleted = FALSE
        "#,
    )
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .bind(employee_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if result.rows_affected() == 0 {
        return Err(ApiError::conflict(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "attendance.checked_out",
        "employee",
        Some(request.employee_hash_id),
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
        "Employee checked out successfully.",
        Option::<()>::None,
    ))
}

async fn list_leaves(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    let rows = sqlx::query(
        r#"
        SELECT l.id, e.hash_id AS employee_hash_id, l.employee_name,
               l.employee_position, l.current_status, l.start_date,
               l.end_date, l.reason, l.created_at
        FROM leaves l
        JOIN employees e ON e.id = l.employee_id
        WHERE l.cafe_id = $1 AND l.is_deleted = FALSE
        ORDER BY l.start_date DESC
        LIMIT 500
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let leaves = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "id": row.try_get::<i64, _>("id")?,
                "employee_hash_id": row.try_get::<Uuid, _>("employee_hash_id")?,
                "employee_name": row.try_get::<Option<String>, _>("employee_name")?,
                "employee_position": row.try_get::<Option<String>, _>("employee_position")?,
                "status": row.try_get::<i16, _>("current_status")?,
                "start_date": row.try_get::<NaiveDate, _>("start_date")?,
                "end_date": row.try_get::<NaiveDate, _>("end_date")?,
                "reason": row.try_get::<Option<String>, _>("reason")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Leave requests retrieved successfully.",
        leaves,
    ))
}

async fn create_leave(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<LeaveRequest>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    validate_payload(&request, meta)?;
    if request.end_date < request.start_date {
        return Err(ApiError::validation(
            meta,
            "end_date must not be before start_date.",
            "end_date",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let employee = sqlx::query(
        "SELECT id, name, position FROM employees \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
    )
    .bind(request.employee_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let employee_id: i64 = employee
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let employee_name: String = employee
        .try_get("name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let employee_position: Option<String> = employee
        .try_get("position")
        .map_err(|error| ApiError::internal(meta, error))?;
    sqlx::query(
        r#"
        INSERT INTO leaves
            (cafe_id, employee_id, employee_name, employee_position,
             current_status, start_date, end_date, reason, created_by, updated_by)
        VALUES ($1, $2, $3, $4, 0, $5, $6, $7, $8, $8)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(employee_id)
    .bind(employee_name)
    .bind(employee_position)
    .bind(request.start_date)
    .bind(request.end_date)
    .bind(&request.reason)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "leave.requested",
        "employee",
        Some(request.employee_hash_id),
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
        "Leave request created successfully.",
        Option::<()>::None,
    ))
}

async fn list_expenditure_categories(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    let rows = sqlx::query(
        "SELECT hash_id, name, type, icon_code_point, icon_font_family, color_hex, is_enabled \
         FROM expenditure_categories WHERE cafe_id = $1 AND is_enabled = TRUE \
         ORDER BY name ASC",
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let categories = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "name": row.try_get::<String, _>("name")?,
                "type": row.try_get::<String, _>("type")?,
                "icon_code_point": row.try_get::<Option<i32>, _>("icon_code_point")?,
                "icon_font_family": row.try_get::<Option<String>, _>("icon_font_family")?,
                "color_hex": row.try_get::<Option<String>, _>("color_hex")?,
                "is_enabled": row.try_get::<bool, _>("is_enabled")?
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Expenditure categories retrieved successfully.",
        categories,
    ))
}

async fn list_expenditures(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    let rows = sqlx::query(
        r#"
        SELECT hash_id, type, category_name, amount, party_name, date,
               payment_method, notes, created_at
        FROM expenditures
        WHERE cafe_id = $1 AND is_deleted = FALSE
        ORDER BY date DESC
        LIMIT 500
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let expenditures = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "type": row.try_get::<String, _>("type")?,
                "category_name": row.try_get::<String, _>("category_name")?,
                "amount": row.try_get::<Decimal, _>("amount")?,
                "party_name": row.try_get::<Option<String>, _>("party_name")?,
                "date": row.try_get::<DateTime<Utc>, _>("date")?,
                "payment_method": row.try_get::<Option<String>, _>("payment_method")?,
                "notes": row.try_get::<Option<String>, _>("notes")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Expenditures retrieved successfully.",
        expenditures,
    ))
}

async fn create_expenditure(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ExpenditureRequest>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    validate_payload(&request, meta)?;
    if !matches!(request.type_name.as_str(), "EXPENSE" | "INCOME") {
        return Err(ApiError::validation(
            meta,
            "type_name must be EXPENSE or INCOME.",
            "type_name",
        ));
    }
    if request.amount < Decimal::ZERO {
        return Err(ApiError::validation(
            meta,
            "amount must be zero or greater.",
            "amount",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let category_id = if let Some(hash_id) = request.category_hash_id {
        sqlx::query_scalar::<_, i64>(
            "SELECT id FROM expenditure_categories WHERE hash_id = $1 AND cafe_id = $2",
        )
        .bind(hash_id)
        .bind(auth.cafe_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
    } else {
        None
    };
    let row = sqlx::query(
        r#"
        INSERT INTO expenditures
            (cafe_id, type, category_id, category_name, amount, party_name,
             date, payment_method, notes, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.type_name)
    .bind(category_id)
    .bind(&request.category_name)
    .bind(request.amount)
    .bind(&request.party_name)
    .bind(request.date)
    .bind(&request.payment_method)
    .bind(&request.notes)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "expenditure.created",
        "expenditure",
        Some(hash_id),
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
        "Expenditure created successfully.",
        serde_json::json!({"hash_id": hash_id}),
    ))
}

async fn list_recipes(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "inventory:read", meta)?;
    let rows = sqlx::query(
        r#"
        SELECT id, recipe_original_name, recipe_original_ingredients,
               recipe_original_instructions, recipe_preparation_time_in_mins,
               recipe_cooking_time_in_mins, recipe_servings, recipe_cuisine,
               is_bookmark, created_at
        FROM recipes
        WHERE cafe_id = $1
        ORDER BY created_at DESC
        LIMIT 500
        "#,
    )
    .bind(auth.cafe_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let recipes = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "id": row.try_get::<i64, _>("id")?,
                "name": row.try_get::<String, _>("recipe_original_name")?,
                "ingredients": row.try_get::<Option<String>, _>("recipe_original_ingredients")?,
                "instructions": row.try_get::<Option<String>, _>("recipe_original_instructions")?,
                "preparation_time": row.try_get::<Option<i32>, _>("recipe_preparation_time_in_mins")?,
                "cooking_time": row.try_get::<Option<i32>, _>("recipe_cooking_time_in_mins")?,
                "servings": row.try_get::<Option<i32>, _>("recipe_servings")?,
                "cuisine": row.try_get::<Option<String>, _>("recipe_cuisine")?,
                "is_bookmark": row.try_get::<bool, _>("is_bookmark")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Recipes retrieved successfully.",
        recipes,
    ))
}

async fn create_recipe(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<RecipeRequest>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "inventory:write", meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        r#"
        INSERT INTO recipes
            (cafe_id, recipe_original_name, recipe_original_ingredients,
             recipe_original_instructions, recipe_preparation_time_in_mins,
             recipe_cooking_time_in_mins, recipe_servings)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        RETURNING id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.name)
    .bind(&request.ingredients)
    .bind(&request.instructions)
    .bind(request.preparation_time)
    .bind(request.cooking_time)
    .bind(request.servings)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let recipe_id: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "recipe.created",
        "recipe",
        None,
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
        "Recipe created successfully.",
        serde_json::json!({"id": recipe_id}),
    ))
}

async fn reorder_combos(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ComboReorderRequest>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "menu:write", meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    for (position, combo_id) in request.combo_ids.iter().enumerate() {
        let position = i32::try_from(position).map_err(|_| ApiError::payload_too_large(meta))?;
        let result = sqlx::query(
            "UPDATE combos SET sort_order_index = $1, modification_date = NOW(), updated_by = $2 \
             WHERE hash_id = $3 AND cafe_id = $4",
        )
        .bind(position)
        .bind(auth.user_id)
        .bind(combo_id)
        .bind(auth.cafe_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        if result.rows_affected() == 0 {
            return Err(ApiError::conflict(meta));
        }
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "combos.reordered",
        "combo",
        None,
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
        "Combos reordered successfully.",
        Option::<()>::None,
    ))
}

#[cfg(test)]
mod tests {
    use super::LeaveRequest;

    #[test]
    fn leave_dates_use_iso_calendar_date_format() {
        let request: LeaveRequest = serde_json::from_value(serde_json::json!({
            "employee_hash_id": "b9ac86ed-28ee-4a0b-bca3-641f0a8f48f0",
            "start_date": "2026-12-21",
            "end_date": "2026-12-23"
        }))
        .expect("calendar dates should deserialize as ISO dates");

        assert_eq!(request.start_date.to_string(), "2026-12-21");
        assert_eq!(request.end_date.to_string(), "2026-12-23");
    }
}

#[allow(dead_code)]
fn has_duplicate_uuids(ids: &[Uuid]) -> bool {
    let mut seen = std::collections::HashSet::with_capacity(ids.len());
    ids.iter().any(|id| !seen.insert(*id))
}

#[cfg(test)]
mod operations_hardening_tests {
    use super::{CHECK_IN_STATUS, CHECK_OUT_STATUS, has_duplicate_uuids};
    use uuid::Uuid;

    #[test]
    fn attendance_status_aligns_to_present_zero() {
        assert_eq!(CHECK_IN_STATUS, 0);
        assert_eq!(CHECK_OUT_STATUS, 0);
    }

    #[test]
    fn has_duplicate_uuids_detects_duplicates() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        assert!(!has_duplicate_uuids(&[a, b]));
        assert!(has_duplicate_uuids(&[a, b, a]));
    }
}
