use super::Migration;

const SQL: &str = r#"
CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE EXTENSION IF NOT EXISTS btree_gin;

CREATE INDEX idx_menu_categories_cafe_name_trgm
    ON menu_categories USING GIN (cafe_id, lower(name) gin_trgm_ops);

CREATE INDEX idx_menu_items_cafe_name_trgm
    ON menu_items USING GIN (cafe_id, lower(name) gin_trgm_ops);

CREATE INDEX idx_menu_items_cafe_search_tsv
    ON menu_items USING GIN (
        cafe_id,
        to_tsvector('simple', COALESCE(name, '') || ' ' || COALESCE(description, ''))
    );

CREATE INDEX idx_customers_cafe_name_trgm
    ON customers USING GIN (cafe_id, lower(name) gin_trgm_ops)
    WHERE name IS NOT NULL;

CREATE INDEX idx_customers_cafe_phone_trgm
    ON customers USING GIN (cafe_id, phone_number gin_trgm_ops);

CREATE INDEX idx_customers_cafe_email_trgm
    ON customers USING GIN (cafe_id, lower(email) gin_trgm_ops)
    WHERE email IS NOT NULL;

CREATE INDEX idx_user_logins_cafe_search_trgm
    ON user_logins USING GIN (
        cafe_id,
        (
            lower(first_name) || ' ' || lower(last_name) || ' '
            || lower(username) || ' ' || lower(email) || ' '
            || COALESCE(phone_number, '') || ' ' || lower(iso_code)
        ) gin_trgm_ops
    );

CREATE INDEX idx_void_refund_logs_cafe_search_trgm
    ON void_refund_logs USING GIN (
        cafe_id,
        (
            lower(reason_label) || ' ' || COALESCE(lower(item_name), '') || ' '
            || COALESCE(lower(table_name), '') || ' ' || COALESCE(lower(custom_notes), '')
        ) gin_trgm_ops
    );

CREATE INDEX idx_void_refund_logs_cafe_search_tsv
    ON void_refund_logs USING GIN (
        cafe_id,
        to_tsvector(
            'simple',
            COALESCE(reason_label, '') || ' ' || COALESCE(item_name, '') || ' '
            || COALESCE(table_name, '') || ' ' || COALESCE(custom_notes, '')
        )
    );
"#;

pub(crate) const MIGRATION: Migration = Migration {
    version: 13,
    name: "smart_search_indexes",
    sql: SQL,
};
