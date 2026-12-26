use super::Migration;

const SQL: &str = r#"
CREATE INDEX idx_invoices_cafe_live_created_covering
    ON invoices(cafe_id, created_at)
    INCLUDE (
        net_payment_amount,
        total_cost,
        discount_amount,
        tax_cost,
        taxable_amount,
        customer_id,
        payment_mode_id,
        payment_method_name
    )
    WHERE is_deleted = FALSE;

CREATE INDEX idx_invoices_cafe_live_customer_created
    ON invoices(cafe_id, customer_id, created_at DESC)
    INCLUDE (net_payment_amount)
    WHERE is_deleted = FALSE AND customer_id IS NOT NULL;

CREATE INDEX idx_invoice_items_invoice_covering
    ON invoice_items(invoice_id)
    INCLUDE (order_item_id, item_id, item_name, quantity, total_price, selling_price);

CREATE INDEX idx_payment_tx_invoice_success
    ON payment_transactions(invoice_id)
    INCLUDE (payment_mode_id, payment_method_name, amount)
    WHERE payment_status = 'success';

CREATE INDEX idx_expenditures_cafe_live_date
    ON expenditures(cafe_id, date)
    INCLUDE (type, category_name, amount)
    WHERE is_deleted = FALSE;

CREATE INDEX idx_purchase_cafe_inv_date
    ON purchase(cafe_id, inventory_id, purchase_date_time DESC)
    INCLUDE (purchase_qty, purchase_price);

CREATE INDEX idx_stock_adjustments_cafe_remove_date
    ON inventory_stock_adjustments(cafe_id, created_at, inventory_id)
    INCLUDE (adjusted_qty, kind, reason)
    WHERE adjustment_type = 'remove';

CREATE INDEX idx_attendance_cafe_live_emp_time
    ON attendance(cafe_id, employee_id, COALESCE(check_in, created_at) DESC)
    INCLUDE (current_status)
    WHERE is_deleted = FALSE;

CREATE INDEX idx_leaves_cafe_live_emp_dates
    ON leaves(cafe_id, employee_id, start_date, end_date)
    WHERE is_deleted = FALSE;

CREATE INDEX idx_reservations_cafe_active_datetime
    ON reservations(cafe_id, reservation_date_time)
    INCLUDE (number_of_people)
    WHERE status IN (0, 1);

CREATE INDEX idx_orders_cafe_live_type_created
    ON orders(cafe_id, order_type, created_at)
    INCLUDE (status, is_canceled, grand_total, table_info_id, table_name_text)
    WHERE is_deleted = FALSE;
"#;

pub(crate) const MIGRATION: Migration = Migration {
    version: 11,
    name: "analytics_and_sync_indexes",
    sql: SQL,
};
