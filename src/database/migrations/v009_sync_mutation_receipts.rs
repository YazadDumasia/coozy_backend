use super::Migration;

const SQL: &str = r#"
ALTER TABLE sync_queue
    ADD COLUMN source_device_id BIGINT REFERENCES sync_devices(id) ON DELETE SET NULL,
    ADD COLUMN source_batch_id VARCHAR(160),
    ADD COLUMN source_chunk_index INTEGER CHECK (
        source_chunk_index IS NULL OR source_chunk_index > 0
    ),
    ADD COLUMN source_mutation_id BIGINT CHECK (
        source_mutation_id IS NULL OR source_mutation_id > 0
    );

CREATE UNIQUE INDEX idx_sync_queue_device_mutation
    ON sync_queue(cafe_id, source_device_id, source_mutation_id)
    WHERE source_mutation_id IS NOT NULL;

CREATE INDEX idx_sync_queue_batch
    ON sync_queue(cafe_id, source_device_id, source_batch_id, source_chunk_index);
"#;

pub(crate) const MIGRATION: Migration = Migration {
    version: 9,
    name: "sync_mutation_receipts",
    sql: SQL,
};
