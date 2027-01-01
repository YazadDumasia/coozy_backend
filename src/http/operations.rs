use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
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
    cuisine: Option<String>,
    is_bookmark: Option<bool>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct EmployeeUpdateRequest {
    #[validate(length(min = 1, max = 150))]
    name: String,
    #[validate(length(min = 4, max = 30))]
    phone_number: String,
    #[validate(length(max = 10))]
    iso_code: Option<String>,
    #[validate(length(max = 100))]
    position: Option<String>,
    joining_date: Option<NaiveDate>,
    leaving_date: Option<NaiveDate>,
    #[validate(email, length(max = 255))]
    email: Option<String>,
    salary: Option<Decimal>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct ExpenditureCategoryRequest {
    #[validate(length(min = 1, max = 150))]
    name: String,
    #[validate(length(min = 1, max = 20))]
    type_name: String,
    icon_code_point: Option<i32>,
    #[validate(length(max = 50))]
    icon_font_family: Option<String>,
    #[validate(length(max = 20))]
    color_hex: Option<String>,
    is_enabled: Option<bool>,
}

#[derive(Debug, Deserialize, serde::Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct RecipeIngredientInput {
    inventory_hash_id: Uuid,
    quantity_required: Decimal,
    #[validate(length(min = 1, max = 50))]
    unit: String,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct RecipeIngredientsReplaceRequest {
    #[validate(length(min = 1, max = 200))]
    #[validate(nested)]
    ingredients: Vec<RecipeIngredientInput>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct MenuRecipeLinkRequest {
    recipe_id: String,
    variation_hash_id: Option<Uuid>,
    #[validate(length(min = 1, max = 4000))]
    instructions: String,
    #[validate(range(min = 0, max = 1440))]
    prep_time_minutes: i32,
}

#[derive(Debug, Deserialize)]
struct AttendanceQuery {
    employee_hash_id: Option<Uuid>,
    limit: Option<i64>,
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
        .route(
            "/api/v1/staff/employees/{employee_id}",
            get(get_employee)
                .put(update_employee)
                .patch(update_employee)
                .delete(delete_employee),
        )
        .route("/api/v1/attendance", get(list_attendance))
        .route("/api/v1/attendance/check-in", post(check_in))
        .route("/api/v1/attendance/check-out", post(check_out))
        .route("/api/v1/staff/leaves", get(list_leaves).post(create_leave))
        .route(
            "/api/v1/expenditures/categories",
            get(list_expenditure_categories).post(create_expenditure_category),
        )
        .route(
            "/api/v1/expenditures/categories/{category_id}",
            put(update_expenditure_category)
                .patch(update_expenditure_category)
                .delete(delete_expenditure_category),
        )
        .route(
            "/api/v1/expenditures",
            get(list_expenditures).post(create_expenditure),
        )
        .route(
            "/api/v1/expenditures/{expenditure_id}",
            get(get_expenditure)
                .put(update_expenditure)
                .patch(update_expenditure)
                .delete(delete_expenditure),
        )
        .route("/api/v1/recipes", get(list_recipes).post(create_recipe))
        .route(
            "/api/v1/recipes/{recipe_id}",
            get(get_recipe)
                .put(update_recipe)
                .patch(update_recipe)
                .delete(delete_recipe),
        )
        .route(
            "/api/v1/recipes/{recipe_id}/ingredients",
            put(replace_recipe_ingredients),
        )
        .route(
            "/api/v1/menu/items/{item_id}/recipe",
            put(link_menu_item_recipe),
        )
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

fn require_expenditure_permission(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("staff:manage") || auth.has_permission("expenditure:write") {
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

async fn get_employee(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(employee_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    let row = sqlx::query(
        r#"
        SELECT hash_id, name, phone_number, iso_code, position, joining_date,
               leaving_date, email, salary, is_deleted, created_at, updated_at
        FROM employees
        WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE
        "#,
    )
    .bind(employee_id)
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Employee retrieved successfully.",
        serde_json::json!({
            "hash_id": row.try_get::<Uuid, _>("hash_id").map_err(|e| ApiError::internal(meta, e))?,
            "name": row.try_get::<String, _>("name").map_err(|e| ApiError::internal(meta, e))?,
            "phone_number": row.try_get::<String, _>("phone_number").map_err(|e| ApiError::internal(meta, e))?,
            "iso_code": row.try_get::<String, _>("iso_code").map_err(|e| ApiError::internal(meta, e))?,
            "position": row.try_get::<Option<String>, _>("position").map_err(|e| ApiError::internal(meta, e))?,
            "joining_date": row.try_get::<Option<NaiveDate>, _>("joining_date").map_err(|e| ApiError::internal(meta, e))?,
            "leaving_date": row.try_get::<Option<NaiveDate>, _>("leaving_date").map_err(|e| ApiError::internal(meta, e))?,
            "email": row.try_get::<Option<String>, _>("email").map_err(|e| ApiError::internal(meta, e))?,
            "salary": row.try_get::<Option<Decimal>, _>("salary").map_err(|e| ApiError::internal(meta, e))?,
            "created_at": row.try_get::<DateTime<Utc>, _>("created_at").map_err(|e| ApiError::internal(meta, e))?,
            "updated_at": row.try_get::<DateTime<Utc>, _>("updated_at").map_err(|e| ApiError::internal(meta, e))?
        }),
    ))
}

async fn update_employee(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(employee_id): Path<Uuid>,
    Json(request): Json<EmployeeUpdateRequest>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    validate_payload(&request, meta)?;
    if request.salary.is_some_and(|s| s.is_sign_negative()) {
        return Err(ApiError::validation(
            meta,
            "salary must be zero or greater.",
            "salary",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let res = sqlx::query(
        r#"
        UPDATE employees
        SET name = $1,
            phone_number = $2,
            iso_code = COALESCE($3, iso_code),
            position = $4,
            joining_date = COALESCE($5, joining_date),
            leaving_date = $6,
            email = $7,
            salary = $8,
            updated_by = $9,
            updated_at = NOW()
        WHERE hash_id = $10 AND cafe_id = $11 AND is_deleted = FALSE
        "#,
    )
    .bind(request.name.trim())
    .bind(request.phone_number.trim())
    .bind(&request.iso_code)
    .bind(&request.position)
    .bind(request.joining_date)
    .bind(request.leaving_date)
    .bind(&request.email)
    .bind(request.salary)
    .bind(auth.user_id)
    .bind(employee_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| {
        if error
            .as_database_error()
            .is_some_and(|db| db.code().as_deref() == Some("23505"))
        {
            ApiError::conflict(meta)
        } else {
            ApiError::internal(meta, error)
        }
    })?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "employee.updated",
        "employee",
        Some(employee_id),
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
        "Employee updated successfully.",
        serde_json::json!({"hash_id": employee_id}),
    ))
}

async fn delete_employee(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(employee_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let res = sqlx::query(
        "UPDATE employees SET is_deleted = TRUE, updated_by = $1, updated_at = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND is_deleted = FALSE",
    )
    .bind(auth.user_id)
    .bind(employee_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "employee.deleted",
        "employee",
        Some(employee_id),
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
        "Employee deleted successfully.",
        Option::<()>::None,
    ))
}

async fn list_attendance(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<AttendanceQuery>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "staff:manage", meta)?;
    let limit = query.limit.unwrap_or(200).clamp(1, 500);
    let rows = sqlx::query(
        r#"
        SELECT e.hash_id AS employee_hash_id, a.employee_name, a.employee_position,
               a.current_status, a.check_in, a.check_out,
               a.employee_working_durations, a.working_time_durations, a.created_at
        FROM attendance a
        JOIN employees e ON e.id = a.employee_id
        WHERE a.cafe_id = $1
          AND a.is_deleted = FALSE
          AND ($2::uuid IS NULL OR e.hash_id = $2)
        ORDER BY COALESCE(a.check_in, a.created_at) DESC
        LIMIT $3
        "#,
    )
    .bind(auth.cafe_id)
    .bind(query.employee_hash_id)
    .bind(limit)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let logs = rows
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "employee_hash_id": row.try_get::<Uuid, _>("employee_hash_id")?,
                "employee_name": row.try_get::<Option<String>, _>("employee_name")?,
                "employee_position": row.try_get::<Option<String>, _>("employee_position")?,
                "current_status": row.try_get::<i16, _>("current_status")?,
                "check_in": row.try_get::<Option<DateTime<Utc>>, _>("check_in")?,
                "check_out": row.try_get::<Option<DateTime<Utc>>, _>("check_out")?,
                "employee_working_durations": row.try_get::<Option<String>, _>("employee_working_durations")?,
                "working_time_durations": row.try_get::<Option<String>, _>("working_time_durations")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Attendance records retrieved successfully.",
        logs,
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
        "SELECT id FROM employees WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
    )
    .bind(request.employee_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let checked_row = sqlx::query(
        r#"
        UPDATE attendance
        SET check_out = NOW(),
            current_status = $1,
            employee_working_durations = CASE
                WHEN check_in IS NOT NULL THEN
                    FLOOR(EXTRACT(EPOCH FROM (NOW() - check_in)) / 3600)::BIGINT::TEXT
                    || 'h '
                    || LPAD(FLOOR(MOD(GREATEST(EXTRACT(EPOCH FROM (NOW() - check_in))::BIGINT, 0), 3600) / 60)::TEXT, 2, '0')
                    || 'm'
                ELSE employee_working_durations
            END,
            working_time_durations = CASE
                WHEN check_in IS NOT NULL THEN
                    GREATEST(FLOOR(EXTRACT(EPOCH FROM (NOW() - check_in)) / 60)::BIGINT, 0)::TEXT || 'm'
                ELSE working_time_durations
            END,
            updated_by = $2,
            updated_at = NOW()
        WHERE cafe_id = $3 AND employee_id = $4
          AND check_out IS NULL AND is_deleted = FALSE
        RETURNING check_in, check_out, employee_working_durations, working_time_durations
        "#,
    )
    .bind(CHECK_OUT_STATUS)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .bind(employee_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::conflict(meta))?;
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
        serde_json::json!({
            "check_in": checked_row.try_get::<Option<DateTime<Utc>>, _>("check_in").map_err(|error| ApiError::internal(meta, error))?,
            "check_out": checked_row.try_get::<Option<DateTime<Utc>>, _>("check_out").map_err(|error| ApiError::internal(meta, error))?,
            "employee_working_durations": checked_row.try_get::<Option<String>, _>("employee_working_durations").map_err(|error| ApiError::internal(meta, error))?,
            "working_time_durations": checked_row.try_get::<Option<String>, _>("working_time_durations").map_err(|error| ApiError::internal(meta, error))?
        }),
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
    require_expenditure_permission(&auth, meta)?;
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

async fn create_expenditure_category(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<ExpenditureCategoryRequest>,
) -> Result<Response, ApiError> {
    require_expenditure_permission(&auth, meta)?;
    validate_payload(&request, meta)?;
    if !matches!(request.type_name.as_str(), "EXPENSE" | "INCOME") {
        return Err(ApiError::validation(
            meta,
            "type_name must be EXPENSE or INCOME.",
            "type_name",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let hash_id = sqlx::query_scalar::<_, Uuid>(
        r#"
        INSERT INTO expenditure_categories
            (cafe_id, name, type, icon_code_point, icon_font_family, color_hex, is_custom, is_enabled, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, TRUE, COALESCE($7, TRUE), $8)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(request.name.trim())
    .bind(&request.type_name)
    .bind(request.icon_code_point)
    .bind(&request.icon_font_family)
    .bind(&request.color_hex)
    .bind(request.is_enabled)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| {
        if error
            .as_database_error()
            .is_some_and(|db| db.code().as_deref() == Some("23505"))
        {
            ApiError::conflict(meta)
        } else {
            ApiError::internal(meta, error)
        }
    })?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "expenditure.category_created",
        "expenditure_category",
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
        "Expenditure category created successfully.",
        serde_json::json!({ "hash_id": hash_id }),
    ))
}

async fn update_expenditure_category(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(category_id): Path<Uuid>,
    Json(request): Json<ExpenditureCategoryRequest>,
) -> Result<Response, ApiError> {
    require_expenditure_permission(&auth, meta)?;
    validate_payload(&request, meta)?;
    if !matches!(request.type_name.as_str(), "EXPENSE" | "INCOME") {
        return Err(ApiError::validation(
            meta,
            "type_name must be EXPENSE or INCOME.",
            "type_name",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let res = sqlx::query(
        r#"
        UPDATE expenditure_categories
        SET name = $1, type = $2, icon_code_point = $3, icon_font_family = $4,
            color_hex = $5, is_enabled = COALESCE($6, is_enabled), updated_at = NOW()
        WHERE hash_id = $7 AND cafe_id = $8
        "#,
    )
    .bind(request.name.trim())
    .bind(&request.type_name)
    .bind(request.icon_code_point)
    .bind(&request.icon_font_family)
    .bind(&request.color_hex)
    .bind(request.is_enabled)
    .bind(category_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "expenditure.category_updated",
        "expenditure_category",
        Some(category_id),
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
        "Expenditure category updated successfully.",
        serde_json::json!({ "hash_id": category_id }),
    ))
}

async fn delete_expenditure_category(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(category_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_expenditure_permission(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let res = sqlx::query(
        "UPDATE expenditure_categories SET is_enabled = FALSE, updated_at = NOW() \
         WHERE hash_id = $1 AND cafe_id = $2",
    )
    .bind(category_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "expenditure.category_deleted",
        "expenditure_category",
        Some(category_id),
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
        "Expenditure category disabled successfully.",
        Option::<()>::None,
    ))
}

async fn list_expenditures(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    require_expenditure_permission(&auth, meta)?;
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
    require_expenditure_permission(&auth, meta)?;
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

async fn get_expenditure(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(expenditure_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_expenditure_permission(&auth, meta)?;
    let row = sqlx::query(
        r#"
        SELECT hash_id, type, category_name, amount, party_name, date,
               payment_method, notes, created_at, updated_at
        FROM expenditures
        WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE
        "#,
    )
    .bind(expenditure_id)
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Expenditure retrieved successfully.",
        serde_json::json!({
            "hash_id": row.try_get::<Uuid, _>("hash_id").map_err(|e| ApiError::internal(meta, e))?,
            "type": row.try_get::<String, _>("type").map_err(|e| ApiError::internal(meta, e))?,
            "category_name": row.try_get::<String, _>("category_name").map_err(|e| ApiError::internal(meta, e))?,
            "amount": row.try_get::<Decimal, _>("amount").map_err(|e| ApiError::internal(meta, e))?,
            "party_name": row.try_get::<Option<String>, _>("party_name").map_err(|e| ApiError::internal(meta, e))?,
            "date": row.try_get::<DateTime<Utc>, _>("date").map_err(|e| ApiError::internal(meta, e))?,
            "payment_method": row.try_get::<Option<String>, _>("payment_method").map_err(|e| ApiError::internal(meta, e))?,
            "notes": row.try_get::<Option<String>, _>("notes").map_err(|e| ApiError::internal(meta, e))?,
            "created_at": row.try_get::<DateTime<Utc>, _>("created_at").map_err(|e| ApiError::internal(meta, e))?,
            "updated_at": row.try_get::<DateTime<Utc>, _>("updated_at").map_err(|e| ApiError::internal(meta, e))?
        }),
    ))
}

async fn update_expenditure(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(expenditure_id): Path<Uuid>,
    Json(request): Json<ExpenditureRequest>,
) -> Result<Response, ApiError> {
    require_expenditure_permission(&auth, meta)?;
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
    let res = sqlx::query(
        r#"
        UPDATE expenditures
        SET type = $1, category_id = $2, category_name = $3, amount = $4,
            party_name = $5, date = $6, payment_method = $7, notes = $8,
            updated_by = $9, updated_at = NOW()
        WHERE hash_id = $10 AND cafe_id = $11 AND is_deleted = FALSE
        "#,
    )
    .bind(&request.type_name)
    .bind(category_id)
    .bind(&request.category_name)
    .bind(request.amount)
    .bind(&request.party_name)
    .bind(request.date)
    .bind(&request.payment_method)
    .bind(&request.notes)
    .bind(auth.user_id)
    .bind(expenditure_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "expenditure.updated",
        "expenditure",
        Some(expenditure_id),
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
        "Expenditure updated successfully.",
        serde_json::json!({"hash_id": expenditure_id}),
    ))
}

async fn delete_expenditure(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(expenditure_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    require_expenditure_permission(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let res = sqlx::query(
        "UPDATE expenditures SET is_deleted = TRUE, updated_by = $1, updated_at = NOW() \
         WHERE hash_id = $2 AND cafe_id = $3 AND is_deleted = FALSE",
    )
    .bind(auth.user_id)
    .bind(expenditure_id)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if res.rows_affected() == 0 {
        return Err(ApiError::not_found(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "expenditure.deleted",
        "expenditure",
        Some(expenditure_id),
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
        "Expenditure deleted successfully.",
        Option::<()>::None,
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
        SELECT id, hash_id, recipe_original_name, recipe_original_ingredients,
               recipe_original_instructions, recipe_preparation_time_in_mins,
               recipe_cooking_time_in_mins, recipe_servings, recipe_cuisine,
               is_bookmark, created_at, updated_at
        FROM recipes
        WHERE cafe_id = $1 AND is_deleted = FALSE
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
                "hash_id": row.try_get::<Uuid, _>("hash_id")?,
                "name": row.try_get::<String, _>("recipe_original_name")?,
                "ingredients": row.try_get::<Option<String>, _>("recipe_original_ingredients")?,
                "instructions": row.try_get::<Option<String>, _>("recipe_original_instructions")?,
                "preparation_time": row.try_get::<Option<i32>, _>("recipe_preparation_time_in_mins")?,
                "cooking_time": row.try_get::<Option<i32>, _>("recipe_cooking_time_in_mins")?,
                "servings": row.try_get::<Option<i32>, _>("recipe_servings")?,
                "cuisine": row.try_get::<Option<String>, _>("recipe_cuisine")?,
                "is_bookmark": row.try_get::<bool, _>("is_bookmark")?,
                "created_at": row.try_get::<DateTime<Utc>, _>("created_at")?,
                "updated_at": row.try_get::<DateTime<Utc>, _>("updated_at")?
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
             recipe_cooking_time_in_mins, recipe_servings, recipe_cuisine, is_bookmark)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, COALESCE($9, FALSE))
        RETURNING id, hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&request.name)
    .bind(&request.ingredients)
    .bind(&request.instructions)
    .bind(request.preparation_time)
    .bind(request.cooking_time)
    .bind(request.servings)
    .bind(&request.cuisine)
    .bind(request.is_bookmark)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let recipe_id: i64 = row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let hash_id: Uuid = row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "recipe.created",
        "recipe",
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
        "Recipe created successfully.",
        serde_json::json!({"id": recipe_id, "hash_id": hash_id}),
    ))
}

async fn resolve_recipe_row(
    executor: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    raw_id: &str,
    meta: RequestMeta,
) -> Result<(i64, Uuid), ApiError> {
    let trimmed = raw_id.trim();
    if let Ok(uuid) = Uuid::parse_str(trimmed) {
        return sqlx::query_as::<_, (i64, Uuid)>(
            "SELECT id, hash_id FROM recipes WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
        )
        .bind(uuid)
        .bind(cafe_id)
        .fetch_optional(&mut **executor)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::not_found(meta));
    }
    if let Ok(id) = trimmed.parse::<i64>()
        && id > 0
    {
        return sqlx::query_as::<_, (i64, Uuid)>(
            "SELECT id, hash_id FROM recipes WHERE id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR UPDATE",
        )
        .bind(id)
        .bind(cafe_id)
        .fetch_optional(&mut **executor)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| ApiError::not_found(meta));
    }
    Err(ApiError::validation(
        meta,
        "recipe_id must be a UUID or positive integer.",
        "recipe_id",
    ))
}

async fn get_recipe(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(recipe_id): Path<String>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "inventory:read", meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let (rid, _) = resolve_recipe_row(&mut transaction, auth.cafe_id, &recipe_id, meta).await?;
    let row = sqlx::query(
        r#"
        SELECT id, hash_id, recipe_original_name, recipe_original_ingredients,
               recipe_original_instructions, recipe_preparation_time_in_mins,
               recipe_cooking_time_in_mins, recipe_servings, recipe_cuisine,
               is_bookmark, created_at, updated_at
        FROM recipes WHERE id = $1 AND cafe_id = $2
        "#,
    )
    .bind(rid)
    .bind(auth.cafe_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let ing_rows = sqlx::query(
        r#"
        SELECT i.hash_id AS inventory_hash_id, i.name AS inventory_name,
               ri.quantity_required, ri.unit
        FROM recipe_ingredients ri
        JOIN inventory i ON i.id = ri.inventory_id
        WHERE ri.recipe_id = $1 AND i.cafe_id = $2
        ORDER BY i.name ASC
        "#,
    )
    .bind(rid)
    .bind(auth.cafe_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let bom_ingredients = ing_rows
        .iter()
        .map(|r| {
            Ok(serde_json::json!({
                "inventory_hash_id": r.try_get::<Uuid, _>("inventory_hash_id")?,
                "inventory_name": r.try_get::<String, _>("inventory_name")?,
                "quantity_required": r.try_get::<Decimal, _>("quantity_required")?,
                "unit": r.try_get::<String, _>("unit")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Recipe retrieved successfully.",
        serde_json::json!({
            "id": row.try_get::<i64, _>("id").map_err(|e| ApiError::internal(meta, e))?,
            "hash_id": row.try_get::<Uuid, _>("hash_id").map_err(|e| ApiError::internal(meta, e))?,
            "name": row.try_get::<String, _>("recipe_original_name").map_err(|e| ApiError::internal(meta, e))?,
            "ingredients": row.try_get::<Option<String>, _>("recipe_original_ingredients").map_err(|e| ApiError::internal(meta, e))?,
            "instructions": row.try_get::<Option<String>, _>("recipe_original_instructions").map_err(|e| ApiError::internal(meta, e))?,
            "preparation_time": row.try_get::<Option<i32>, _>("recipe_preparation_time_in_mins").map_err(|e| ApiError::internal(meta, e))?,
            "cooking_time": row.try_get::<Option<i32>, _>("recipe_cooking_time_in_mins").map_err(|e| ApiError::internal(meta, e))?,
            "servings": row.try_get::<Option<i32>, _>("recipe_servings").map_err(|e| ApiError::internal(meta, e))?,
            "cuisine": row.try_get::<Option<String>, _>("recipe_cuisine").map_err(|e| ApiError::internal(meta, e))?,
            "is_bookmark": row.try_get::<bool, _>("is_bookmark").map_err(|e| ApiError::internal(meta, e))?,
            "created_at": row.try_get::<DateTime<Utc>, _>("created_at").map_err(|e| ApiError::internal(meta, e))?,
            "updated_at": row.try_get::<DateTime<Utc>, _>("updated_at").map_err(|e| ApiError::internal(meta, e))?,
            "bom_ingredients": bom_ingredients,
        }),
    ))
}

async fn update_recipe(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(recipe_id): Path<String>,
    Json(request): Json<RecipeRequest>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "inventory:write", meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let (rid, hash_id) =
        resolve_recipe_row(&mut transaction, auth.cafe_id, &recipe_id, meta).await?;
    sqlx::query(
        r#"
        UPDATE recipes
        SET recipe_original_name = $1,
            recipe_original_ingredients = $2,
            recipe_original_instructions = $3,
            recipe_preparation_time_in_mins = $4,
            recipe_cooking_time_in_mins = $5,
            recipe_servings = $6,
            recipe_cuisine = COALESCE($7, recipe_cuisine),
            is_bookmark = COALESCE($8, is_bookmark),
            updated_at = NOW()
        WHERE id = $9 AND cafe_id = $10
        "#,
    )
    .bind(&request.name)
    .bind(&request.ingredients)
    .bind(&request.instructions)
    .bind(request.preparation_time)
    .bind(request.cooking_time)
    .bind(request.servings)
    .bind(&request.cuisine)
    .bind(request.is_bookmark)
    .bind(rid)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "recipe.updated",
        "recipe",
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
        StatusCode::OK,
        "Recipe updated successfully.",
        serde_json::json!({ "id": rid, "hash_id": hash_id }),
    ))
}

async fn delete_recipe(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(recipe_id): Path<String>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "inventory:write", meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let (rid, hash_id) =
        resolve_recipe_row(&mut transaction, auth.cafe_id, &recipe_id, meta).await?;
    sqlx::query(
        "UPDATE recipes SET is_deleted = TRUE, updated_at = NOW() WHERE id = $1 AND cafe_id = $2",
    )
    .bind(rid)
    .bind(auth.cafe_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "recipe.deleted",
        "recipe",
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
        StatusCode::OK,
        "Recipe deleted successfully.",
        Option::<()>::None,
    ))
}

async fn replace_recipe_ingredients(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(recipe_id): Path<String>,
    Json(request): Json<RecipeIngredientsReplaceRequest>,
) -> Result<Response, ApiError> {
    require_permission(&auth, "inventory:write", meta)?;
    validate_payload(&request, meta)?;
    for ing in &request.ingredients {
        if ing.quantity_required <= Decimal::ZERO {
            return Err(ApiError::validation(
                meta,
                "quantity_required must be greater than zero.",
                "quantity_required",
            ));
        }
    }
    let mut seen = std::collections::HashSet::new();
    if request
        .ingredients
        .iter()
        .any(|i| !seen.insert(i.inventory_hash_id))
    {
        return Err(ApiError::validation(
            meta,
            "Duplicate inventory_hash_id entries in ingredients are not allowed.",
            "ingredients",
        ));
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let (rid, hash_id) =
        resolve_recipe_row(&mut transaction, auth.cafe_id, &recipe_id, meta).await?;
    let mut resolved = Vec::with_capacity(request.ingredients.len());
    for ing in &request.ingredients {
        let inv_id = sqlx::query_scalar::<_, i64>(
            "SELECT id FROM inventory WHERE hash_id = $1 AND cafe_id = $2 AND is_enabled = TRUE",
        )
        .bind(ing.inventory_hash_id)
        .bind(auth.cafe_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .ok_or_else(|| {
            ApiError::validation(meta, "inventory_hash_id is not valid.", "inventory_hash_id")
        })?;
        resolved.push((inv_id, ing.quantity_required, ing.unit.trim().to_owned()));
    }
    sqlx::query("DELETE FROM recipe_ingredients WHERE recipe_id = $1")
        .bind(rid)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    for (inv_id, qty, unit) in resolved {
        sqlx::query(
            "INSERT INTO recipe_ingredients (recipe_id, inventory_id, quantity_required, unit) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(rid)
        .bind(inv_id)
        .bind(qty)
        .bind(unit)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "recipe.ingredients_updated",
        "recipe",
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
        StatusCode::OK,
        "Recipe ingredients updated successfully.",
        serde_json::json!({ "recipe_id": rid, "hash_id": hash_id }),
    ))
}

async fn link_menu_item_recipe(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(item_id): Path<Uuid>,
    Json(request): Json<MenuRecipeLinkRequest>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("menu:write") && !auth.has_permission("inventory:write") {
        return Err(ApiError::forbidden(meta));
    }
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let menu_item_row_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM menu_items WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE",
    )
    .bind(item_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let variation_row_id = match request.variation_hash_id {
        Some(vh) => Some(
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM menu_item_variations \
                 WHERE hash_id = $1 AND menu_item_id = $2 AND cafe_id = $3 AND is_deleted = FALSE",
            )
            .bind(vh)
            .bind(menu_item_row_id)
            .bind(auth.cafe_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| {
                ApiError::validation(meta, "variation_hash_id is not valid.", "variation_hash_id")
            })?,
        ),
        None => None,
    };
    let (rid, _) =
        resolve_recipe_row(&mut transaction, auth.cafe_id, &request.recipe_id, meta).await?;
    sqlx::query(
        "DELETE FROM menu_recipes \
         WHERE cafe_id = $1 AND menu_item_id = $2 AND variation_id IS NOT DISTINCT FROM $3",
    )
    .bind(auth.cafe_id)
    .bind(menu_item_row_id)
    .bind(variation_row_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let link_hash = sqlx::query_scalar::<_, Uuid>(
        r#"
        INSERT INTO menu_recipes (cafe_id, recipe_id, menu_item_id, variation_id, instructions, prep_time_minutes)
        VALUES ($1, $2, $3, $4, $5, $6)
        RETURNING hash_id
        "#,
    )
    .bind(auth.cafe_id)
    .bind(rid)
    .bind(menu_item_row_id)
    .bind(variation_row_id)
    .bind(request.instructions.trim())
    .bind(request.prep_time_minutes)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "menu.recipe_linked",
        "menu_recipe",
        Some(link_hash),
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
        "Menu recipe linked successfully.",
        serde_json::json!({ "hash_id": link_hash, "recipe_id": rid }),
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
