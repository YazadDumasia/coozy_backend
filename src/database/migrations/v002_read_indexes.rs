use super::Migration;

const SQL: &str = r#"
CREATE INDEX idx_table_info_cafe_sort_table
    ON table_info(cafe_id, sort_order_index, table_no);
CREATE INDEX idx_menu_categories_cafe_position_name
    ON menu_categories(cafe_id, position, name);
CREATE INDEX idx_menu_categories_cafe_name_prefix
    ON menu_categories(cafe_id, lower(name) text_pattern_ops);
CREATE INDEX idx_menu_items_cafe_sort_name
    ON menu_items(cafe_id, sort_order_index, name);
CREATE INDEX idx_menu_items_cafe_category_sort
    ON menu_items(cafe_id, category_id, sort_order_index, name);
CREATE INDEX idx_menu_items_cafe_name_prefix
    ON menu_items(cafe_id, lower(name) text_pattern_ops);
CREATE INDEX idx_customers_cafe_updated
    ON customers(cafe_id, updated_at DESC);
CREATE INDEX idx_customers_cafe_name_prefix
    ON customers(cafe_id, lower(name) text_pattern_ops)
    WHERE name IS NOT NULL;
CREATE INDEX idx_customers_cafe_email_prefix
    ON customers(cafe_id, lower(email) text_pattern_ops)
    WHERE email IS NOT NULL;
CREATE INDEX idx_customers_cafe_phone_prefix
    ON customers(cafe_id, phone_number text_pattern_ops);
CREATE INDEX idx_orders_cafe_created_live
    ON orders(cafe_id, created_at DESC)
    WHERE is_deleted = FALSE;
CREATE INDEX idx_inventory_cafe_stock_enabled
    ON inventory(cafe_id, current_stock, name)
    WHERE is_enabled = TRUE;
DROP INDEX IF EXISTS idx_table_info_cafe_sort;
DROP INDEX IF EXISTS idx_categories_cafe_position;
"#;

pub const MIGRATION: Migration = Migration {
    version: 2,
    name: "read_indexes",
    sql: SQL,
};
