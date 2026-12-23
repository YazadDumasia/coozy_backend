use super::Migration;

const SQL: &str = r#"
ALTER TABLE sync_queue DROP CONSTRAINT IF EXISTS sync_queue_operation_check;
ALTER TABLE sync_queue
    ADD CONSTRAINT sync_queue_operation_check
    CHECK (operation IN ('CREATE', 'UPDATE', 'DELETE', 'REORDER', 'VOID', 'REFUND'));

CREATE INDEX IF NOT EXISTS idx_sync_queue_financial_failed
    ON sync_queue(cafe_id, entity_type, status, created_at DESC)
    WHERE entity_type IN ('orders', 'invoices');
"#;

pub(crate) const MIGRATION: Migration = Migration {
    version: 10,
    name: "sync_financial_operations",
    sql: SQL,
};
