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
];
