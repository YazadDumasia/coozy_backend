use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware,
    response::Response,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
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
struct CheckoutRequest {
    order_hash_id: Uuid,
    discount_amount: Option<Decimal>,
    tax_percentage: Option<Decimal>,
    tip_amount: Option<Decimal>,
    tip_percentage: Option<Decimal>,
    #[serde(default)]
    extra_charge_amount: Option<Decimal>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct SplitPreviewRequest {
    order_hash_id: Uuid,
    #[validate(range(min = 2, max = 100))]
    split_count: i32,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct Tender {
    payment_method_name: String,
    amount: Decimal,
    transaction_reference: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct CreateInvoiceRequest {
    #[serde(skip)]
    client_hash_id: Option<Uuid>,
    order_hash_id: Uuid,
    discount_amount: Option<Decimal>,
    tax_percentage: Option<Decimal>,
    tip_amount: Option<Decimal>,
    tip_percentage: Option<Decimal>,
    #[serde(default)]
    extra_charge_amount: Option<Decimal>,
    cash_received: Option<Decimal>,
    #[validate(length(min = 1, max = 20))]
    tenders: Vec<Tender>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfflineInvoicePayload {
    hash_id: Uuid,
    idempotency_key: Uuid,
    order_hash_id: Uuid,
    discount_amount: Option<Decimal>,
    tax_percentage: Option<Decimal>,
    tip_amount: Option<Decimal>,
    tip_percentage: Option<Decimal>,
    cash_received: Option<Decimal>,
    tenders: Vec<OfflineTenderPayload>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfflineInvoiceMutationPayload {
    hash_id: Uuid,
    idempotency_key: Option<Uuid>,
    order_hash_id: Option<Uuid>,
    discount_amount: Option<Decimal>,
    tax_percentage: Option<Decimal>,
    tip_amount: Option<Decimal>,
    tip_percentage: Option<Decimal>,
    refund_amount: Option<Decimal>,
    tenders: Option<Vec<OfflineTenderPayload>>,
    reason: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfflineTenderPayload {
    payment_method_name: String,
    amount: Decimal,
    transaction_reference: Option<String>,
}

#[derive(Debug, Serialize)]
struct CheckoutData {
    order_hash_id: Uuid,
    subtotal: Decimal,
    discount_amount: Decimal,
    tax_amount: Decimal,
    tip_amount: Decimal,
    #[serde(default)]
    extra_charge_amount: Decimal,
    grand_total: Decimal,
    due_amount: Decimal,
}

#[derive(Debug, Serialize)]
struct SplitPreviewData {
    order_hash_id: Uuid,
    split_count: i32,
    grand_total: Decimal,
    each_amount: Decimal,
    remainder: Decimal,
}

#[derive(Debug, Deserialize, Serialize)]
struct InvoiceData {
    hash_id: Uuid,
    invoice_number: String,
    order_hash_id: Uuid,
    subtotal: Decimal,
    discount_amount: Decimal,
    tax_amount: Decimal,
    tip_amount: Decimal,
    #[serde(default)]
    extra_charge_amount: Decimal,
    grand_total: Decimal,
    amount_paid: Decimal,
    due_amount: Decimal,
    created_at: DateTime<Utc>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/checkout/calculate", post(calculate_checkout))
        .route(
            "/api/v1/checkout/split-bill/preview",
            post(preview_split_bill),
        )
        .route(
            "/api/v1/invoices",
            post(create_invoice).get(list_invoices_feed),
        )
        .route(
            "/api/v1/invoices/daily-summaries",
            axum::routing::get(get_daily_invoice_summaries),
        )
        .route("/api/v1/invoices/{invoice_id}", get(get_invoice))
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

fn require_checkout(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("checkout:calculate") || auth.has_permission("invoices:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

fn require_invoice(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("invoices:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

async fn calculate_checkout(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CheckoutRequest>,
) -> Result<Response, ApiError> {
    require_checkout(&auth, meta)?;
    validate_payload(&request, meta)?;
    let data = calculate(&state, auth.cafe_id, request, meta).await?;
    Ok(success(
        meta,
        StatusCode::OK,
        "Checkout calculation completed successfully.",
        data,
    ))
}

async fn preview_split_bill(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<SplitPreviewRequest>,
) -> Result<Response, ApiError> {
    require_checkout(&auth, meta)?;
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        "SELECT grand_total FROM orders \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR SHARE",
    )
    .bind(request.order_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let grand_total: Decimal = row
        .try_get("grand_total")
        .map_err(|error| ApiError::internal(meta, error))?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let split_count = Decimal::from(request.split_count);
    let each = (grand_total / split_count).round_dp(2);
    let remainder = grand_total - (each * split_count);
    Ok(success(
        meta,
        StatusCode::OK,
        "Split-bill preview calculated successfully.",
        SplitPreviewData {
            order_hash_id: request.order_hash_id,
            split_count: request.split_count,
            grand_total,
            each_amount: each,
            remainder,
        },
    ))
}

async fn create_invoice(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<CreateInvoiceRequest>,
) -> Result<Response, ApiError> {
    require_invoice(&auth, meta)?;
    validate_payload(&request, meta)?;
    if request.tenders.is_empty() {
        return Err(ApiError::validation(
            meta,
            "At least one tender is required.",
            "tenders",
        ));
    }
    let mut tender_total = Decimal::ZERO;
    for tender in &request.tenders {
        if tender.amount <= Decimal::ZERO {
            return Err(ApiError::validation(
                meta,
                "Tender amount must be greater than zero.",
                "tenders",
            ));
        }
        tender_total += tender.amount;
    }
    let idempotency_key = super::orders::parse_idempotency_key(&headers, meta)?;
    let request_hash = Sha256::digest(
        serde_json::to_vec(&request).map_err(|error| ApiError::internal(meta, error))?,
    )
    .to_vec();
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(key) = idempotency_key {
        if let Some(record) =
            super::orders::lookup_idempotency(&mut transaction, auth.cafe_id, key, meta).await?
        {
            if record.request_hash != request_hash {
                return Err(ApiError::conflict(meta));
            }
            if record.state == "completed" {
                let data = serde_json::from_value::<InvoiceData>(record.response_body.ok_or_else(
                    || ApiError::internal(meta, "missing idempotent invoice result"),
                )?)
                .map_err(|error| ApiError::internal(meta, error))?;
                transaction
                    .commit()
                    .await
                    .map_err(|error| ApiError::internal(meta, error))?;
                return Ok(success(
                    meta,
                    StatusCode::CREATED,
                    "Invoice created successfully.",
                    data,
                ));
            }
            return Err(ApiError::conflict(meta));
        }
        super::orders::insert_idempotency(
            &mut transaction,
            auth.cafe_id,
            key,
            "invoice.create",
            &request_hash,
            meta,
        )
        .await?;
    }
    let order = sqlx::query(
        r#"
        SELECT id, hash_id, status, customer_id, customer_name, phone_number, iso_code,
               subtotal_amount, discount_amount, tax_amount, grand_total
        FROM orders
        WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE
        FOR UPDATE
        "#,
    )
    .bind(request.order_hash_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let order_status: String = order
        .try_get("status")
        .map_err(|error| ApiError::internal(meta, error))?;
    if order_status == "cancelled" {
        return Err(ApiError::conflict(meta));
    }
    let order_id: i64 = order
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing_invoice = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM invoices WHERE cafe_id = $1 AND order_id = $2",
    )
    .bind(auth.cafe_id)
    .bind(order_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if existing_invoice.is_some() {
        return Err(ApiError::conflict(meta));
    }
    let subtotal: Decimal = order
        .try_get("subtotal_amount")
        .map_err(|error| ApiError::internal(meta, error))?;
    let (discount, tax_percent, extra_charge) = resolve_default_adjustments_tx(
        &mut transaction,
        auth.cafe_id,
        subtotal,
        request.discount_amount,
        request.tax_percentage,
        request.extra_charge_amount,
        meta,
    )
    .await?;
    let totals = compute_checkout_totals(
        subtotal,
        discount,
        extra_charge,
        tax_percent,
        request.tip_amount,
        request.tip_percentage,
        meta,
    )?;
    let discount = totals.discount;
    let tax = totals.tax;
    let tip = totals.tip;
    let tip_percent = totals.tip_percent;
    let extra_charge = totals.extra_charge;
    let taxable = totals.taxable;
    let grand_total = totals.grand_total;
    if tender_total < grand_total {
        return Err(ApiError::validation(
            meta,
            "Tender total is less than the invoice amount.",
            "tenders",
        ));
    }
    let invoice_number = format!(
        "INV-{}-{}",
        Utc::now().format("%Y%m%d"),
        Uuid::new_v4().simple()
    );
    let customer_id: Option<i64> = order
        .try_get("customer_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let customer_name: Option<String> = order
        .try_get("customer_name")
        .map_err(|error| ApiError::internal(meta, error))?;
    let phone_number: Option<String> = order
        .try_get("phone_number")
        .map_err(|error| ApiError::internal(meta, error))?;
    let iso_code: Option<String> = order
        .try_get("iso_code")
        .map_err(|error| ApiError::internal(meta, error))?;
    let (cash_received, change_amount) =
        compute_cash_and_change(grand_total, tender_total, request.cash_received, meta)?;
    let primary_payment_method = request
        .tenders
        .first()
        .map(|tender| tender.payment_method_name.trim().to_owned())
        .filter(|name| !name.is_empty());
    let primary_payment_mode_id = if let Some(ref method_name) = primary_payment_method {
        sqlx::query_scalar::<_, i64>(
            "SELECT id FROM payment_modes \
             WHERE cafe_id = $1 AND LOWER(payment_method_name) = LOWER($2) AND is_enabled = TRUE \
             LIMIT 1",
        )
        .bind(auth.cafe_id)
        .bind(method_name)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
    } else {
        None
    };
    let invoice_row = sqlx::query(
        r#"
        INSERT INTO invoices
            (invoice_number, cafe_id, hash_id, order_id, customer_id, customer_name,
             phone_number, iso_code, payment_mode_id, payment_method_name,
             payment_method_details,
             tax_percentage, taxable_amount, tax_cost,
             discount_type, discount_amount, total_cost, net_payment_amount,
             record_amount_paid, tip_amount, tip_percentage,
             cash_received, change_amount, created_by, updated_by)
        VALUES ($1, $2, COALESCE($3, gen_random_uuid()), $4, $5, $6, $7, $8,
                $9, $10, $11, $12, $13, $14, 0, $15, $16, $16, $17, $18, $19, $20, $21, $22, $22)
        RETURNING id, hash_id, created_at
        "#,
    )
    .bind(&invoice_number)
    .bind(auth.cafe_id)
    .bind(request.client_hash_id)
    .bind(order_id)
    .bind(customer_id)
    .bind(customer_name)
    .bind(phone_number)
    .bind(iso_code)
    .bind(primary_payment_mode_id)
    .bind(primary_payment_method)
    .bind(serde_json::json!({ "extra_charge_amount": extra_charge }))
    .bind(tax_percent)
    .bind(taxable)
    .bind(tax)
    .bind(discount)
    .bind(grand_total)
    .bind(grand_total)
    .bind(tip)
    .bind(tip_percent)
    .bind(cash_received)
    .bind(change_amount)
    .bind(auth.user_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let invoice_row_id: i64 = invoice_row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let invoice_hash_id: Uuid = invoice_row
        .try_get("hash_id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let created_at: DateTime<Utc> = invoice_row
        .try_get("created_at")
        .map_err(|error| ApiError::internal(meta, error))?;
    let order_items = sqlx::query(
        r#"
        SELECT id, item_id, item_name, quantity, selling_price
        FROM order_items
        WHERE cafe_id = $1 AND order_id = $2 AND status <> 'cancelled'
        ORDER BY id ASC
        "#,
    )
    .bind(auth.cafe_id)
    .bind(order_id)
    .fetch_all(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    for row in &order_items {
        let order_item_id: i64 = row
            .try_get("id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let item_id: Option<i64> = row
            .try_get("item_id")
            .map_err(|error| ApiError::internal(meta, error))?;
        let item_name: String = row
            .try_get("item_name")
            .map_err(|error| ApiError::internal(meta, error))?;
        let quantity: i32 = row
            .try_get("quantity")
            .map_err(|error| ApiError::internal(meta, error))?;
        let selling_price: Decimal = row
            .try_get("selling_price")
            .map_err(|error| ApiError::internal(meta, error))?;
        let total = selling_price * Decimal::from(quantity);
        sqlx::query(
            r#"
            INSERT INTO invoice_items
                (cafe_id, invoice_id, order_item_id, item_id, item_name,
                 quantity, selling_price, total_price)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            "#,
        )
        .bind(auth.cafe_id)
        .bind(invoice_row_id)
        .bind(order_item_id)
        .bind(item_id)
        .bind(item_name)
        .bind(quantity)
        .bind(selling_price)
        .bind(total)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    for tender in &request.tenders {
        sqlx::query(
            r#"
            INSERT INTO payment_transactions
                (cafe_id, invoice_id, payment_method_name,
                 amount, transaction_reference, payment_status)
            VALUES ($1, $2, $3, $4, $5, 'success')
            "#,
        )
        .bind(auth.cafe_id)
        .bind(invoice_row_id)
        .bind(&tender.payment_method_name)
        .bind(tender.amount)
        .bind(&tender.transaction_reference)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    sqlx::query(
        "UPDATE orders SET status = 'completed', updated_by = $1, updated_at = NOW() WHERE id = $2",
    )
    .bind(auth.user_id)
    .bind(order_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(cid) = customer_id {
        super::customers::record_invoice_loyalty_tx(
            &mut transaction,
            auth.cafe_id,
            cid,
            order_id,
            invoice_row_id,
            grand_total,
            meta,
        )
        .await?;
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "invoice.created",
        "invoice",
        Some(invoice_hash_id),
        meta,
    )
    .await?;
    let response_data = InvoiceData {
        hash_id: invoice_hash_id,
        invoice_number,
        order_hash_id: request.order_hash_id,
        subtotal,
        discount_amount: discount,
        tax_amount: tax,
        tip_amount: tip,
        extra_charge_amount: extra_charge,
        grand_total,
        amount_paid: tender_total,
        due_amount: Decimal::ZERO,
        created_at,
    };
    if let Some(key) = idempotency_key {
        let response_body = serde_json::to_value(&response_data)
            .map_err(|error| ApiError::internal(meta, error))?;
        super::orders::complete_idempotency(
            &mut transaction,
            auth.cafe_id,
            key,
            StatusCode::CREATED.as_u16(),
            &response_body,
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
        StatusCode::CREATED,
        "Invoice created successfully.",
        response_data,
    ))
}

pub(super) async fn apply_offline_invoice(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    operation: &str,
    payload: serde_json::Value,
) -> Result<Uuid, ApiError> {
    if operation == "UPDATE" {
        let mutation: OfflineInvoiceMutationPayload =
            serde_json::from_value(payload).map_err(|_| {
                ApiError::validation(
                    meta,
                    "Offline invoice update payload is invalid.",
                    "invoices",
                )
            })?;
        return update_offline_invoice(state, meta, auth, mutation).await;
    }
    if operation == "VOID" || operation == "REFUND" {
        let mutation: OfflineInvoiceMutationPayload =
            serde_json::from_value(payload).map_err(|_| {
                ApiError::validation(
                    meta,
                    "Offline invoice financial mutation payload is invalid.",
                    "invoices",
                )
            })?;
        return void_or_refund_offline_invoice(state, meta, auth, mutation, operation).await;
    }
    if operation != "CREATE" {
        return Err(ApiError::conflict(meta));
    }
    let invoice: OfflineInvoicePayload = serde_json::from_value(payload).map_err(|_| {
        ApiError::validation(meta, "Offline invoice payload is invalid.", "invoices")
    })?;
    let invoice_hash_id = invoice.hash_id;
    let idempotency_key = HeaderValue::from_str(&invoice.idempotency_key.to_string())
        .map_err(|error| ApiError::internal(meta, error))?;
    let mut headers = HeaderMap::new();
    headers.insert("x-idempotency-key", idempotency_key);
    let request = CreateInvoiceRequest {
        client_hash_id: Some(invoice.hash_id),
        order_hash_id: invoice.order_hash_id,
        discount_amount: invoice.discount_amount,
        tax_percentage: invoice.tax_percentage,
        tip_amount: invoice.tip_amount,
        tip_percentage: invoice.tip_percentage,
        extra_charge_amount: None,
        cash_received: invoice.cash_received,
        tenders: invoice
            .tenders
            .into_iter()
            .map(|tender| Tender {
                payment_method_name: tender.payment_method_name,
                amount: tender.amount,
                transaction_reference: tender.transaction_reference,
            })
            .collect(),
    };
    create_invoice(
        State(state),
        headers,
        Extension(meta),
        Extension(auth),
        Json(request),
    )
    .await?;
    Ok(invoice_hash_id)
}

async fn update_offline_invoice(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    mutation: OfflineInvoiceMutationPayload,
) -> Result<Uuid, ApiError> {
    require_write_for_financial(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(key) = mutation.idempotency_key {
        let request_hash = Sha256::digest(
            serde_json::to_vec(&mutation).map_err(|error| ApiError::internal(meta, error))?,
        )
        .to_vec();
        if let Some(record) =
            super::orders::lookup_idempotency(&mut transaction, auth.cafe_id, key, meta).await?
        {
            if record.request_hash != request_hash {
                return Err(ApiError::conflict(meta));
            }
            if record.state == "completed" {
                transaction
                    .commit()
                    .await
                    .map_err(|error| ApiError::internal(meta, error))?;
                return Ok(mutation.hash_id);
            }
            return Err(ApiError::conflict(meta));
        }
        super::orders::insert_idempotency(
            &mut transaction,
            auth.cafe_id,
            key,
            "invoice.update",
            &request_hash,
            meta,
        )
        .await?;
    }
    let invoice = sqlx::query(
        r#"
        SELECT i.id, i.order_id, i.is_deleted, o.subtotal_amount
        FROM invoices i
        JOIN orders o ON o.id = i.order_id
        WHERE i.cafe_id = $1 AND i.hash_id = $2
        FOR UPDATE
        "#,
    )
    .bind(auth.cafe_id)
    .bind(mutation.hash_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let Some(invoice) = invoice else {
        return Err(ApiError::not_found(meta));
    };
    if invoice
        .try_get::<bool, _>("is_deleted")
        .map_err(|error| ApiError::internal(meta, error))?
    {
        return Err(ApiError::conflict(meta));
    }
    let invoice_id: i64 = invoice
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let subtotal: Decimal = invoice
        .try_get("subtotal_amount")
        .map_err(|error| ApiError::internal(meta, error))?;
    let discount = mutation.discount_amount.unwrap_or(Decimal::ZERO);
    let tax_percent = mutation.tax_percentage.unwrap_or(Decimal::ZERO);
    let tip_percent = mutation.tip_percentage.unwrap_or(Decimal::ZERO);
    let tip = mutation
        .tip_amount
        .unwrap_or_else(|| subtotal * tip_percent / Decimal::from(100));
    if discount < Decimal::ZERO
        || tax_percent < Decimal::ZERO
        || tip_percent < Decimal::ZERO
        || tip < Decimal::ZERO
        || discount > subtotal
        || tax_percent > Decimal::from(100)
        || tip_percent > Decimal::from(100)
    {
        return Err(ApiError::validation(
            meta,
            "Invoice adjustments are outside allowed ranges.",
            "discount_amount",
        ));
    }
    let taxable = subtotal - discount;
    let tax = (taxable * tax_percent / Decimal::from(100)).round_dp(2);
    let tip = tip.round_dp(2);
    let grand_total = (taxable + tax + tip).round_dp(2);
    let mut tender_total = Decimal::ZERO;
    for tender in mutation.tenders.as_deref().unwrap_or_default() {
        if tender.amount <= Decimal::ZERO {
            return Err(ApiError::validation(
                meta,
                "Tender amount must be greater than zero.",
                "tenders",
            ));
        }
        tender_total += tender.amount;
    }
    if let Some(tenders) = &mutation.tenders {
        if tenders.is_empty() {
            return Err(ApiError::validation(
                meta,
                "At least one tender is required when updating tenders.",
                "tenders",
            ));
        }
        if tender_total < grand_total {
            return Err(ApiError::validation(
                meta,
                "Tender total is less than the invoice amount.",
                "tenders",
            ));
        }
    } else {
        let existing_paid: Decimal = sqlx::query_scalar(
            "SELECT record_amount_paid FROM invoices WHERE cafe_id = $1 AND id = $2",
        )
        .bind(auth.cafe_id)
        .bind(invoice_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        if existing_paid < grand_total {
            return Err(ApiError::validation(
                meta,
                "Existing payments are less than the updated invoice amount.",
                "tenders",
            ));
        }
    }
    sqlx::query(
        r#"
        UPDATE invoices
        SET tax_percentage = $1, taxable_amount = $2, tax_cost = $3,
            discount_amount = $4, total_cost = $5, net_payment_amount = $5,
            record_amount_paid = CASE WHEN $6 THEN $7 ELSE record_amount_paid END,
            tip_amount = $8, tip_percentage = $9, updated_by = $10, updated_at = NOW()
        WHERE cafe_id = $11 AND id = $12
        "#,
    )
    .bind(tax_percent)
    .bind(taxable)
    .bind(tax)
    .bind(discount)
    .bind(grand_total)
    .bind(mutation.tenders.is_some())
    .bind(tender_total)
    .bind(tip)
    .bind(tip_percent)
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .bind(invoice_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(tenders) = &mutation.tenders {
        let existing_net: Decimal = sqlx::query_scalar(
            r#"
            SELECT COALESCE(SUM(
                CASE
                    WHEN payment_status = 'success' THEN amount
                    WHEN payment_status = 'refunded' THEN -amount
                    ELSE 0
                END
            ), 0)
            FROM payment_transactions
            WHERE cafe_id = $1 AND invoice_id = $2
            "#,
        )
        .bind(auth.cafe_id)
        .bind(invoice_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
        if existing_net > Decimal::ZERO {
            sqlx::query(
                r#"
                INSERT INTO payment_transactions
                    (cafe_id, invoice_id, payment_method_name, amount,
                     transaction_reference, payment_status)
                VALUES ($1, $2, 'offline_sync_reversal', $3,
                        'invoice.offline_update_reversal', 'refunded')
                "#,
            )
            .bind(auth.cafe_id)
            .bind(invoice_id)
            .bind(existing_net)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
        for tender in tenders {
            sqlx::query(
                r#"
                INSERT INTO payment_transactions
                    (cafe_id, invoice_id, payment_method_name, amount,
                     transaction_reference, payment_status)
                VALUES ($1, $2, $3, $4, $5, 'success')
                "#,
            )
            .bind(auth.cafe_id)
            .bind(invoice_id)
            .bind(&tender.payment_method_name)
            .bind(tender.amount)
            .bind(&tender.transaction_reference)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
        }
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "invoice.offline_updated",
        "invoice",
        Some(mutation.hash_id),
        meta,
    )
    .await?;
    if let Some(key) = mutation.idempotency_key {
        super::orders::complete_idempotency(
            &mut transaction,
            auth.cafe_id,
            key,
            StatusCode::OK.as_u16(),
            &serde_json::json!({"hash_id": mutation.hash_id}),
            meta,
        )
        .await?;
    }
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    Ok(mutation.hash_id)
}

async fn void_or_refund_offline_invoice(
    state: AppState,
    meta: RequestMeta,
    auth: AuthContext,
    mutation: OfflineInvoiceMutationPayload,
    operation: &str,
) -> Result<Uuid, ApiError> {
    require_write_for_financial(&auth, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(key) = mutation.idempotency_key {
        let request_hash = Sha256::digest(
            serde_json::to_vec(&mutation).map_err(|error| ApiError::internal(meta, error))?,
        )
        .to_vec();
        if let Some(record) =
            super::orders::lookup_idempotency(&mut transaction, auth.cafe_id, key, meta).await?
        {
            if record.request_hash != request_hash {
                return Err(ApiError::conflict(meta));
            }
            if record.state == "completed" {
                transaction
                    .commit()
                    .await
                    .map_err(|error| ApiError::internal(meta, error))?;
                return Ok(mutation.hash_id);
            }
            return Err(ApiError::conflict(meta));
        }
        super::orders::insert_idempotency(
            &mut transaction,
            auth.cafe_id,
            key,
            if operation == "VOID" {
                "invoice.void"
            } else {
                "invoice.refund"
            },
            &request_hash,
            meta,
        )
        .await?;
    }
    let invoice_row = sqlx::query(
        r#"
        SELECT id, is_deleted
        FROM invoices
        WHERE cafe_id = $1 AND hash_id = $2
        FOR UPDATE
        "#,
    )
    .bind(auth.cafe_id)
    .bind(mutation.hash_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let invoice_id: i64 = invoice_row
        .try_get("id")
        .map_err(|error| ApiError::internal(meta, error))?;
    let is_deleted: bool = invoice_row
        .try_get("is_deleted")
        .map_err(|error| ApiError::internal(meta, error))?;
    if is_deleted {
        return Err(ApiError::conflict(meta));
    }
    let net_paid: Decimal = sqlx::query_scalar(
        r#"
        SELECT COALESCE(SUM(
            CASE
                WHEN payment_status = 'success' THEN amount
                WHEN payment_status = 'refunded' THEN -amount
                ELSE 0
            END
        ), 0)
        FROM payment_transactions
        WHERE cafe_id = $1 AND invoice_id = $2
        "#,
    )
    .bind(auth.cafe_id)
    .bind(invoice_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    let refund_amount = if operation == "VOID" {
        net_paid
    } else {
        resolve_refund_amount(mutation.refund_amount, net_paid, meta)?
    };
    if operation == "VOID" {
        sqlx::query(
            "UPDATE invoices SET is_deleted = TRUE, record_amount_paid = 0, \
             updated_by = $1, updated_at = NOW() \
             WHERE cafe_id = $2 AND id = $3",
        )
        .bind(auth.user_id)
        .bind(auth.cafe_id)
        .bind(invoice_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    } else if refund_amount > Decimal::ZERO {
        sqlx::query(
            "UPDATE invoices SET record_amount_paid = GREATEST(record_amount_paid - $1, 0), \
             updated_by = $2, updated_at = NOW() \
             WHERE cafe_id = $3 AND id = $4",
        )
        .bind(refund_amount)
        .bind(auth.user_id)
        .bind(auth.cafe_id)
        .bind(invoice_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    if refund_amount > Decimal::ZERO {
        sqlx::query(
            r#"
            INSERT INTO payment_transactions
                (cafe_id, invoice_id, payment_method_name, amount,
                 transaction_reference, payment_status)
            VALUES ($1, $2, 'offline_sync_refund', $3, $4, 'refunded')
            "#,
        )
        .bind(auth.cafe_id)
        .bind(invoice_id)
        .bind(refund_amount)
        .bind(operation)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    }
    sqlx::query(
        r#"
        INSERT INTO void_refund_logs
            (cafe_id, event_type, reference_type, invoice_id, amount_affected,
             reason_code, reason_label, custom_notes, performed_by, created_by)
        VALUES ($1, $2, 'invoice', $3, $4, 'offline_sync', $5, $6, 'offline-sync', $7)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(if operation == "VOID" {
        "invoice_void"
    } else {
        "refund"
    })
    .bind(invoice_id)
    .bind(refund_amount)
    .bind(operation)
    .bind(&mutation.reason)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        if operation == "VOID" {
            "invoice.offline_void"
        } else {
            "invoice.offline_refund"
        },
        "invoice",
        Some(mutation.hash_id),
        meta,
    )
    .await?;
    if let Some(key) = mutation.idempotency_key {
        super::orders::complete_idempotency(
            &mut transaction,
            auth.cafe_id,
            key,
            StatusCode::OK.as_u16(),
            &serde_json::json!({"hash_id": mutation.hash_id}),
            meta,
        )
        .await?;
    }
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    super::cache::invalidate(&state.redis, auth.cafe_id, "void_refund_logs").await;
    Ok(mutation.hash_id)
}

fn require_write_for_financial(auth: &AuthContext, meta: RequestMeta) -> Result<(), ApiError> {
    if auth.has_permission("financial:write") || auth.has_permission("invoices:write") {
        Ok(())
    } else {
        Err(ApiError::forbidden(meta))
    }
}

#[derive(Debug, Deserialize)]
struct InvoiceFeedQuery {
    limit: Option<i64>,
    max_day_key: Option<String>,
    cursor_created_at: Option<DateTime<Utc>>,
    cursor_id: Option<i64>,
}

#[derive(Debug, Serialize)]
struct InvoiceFeedItem {
    id: i64,
    hash_id: Uuid,
    invoice_number: String,
    order_hash_id: Uuid,
    customer_name: Option<String>,
    phone_number: Option<String>,
    payment_method_name: Option<String>,
    payment_method_details: serde_json::Value,
    grand_total: Decimal,
    record_amount_paid: Decimal,
    due_amount: Decimal,
    day_key: String,
    created_at_ms: i64,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct InvoiceFeedData {
    items: Vec<InvoiceFeedItem>,
    has_more: bool,
    next_cursor_created_at: Option<DateTime<Utc>>,
    next_cursor_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct DailySummariesQuery {
    day_keys: String,
}

#[derive(Debug, Serialize)]
struct DailyInvoiceSummaryItem {
    day_key: String,
    invoice_count: i32,
    received_total: Decimal,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct DailyInvoiceSummariesData {
    summaries: std::collections::BTreeMap<String, DailyInvoiceSummaryItem>,
}

async fn list_invoices_feed(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<InvoiceFeedQuery>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("invoices:read") && !auth.has_permission("invoices:write") {
        return Err(ApiError::forbidden(meta));
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let fetch_limit = limit + 1;
    let max_day_end = match query.max_day_key.as_deref() {
        Some(day_key) if !day_key.trim().is_empty() => {
            let parsed =
                chrono::NaiveDate::parse_from_str(day_key.trim(), "%d-%m-%Y").map_err(|_| {
                    ApiError::validation(
                        meta,
                        "Invalid max_day_key; expected DD-MM-YYYY.",
                        "max_day_key",
                    )
                })?;
            let next_day = parsed
                .succ_opt()
                .ok_or_else(|| ApiError::validation(meta, "Invalid max_day_key.", "max_day_key"))?;
            Some(
                next_day
                    .and_hms_opt(0, 0, 0)
                    .expect("valid midnight")
                    .and_utc(),
            )
        }
        _ => None,
    };

    let rows = sqlx::query(
        r#"
        SELECT i.id, i.hash_id, i.invoice_number, o.hash_id AS order_hash_id,
               i.customer_name, i.phone_number, i.payment_method_name,
               i.payment_method_details, i.net_payment_amount AS grand_total,
               i.record_amount_paid, i.created_at
        FROM invoices i
        JOIN orders o ON o.id = i.order_id
        WHERE i.cafe_id = $1
          AND i.is_deleted = FALSE
          AND ($2::timestamptz IS NULL OR i.created_at < $2)
          AND (
              $3::timestamptz IS NULL
              OR i.created_at < $3
              OR (i.created_at = $3 AND ($4::bigint IS NULL OR i.id < $4))
          )
        ORDER BY i.created_at DESC, i.id DESC
        LIMIT $5
        "#,
    )
    .bind(auth.cafe_id)
    .bind(max_day_end)
    .bind(query.cursor_created_at)
    .bind(query.cursor_id)
    .bind(fetch_limit)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let has_more = rows.len() as i64 > limit;
    let mut items = Vec::with_capacity(limit as usize);
    for row in rows.into_iter().take(limit as usize) {
        let grand_total: Decimal = row
            .try_get("grand_total")
            .map_err(|error| ApiError::internal(meta, error))?;
        let record_amount_paid: Decimal = row
            .try_get("record_amount_paid")
            .map_err(|error| ApiError::internal(meta, error))?;
        let created_at: DateTime<Utc> = row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?;
        items.push(InvoiceFeedItem {
            id: row
                .try_get("id")
                .map_err(|error| ApiError::internal(meta, error))?,
            hash_id: row
                .try_get("hash_id")
                .map_err(|error| ApiError::internal(meta, error))?,
            invoice_number: row
                .try_get("invoice_number")
                .map_err(|error| ApiError::internal(meta, error))?,
            order_hash_id: row
                .try_get("order_hash_id")
                .map_err(|error| ApiError::internal(meta, error))?,
            customer_name: row
                .try_get("customer_name")
                .map_err(|error| ApiError::internal(meta, error))?,
            phone_number: row
                .try_get("phone_number")
                .map_err(|error| ApiError::internal(meta, error))?,
            payment_method_name: row
                .try_get("payment_method_name")
                .map_err(|error| ApiError::internal(meta, error))?,
            payment_method_details: row
                .try_get("payment_method_details")
                .map_err(|error| ApiError::internal(meta, error))?,
            grand_total,
            record_amount_paid,
            due_amount: (grand_total - record_amount_paid).max(Decimal::ZERO),
            day_key: created_at.format("%d-%m-%Y").to_string(),
            created_at_ms: created_at.timestamp_millis(),
            created_at,
        });
    }

    let (next_cursor_created_at, next_cursor_id) = if has_more {
        items
            .last()
            .map(|last| (Some(last.created_at), Some(last.id)))
            .unwrap_or((None, None))
    } else {
        (None, None)
    };

    Ok(success(
        meta,
        StatusCode::OK,
        "Invoices retrieved successfully.",
        InvoiceFeedData {
            items,
            has_more,
            next_cursor_created_at,
            next_cursor_id,
        },
    ))
}

async fn get_daily_invoice_summaries(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Query(query): Query<DailySummariesQuery>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("invoices:read") && !auth.has_permission("invoices:write") {
        return Err(ApiError::forbidden(meta));
    }
    let day_keys: Vec<String> = query
        .day_keys
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if day_keys.is_empty() {
        return Ok(success(
            meta,
            StatusCode::OK,
            "Daily invoice summaries retrieved successfully.",
            DailyInvoiceSummariesData {
                summaries: std::collections::BTreeMap::new(),
            },
        ));
    }
    for day_key in &day_keys {
        chrono::NaiveDate::parse_from_str(day_key, "%d-%m-%Y").map_err(|_| {
            ApiError::validation(
                meta,
                "Invalid day_keys; expected comma-separated DD-MM-YYYY.",
                "day_keys",
            )
        })?;
    }

    let rows = sqlx::query(
        r#"
        SELECT day_key, invoice_count, received_total, updated_at
        FROM daily_invoice_summaries
        WHERE cafe_id = $1 AND day_key = ANY($2)
        "#,
    )
    .bind(auth.cafe_id)
    .bind(&day_keys)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let mut summaries = std::collections::BTreeMap::new();
    for row in rows {
        let day_key: String = row
            .try_get("day_key")
            .map_err(|error| ApiError::internal(meta, error))?;
        summaries.insert(
            day_key.clone(),
            DailyInvoiceSummaryItem {
                day_key,
                invoice_count: row
                    .try_get("invoice_count")
                    .map_err(|error| ApiError::internal(meta, error))?,
                received_total: row
                    .try_get("received_total")
                    .map_err(|error| ApiError::internal(meta, error))?,
                updated_at: row
                    .try_get("updated_at")
                    .map_err(|error| ApiError::internal(meta, error))?,
            },
        );
    }

    Ok(success(
        meta,
        StatusCode::OK,
        "Daily invoice summaries retrieved successfully.",
        DailyInvoiceSummariesData { summaries },
    ))
}

async fn get_invoice(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Path(invoice_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    if !auth.has_permission("invoices:read") && !auth.has_permission("invoices:write") {
        return Err(ApiError::forbidden(meta));
    }
    let row = sqlx::query(
        r#"
        SELECT i.hash_id, i.invoice_number, o.hash_id AS order_hash_id,
               i.taxable_amount AS subtotal, i.discount_amount, i.tax_cost,
               i.tip_amount, i.payment_method_details, i.net_payment_amount AS grand_total,
               i.record_amount_paid, i.created_at
        FROM invoices i
        JOIN orders o ON o.id = i.order_id
        WHERE i.hash_id = $1 AND i.cafe_id = $2 AND i.is_deleted = FALSE
        "#,
    )
    .bind(invoice_id)
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let grand_total: Decimal = row
        .try_get("grand_total")
        .map_err(|error| ApiError::internal(meta, error))?;
    let amount_paid: Decimal = row
        .try_get("record_amount_paid")
        .map_err(|error| ApiError::internal(meta, error))?;
    let details: serde_json::Value = row
        .try_get("payment_method_details")
        .map_err(|error| ApiError::internal(meta, error))?;
    let extra_charge_amount = details
        .get("extra_charge_amount")
        .and_then(|v| serde_json::from_value::<Decimal>(v.clone()).ok())
        .unwrap_or(Decimal::ZERO);
    let invoice = InvoiceData {
        hash_id: row
            .try_get("hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        invoice_number: row
            .try_get("invoice_number")
            .map_err(|error| ApiError::internal(meta, error))?,
        order_hash_id: row
            .try_get("order_hash_id")
            .map_err(|error| ApiError::internal(meta, error))?,
        subtotal: row
            .try_get("subtotal")
            .map_err(|error| ApiError::internal(meta, error))?,
        discount_amount: row
            .try_get("discount_amount")
            .map_err(|error| ApiError::internal(meta, error))?,
        tax_amount: row
            .try_get("tax_cost")
            .map_err(|error| ApiError::internal(meta, error))?,
        tip_amount: row
            .try_get("tip_amount")
            .map_err(|error| ApiError::internal(meta, error))?,
        extra_charge_amount,
        grand_total,
        amount_paid,
        due_amount: (grand_total - amount_paid).max(Decimal::ZERO),
        created_at: row
            .try_get("created_at")
            .map_err(|error| ApiError::internal(meta, error))?,
    };
    Ok(success(
        meta,
        StatusCode::OK,
        "Invoice retrieved successfully.",
        invoice,
    ))
}

async fn calculate(
    state: &AppState,
    cafe_id: i64,
    request: CheckoutRequest,
    meta: RequestMeta,
) -> Result<CheckoutData, ApiError> {
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row = sqlx::query(
        "SELECT subtotal_amount FROM orders \
         WHERE hash_id = $1 AND cafe_id = $2 AND is_deleted = FALSE FOR SHARE",
    )
    .bind(request.order_hash_id)
    .bind(cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::not_found(meta))?;
    let subtotal: Decimal = row
        .try_get("subtotal_amount")
        .map_err(|error| ApiError::internal(meta, error))?;
    let (discount, tax_percent, extra_charge) = resolve_default_adjustments_tx(
        &mut transaction,
        cafe_id,
        subtotal,
        request.discount_amount,
        request.tax_percentage,
        request.extra_charge_amount,
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let totals = compute_checkout_totals(
        subtotal,
        discount,
        extra_charge,
        tax_percent,
        request.tip_amount,
        request.tip_percentage,
        meta,
    )?;
    Ok(CheckoutData {
        order_hash_id: request.order_hash_id,
        subtotal,
        discount_amount: totals.discount,
        tax_amount: totals.tax,
        tip_amount: totals.tip,
        extra_charge_amount: totals.extra_charge,
        grand_total: totals.grand_total,
        due_amount: totals.grand_total,
    })
}

struct CheckoutTotals {
    discount: Decimal,
    taxable: Decimal,
    tax: Decimal,
    tip: Decimal,
    tip_percent: Decimal,
    extra_charge: Decimal,
    grand_total: Decimal,
}

fn compute_checkout_totals(
    subtotal: Decimal,
    discount: Decimal,
    extra_charge: Decimal,
    tax_percent: Decimal,
    tip_amount: Option<Decimal>,
    tip_percentage: Option<Decimal>,
    meta: RequestMeta,
) -> Result<CheckoutTotals, ApiError> {
    let tip_percent = tip_percentage.unwrap_or(Decimal::ZERO);
    let tip = tip_amount.unwrap_or_else(|| subtotal * tip_percent / Decimal::from(100));
    if discount < Decimal::ZERO
        || extra_charge < Decimal::ZERO
        || tax_percent < Decimal::ZERO
        || tip_percent < Decimal::ZERO
        || tip < Decimal::ZERO
        || discount > subtotal
        || tax_percent > Decimal::from(100)
        || tip_percent > Decimal::from(100)
    {
        return Err(ApiError::validation(
            meta,
            "Checkout adjustments are outside allowed ranges.",
            "discount_amount",
        ));
    }
    let taxable = (subtotal - discount).round_dp(2);
    let tax = (taxable * tax_percent / Decimal::from(100)).round_dp(2);
    let tip = tip.round_dp(2);
    let extra_charge = extra_charge.round_dp(2);
    let grand_total = (taxable + tax + tip + extra_charge).round_dp(2);
    Ok(CheckoutTotals {
        discount: discount.round_dp(2),
        taxable,
        tax,
        tip,
        tip_percent,
        extra_charge,
        grand_total,
    })
}

async fn resolve_default_adjustments_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    subtotal: Decimal,
    explicit_discount: Option<Decimal>,
    explicit_tax_percentage: Option<Decimal>,
    explicit_extra_charge: Option<Decimal>,
    meta: RequestMeta,
) -> Result<(Decimal, Decimal, Decimal), ApiError> {
    let tax_percent = match explicit_tax_percentage {
        Some(value) => value,
        None => sqlx::query_scalar::<_, Decimal>(
            "SELECT COALESCE(SUM(rate_percent), 0)::NUMERIC(12,2) \
             FROM taxes WHERE cafe_id = $1 AND is_enabled = TRUE AND is_default_add = TRUE",
        )
        .bind(cafe_id)
        .fetch_one(&mut **transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
        .min(Decimal::from(100)),
    };
    let discount = match explicit_discount {
        Some(value) => value,
        None => {
            let rows = sqlx::query(
                "SELECT value, is_percentage FROM discounts \
                 WHERE cafe_id = $1 AND is_enabled = TRUE AND is_default_add = TRUE",
            )
            .bind(cafe_id)
            .fetch_all(&mut **transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            let mut sum = Decimal::ZERO;
            for row in rows {
                let value: Decimal = row
                    .try_get("value")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let is_pct: bool = row
                    .try_get("is_percentage")
                    .map_err(|error| ApiError::internal(meta, error))?;
                sum += if is_pct {
                    subtotal * value / Decimal::from(100)
                } else {
                    value
                };
            }
            sum.round_dp(2).min(subtotal)
        }
    };
    let extra_charge = match explicit_extra_charge {
        Some(value) => value,
        None => {
            let rows = sqlx::query(
                "SELECT value, is_percentage FROM extra_charges \
                 WHERE cafe_id = $1 AND is_enabled = TRUE AND is_default_add = TRUE",
            )
            .bind(cafe_id)
            .fetch_all(&mut **transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            let mut sum = Decimal::ZERO;
            for row in rows {
                let value: Decimal = row
                    .try_get("value")
                    .map_err(|error| ApiError::internal(meta, error))?;
                let is_pct: bool = row
                    .try_get("is_percentage")
                    .map_err(|error| ApiError::internal(meta, error))?;
                sum += if is_pct {
                    subtotal * value / Decimal::from(100)
                } else {
                    value
                };
            }
            sum.round_dp(2)
        }
    };
    Ok((discount, tax_percent, extra_charge))
}

#[allow(dead_code)]
fn validate_offline_invoice_mutation(
    operation: &str,
    payload: &OfflineInvoiceMutationPayload,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    if matches!(operation, "UPDATE" | "VOID" | "REFUND") && payload.idempotency_key.is_none() {
        return Err(ApiError::validation(
            meta,
            "idempotencyKey is required for UPDATE, VOID, and REFUND invoice mutations.",
            "idempotencyKey",
        ));
    }
    if let Some(tenders) = &payload.tenders {
        if tenders.is_empty() || tenders.len() > 20 {
            return Err(ApiError::validation(
                meta,
                "tenders must contain between 1 and 20 entries.",
                "tenders",
            ));
        }
        for tender in tenders {
            super::validation::trim_non_empty(
                meta,
                "paymentMethodName",
                &tender.payment_method_name,
                100,
            )?;
            super::validation::validate_positive_decimal(meta, "amount", tender.amount)?;
            if let Some(reference) = &tender.transaction_reference
                && reference.chars().count() > 255
            {
                return Err(ApiError::validation(
                    meta,
                    "transactionReference must not exceed 255 characters.",
                    "transactionReference",
                ));
            }
        }
    }
    if let Some(reason) = &payload.reason
        && reason.chars().count() > 500
    {
        return Err(ApiError::validation(
            meta,
            "reason must not exceed 500 characters.",
            "reason",
        ));
    }
    Ok(())
}

fn compute_cash_and_change(
    grand_total: Decimal,
    tender_total: Decimal,
    explicit_cash_received: Option<Decimal>,
    meta: RequestMeta,
) -> Result<(Decimal, Decimal), ApiError> {
    let cash_received = match explicit_cash_received {
        Some(value) => {
            if value.is_sign_negative() || value < grand_total {
                return Err(ApiError::validation(
                    meta,
                    "cash_received must be greater than or equal to grand_total.",
                    "cash_received",
                ));
            }
            value.round_dp(2)
        }
        None => tender_total.round_dp(2),
    };
    let change_amount = (cash_received - grand_total).max(Decimal::ZERO).round_dp(2);
    Ok((cash_received, change_amount))
}

fn resolve_refund_amount(
    requested_refund: Option<Decimal>,
    net_paid: Decimal,
    meta: RequestMeta,
) -> Result<Decimal, ApiError> {
    if net_paid <= Decimal::ZERO {
        return Err(ApiError::conflict(meta));
    }
    match requested_refund {
        Some(amount) => {
            if amount <= Decimal::ZERO || amount > net_paid {
                return Err(ApiError::validation(
                    meta,
                    "refund_amount must be greater than 0 and at most remaining net paid amount.",
                    "refund_amount",
                ));
            }
            Ok(amount.round_dp(2))
        }
        None => Ok(net_paid.round_dp(2)),
    }
}

#[cfg(test)]
mod financial_hardening_tests {
    use super::{
        OfflineInvoiceMutationPayload, OfflineTenderPayload, compute_cash_and_change,
        compute_checkout_totals, resolve_refund_amount, validate_offline_invoice_mutation,
    };
    use crate::error::RequestMeta;
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use uuid::Uuid;

    fn sample_payload(idempotency_key: Option<Uuid>) -> OfflineInvoiceMutationPayload {
        OfflineInvoiceMutationPayload {
            hash_id: Uuid::new_v4(),
            idempotency_key,
            order_hash_id: None,
            discount_amount: None,
            tax_percentage: None,
            tip_amount: None,
            tip_percentage: None,
            refund_amount: None,
            tenders: None,
            reason: None,
        }
    }

    #[test]
    fn offline_invoice_requires_idempotency_key_for_mutations() {
        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        assert!(validate_offline_invoice_mutation("UPDATE", &sample_payload(None), meta).is_err());
        assert!(validate_offline_invoice_mutation("VOID", &sample_payload(None), meta).is_err());
        assert!(validate_offline_invoice_mutation("REFUND", &sample_payload(None), meta).is_err());
        assert!(validate_offline_invoice_mutation("CREATE", &sample_payload(None), meta).is_ok());
        let mut p = sample_payload(Some(Uuid::new_v4()));
        p.tenders = Some(vec![OfflineTenderPayload {
            payment_method_name: "Cash".to_owned(),
            amount: Decimal::from_str("10.00").unwrap(),
            transaction_reference: None,
        }]);
        assert!(validate_offline_invoice_mutation("UPDATE", &p, meta).is_ok());
    }

    #[test]
    fn cash_change_and_partial_refund_invariants_hold() {
        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        let grand = Decimal::from_str("150.00").unwrap();
        let (cash, change) =
            compute_cash_and_change(grand, Decimal::from_str("200.00").unwrap(), None, meta)
                .unwrap();
        assert_eq!(cash, Decimal::from_str("200.00").unwrap());
        assert_eq!(change, Decimal::from_str("50.00").unwrap());

        let (cash2, change2) = compute_cash_and_change(
            grand,
            grand,
            Some(Decimal::from_str("500.00").unwrap()),
            meta,
        )
        .unwrap();
        assert_eq!(cash2, Decimal::from_str("500.00").unwrap());
        assert_eq!(change2, Decimal::from_str("350.00").unwrap());
        assert!(
            compute_cash_and_change(
                grand,
                grand,
                Some(Decimal::from_str("100.00").unwrap()),
                meta
            )
            .is_err()
        );

        let net_paid = Decimal::from_str("150.00").unwrap();
        assert_eq!(
            resolve_refund_amount(Some(Decimal::from_str("40.00").unwrap()), net_paid, meta)
                .unwrap(),
            Decimal::from_str("40.00").unwrap()
        );
        assert_eq!(
            resolve_refund_amount(None, net_paid, meta).unwrap(),
            net_paid
        );
        assert!(
            resolve_refund_amount(Some(Decimal::from_str("150.01").unwrap()), net_paid, meta)
                .is_err()
        );

        let totals = compute_checkout_totals(
            Decimal::from_str("100.00").unwrap(),
            Decimal::from_str("10.00").unwrap(),
            Decimal::from_str("5.00").unwrap(),
            Decimal::from_str("10.00").unwrap(),
            None,
            Some(Decimal::from_str("5.00").unwrap()),
            meta,
        )
        .unwrap();
        assert_eq!(totals.taxable, Decimal::from_str("90.00").unwrap());
        assert_eq!(totals.tax, Decimal::from_str("9.00").unwrap());
        assert_eq!(totals.tip, Decimal::from_str("5.00").unwrap());
        assert_eq!(totals.extra_charge, Decimal::from_str("5.00").unwrap());
        assert_eq!(totals.grand_total, Decimal::from_str("109.00").unwrap());
        assert!(
            compute_checkout_totals(
                Decimal::from(50),
                Decimal::from(60),
                Decimal::ZERO,
                Decimal::ZERO,
                None,
                None,
                meta
            )
            .is_err()
        );
    }
}
