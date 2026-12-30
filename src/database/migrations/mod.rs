mod runner;
mod v001_initial_schema;
mod v002_read_indexes;
mod v003_api_failure_logs;
mod v004_rbac_least_privilege;
mod v005_notifications;
mod v006_user_management_indexes;
mod v007_user_management_permission;
mod v008_user_permissions;
mod v009_sync_mutation_receipts;
mod v010_sync_financial_operations;
mod v011_analytics_and_sync_indexes;
mod v012_daily_invoice_summaries;
mod v013_smart_search_indexes;
mod v014_platform_completeness;
mod v015_user_activity_logs;

pub(crate) use runner::Migration;
pub use runner::{CURRENT_SCHEMA_VERSION, run_migrations};
pub(crate) use v001_initial_schema::MIGRATION;
pub(crate) use v002_read_indexes::MIGRATION as READ_INDEXES_MIGRATION;
pub(crate) use v003_api_failure_logs::MIGRATION as API_FAILURE_LOGS_MIGRATION;
pub(crate) use v004_rbac_least_privilege::MIGRATION as RBAC_LEAST_PRIVILEGE_MIGRATION;
pub(crate) use v005_notifications::MIGRATION as NOTIFICATIONS_MIGRATION;
pub(crate) use v006_user_management_indexes::MIGRATION as USER_MANAGEMENT_INDEXES_MIGRATION;
pub(crate) use v007_user_management_permission::MIGRATION as USER_MANAGEMENT_PERMISSION_MIGRATION;
pub(crate) use v008_user_permissions::MIGRATION as USER_PERMISSIONS_MIGRATION;
pub(crate) use v009_sync_mutation_receipts::MIGRATION as SYNC_MUTATION_RECEIPTS_MIGRATION;
pub(crate) use v010_sync_financial_operations::MIGRATION as SYNC_FINANCIAL_OPERATIONS_MIGRATION;
pub(crate) use v011_analytics_and_sync_indexes::MIGRATION as ANALYTICS_AND_SYNC_INDEXES_MIGRATION;
pub(crate) use v012_daily_invoice_summaries::MIGRATION as DAILY_INVOICE_SUMMARIES_MIGRATION;
pub(crate) use v013_smart_search_indexes::MIGRATION as SMART_SEARCH_INDEXES_MIGRATION;
pub(crate) use v014_platform_completeness::MIGRATION as PLATFORM_COMPLETENESS_MIGRATION;
pub(crate) use v015_user_activity_logs::MIGRATION as USER_ACTIVITY_LOGS_MIGRATION;

pub(crate) const MIGRATIONS: &[Migration] = &[
    MIGRATION,
    READ_INDEXES_MIGRATION,
    API_FAILURE_LOGS_MIGRATION,
    RBAC_LEAST_PRIVILEGE_MIGRATION,
    NOTIFICATIONS_MIGRATION,
    USER_MANAGEMENT_INDEXES_MIGRATION,
    USER_MANAGEMENT_PERMISSION_MIGRATION,
    USER_PERMISSIONS_MIGRATION,
    SYNC_MUTATION_RECEIPTS_MIGRATION,
    SYNC_FINANCIAL_OPERATIONS_MIGRATION,
    ANALYTICS_AND_SYNC_INDEXES_MIGRATION,
    DAILY_INVOICE_SUMMARIES_MIGRATION,
    SMART_SEARCH_INDEXES_MIGRATION,
    PLATFORM_COMPLETENESS_MIGRATION,
    USER_ACTIVITY_LOGS_MIGRATION,
];

#[cfg(test)]
mod schema_sql_audit_tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::MIGRATIONS;

    fn parse_schema_tables() -> BTreeMap<String, BTreeSet<String>> {
        let mut tables: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for migration in MIGRATIONS {
            let mut in_create_table: Option<String> = None;
            let mut alter_table: Option<String> = None;
            for raw_line in migration.sql.lines() {
                let line = raw_line.split("--").next().unwrap_or("").trim();
                if line.is_empty() {
                    continue;
                }
                let upper = line.to_uppercase();
                if let Some(rest) = upper.strip_prefix("CREATE TABLE ") {
                    let rest = rest.strip_prefix("IF NOT EXISTS ").unwrap_or(rest).trim();
                    let tbl = rest
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .next()
                        .unwrap_or("")
                        .to_lowercase();
                    if !tbl.is_empty() {
                        tables.entry(tbl.clone()).or_default();
                        if line.contains('(') && !line.trim_end().ends_with(");") {
                            in_create_table = Some(tbl);
                        }
                    }
                    continue;
                }
                if let Some(ref tbl) = in_create_table {
                    if line.starts_with(')') {
                        in_create_table = None;
                        continue;
                    }
                    let first_word = line
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .next()
                        .unwrap_or("")
                        .to_uppercase();
                    if matches!(
                        first_word.as_str(),
                        "CONSTRAINT" | "PRIMARY" | "UNIQUE" | "FOREIGN" | "CHECK" | "EXCLUDE" | ""
                    ) {
                        continue;
                    }
                    let col = first_word.to_lowercase();
                    tables.entry(tbl.clone()).or_default().insert(col);
                    continue;
                }
                if let Some(rest) = upper.strip_prefix("ALTER TABLE ") {
                    let tbl = rest
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .next()
                        .unwrap_or("")
                        .to_lowercase();
                    if !tbl.is_empty() {
                        alter_table = Some(tbl);
                    }
                }
                if let Some(ref tbl) = alter_table {
                    let mut search = upper.as_str();
                    while let Some(pos) = search.find("ADD COLUMN ") {
                        let after = &search[pos + "ADD COLUMN ".len()..];
                        let after = after.strip_prefix("IF NOT EXISTS ").unwrap_or(after).trim();
                        let col = after
                            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .next()
                            .unwrap_or("")
                            .to_lowercase();
                        if !col.is_empty() {
                            tables.entry(tbl.clone()).or_default().insert(col);
                        }
                        search = after;
                    }
                    if line.ends_with(';') {
                        alter_table = None;
                    }
                }
            }
        }
        tables
    }

    #[test]
    fn critical_handler_sql_queries_match_migration_schema() {
        let schema = parse_schema_tables();
        assert!(schema["stock_thresholds"].contains("min_threshold"));
        assert!(!schema["stock_thresholds"].contains("reorder_level"));
        assert!(schema["payment_modes"].contains("payment_method_name"));
        assert!(!schema["payment_modes"].contains("name"));

        let inventory_rs = include_str!("../../http/inventory.rs");
        assert!(
            !inventory_rs.contains("t.reorder_level"),
            "inventory.rs still references nonexistent stock_thresholds.reorder_level"
        );

        let analytics_rs = include_str!("../../http/reports/analytics.rs");
        assert!(
            !analytics_rs.contains("pm.name"),
            "analytics.rs still references nonexistent payment_modes.name"
        );

        let drill_down_rs = include_str!("../../http/reports/drill_down.rs");
        assert!(
            !drill_down_rs.contains("pm.name"),
            "drill_down.rs still references nonexistent payment_modes.name"
        );

        let sync_rs = include_str!("../../http/sync.rs");
        for (table, forbidden_cols) in [
            ("table_info", &["position", "status"][..]),
            ("menu_items", &["is_active"][..]),
            ("menu_item_variations", &["is_active"][..]),
            ("customers", &["notes"][..]),
            (
                "inventory",
                &[
                    "item_name",
                    "supplier_name",
                    "min_threshold",
                    "purchase_price",
                ][..],
            ),
            ("orders", &["order_number", "order_status", "notes"][..]),
            ("order_items", &["variation_id", "unit_price", "notes"][..]),
            ("invoices", &["amount_paid", "payment_status", "status"][..]),
            (
                "invoice_items",
                &["ii.hash_id", "unit_price", "ii.updated_at"][..],
            ),
            ("payment_methods", &["payment_methods WHERE"][..]),
            ("walk_in_waitlist", &["party_name"][..]),
        ] {
            for col in forbidden_cols {
                assert!(!schema[table].contains(*col));
            }
        }
        assert!(
            !sync_rs.contains("SELECT id, hash_id, table_label, capacity, status, position"),
            "sync.rs snapshot still queries invalid table_info columns"
        );
        assert!(
            !sync_rs.contains("SELECT id, hash_id, item_name, unit, quantity, min_threshold"),
            "sync.rs snapshot still queries invalid inventory columns"
        );
        assert!(
            !sync_rs.contains("SELECT id, hash_id, party_name, party_size, phone"),
            "sync.rs snapshot still queries invalid walk_in_waitlist columns"
        );
        assert!(
            !sync_rs.contains("WHERE cafe_id = $1") || sync_rs.contains("JOIN combos c ON c.id"),
            "combo_items must scope tenant via parent combos table"
        );

        let pos_config_rs = include_str!("../../http/pos_config.rs");
        assert!(
            !pos_config_rs.contains("entity_hash_id"),
            "pos_config.rs must use sync_tombstones.record_hash_id"
        );
        let api_keys_rs = include_str!("../../http/api_keys.rs");
        assert!(
            !api_keys_rs.contains("mi.item_type") && !api_keys_rs.contains("mi.is_enabled"),
            "api_keys.rs must match menu_items migration columns"
        );
        assert!(schema["sync_tombstones"].contains("record_hash_id"));
        assert!(schema["sync_cursors"].contains("last_synced_id"));
        assert!(schema["pos_shifts"].contains("expected_cash"));
        assert!(schema["cash_drawer_movements"].contains("movement_type"));
        assert!(schema["user_mfa"].contains("recovery_codes_hashes"));
        assert!(schema["password_reset_tokens"].contains("token_hash"));
        assert!(schema["webhooks"].contains("signing_secret"));
        assert!(schema["webhook_deliveries"].contains("outbox_event_id"));
    }
}
