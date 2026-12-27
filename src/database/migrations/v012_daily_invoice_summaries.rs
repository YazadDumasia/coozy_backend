use super::Migration;

const SQL: &str = r#"
CREATE TABLE daily_invoice_summaries (
    cafe_id BIGINT NOT NULL REFERENCES cafes(id),
    day_key VARCHAR(10) NOT NULL,
    invoice_count INTEGER NOT NULL DEFAULT 0,
    received_total NUMERIC(12,2) NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (cafe_id, day_key)
);

CREATE INDEX idx_invoices_feed_cursor
    ON invoices(cafe_id, created_at DESC, id DESC)
    WHERE is_deleted = FALSE;

CREATE OR REPLACE FUNCTION sync_daily_invoice_summary()
RETURNS TRIGGER AS $$
DECLARE
    old_day VARCHAR(10);
    new_day VARCHAR(10);
BEGIN
    IF (TG_OP = 'UPDATE' OR TG_OP = 'DELETE') AND OLD.is_deleted = FALSE THEN
        old_day := to_char(OLD.created_at AT TIME ZONE 'UTC', 'DD-MM-YYYY');
        UPDATE daily_invoice_summaries
        SET invoice_count = invoice_count - 1,
            received_total = received_total - COALESCE(OLD.record_amount_paid, 0),
            updated_at = NOW()
        WHERE cafe_id = OLD.cafe_id AND day_key = old_day;

        DELETE FROM daily_invoice_summaries
        WHERE cafe_id = OLD.cafe_id AND day_key = old_day AND invoice_count <= 0;
    END IF;

    IF (TG_OP = 'INSERT' OR TG_OP = 'UPDATE') AND NEW.is_deleted = FALSE THEN
        new_day := to_char(NEW.created_at AT TIME ZONE 'UTC', 'DD-MM-YYYY');
        INSERT INTO daily_invoice_summaries (cafe_id, day_key, invoice_count, received_total, updated_at)
        VALUES (NEW.cafe_id, new_day, 1, COALESCE(NEW.record_amount_paid, 0), NOW())
        ON CONFLICT (cafe_id, day_key) DO UPDATE SET
            invoice_count = daily_invoice_summaries.invoice_count + 1,
            received_total = daily_invoice_summaries.received_total + EXCLUDED.received_total,
            updated_at = NOW();
    END IF;

    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER trg_invoices_daily_summary
AFTER INSERT OR UPDATE OF record_amount_paid, is_deleted, created_at OR DELETE ON invoices
FOR EACH ROW EXECUTE FUNCTION sync_daily_invoice_summary();

INSERT INTO daily_invoice_summaries (cafe_id, day_key, invoice_count, received_total, updated_at)
SELECT
    cafe_id,
    to_char(created_at AT TIME ZONE 'UTC', 'DD-MM-YYYY') AS day_key,
    COUNT(*)::INTEGER AS invoice_count,
    COALESCE(SUM(record_amount_paid), 0) AS received_total,
    NOW() AS updated_at
FROM invoices
WHERE is_deleted = FALSE
GROUP BY cafe_id, to_char(created_at AT TIME ZONE 'UTC', 'DD-MM-YYYY')
ON CONFLICT (cafe_id, day_key) DO UPDATE SET
    invoice_count = EXCLUDED.invoice_count,
    received_total = EXCLUDED.received_total,
    updated_at = NOW();
"#;

pub(crate) const MIGRATION: Migration = Migration {
    version: 12,
    name: "daily_invoice_summaries",
    sql: SQL,
};
