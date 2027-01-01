use std::{env, error::Error};

use coozy_backend::database::{run_migrations, seed_initial_data};
use sqlx::{Connection, PgConnection, postgres::PgPoolOptions};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL pointing to an isolated PostgreSQL test database"]
async fn clean_schema_initializes_and_reruns_without_duplicate_migrations()
-> Result<(), Box<dyn Error + Send + Sync>> {
    let database_url = env::var("TEST_DATABASE_URL")?;
    let schema = format!("coozy_test_{}", Uuid::new_v4().simple());
    let mut admin_connection = PgConnection::connect(&database_url).await?;
    sqlx::query(&format!("CREATE SCHEMA \"{schema}\""))
        .execute(&mut admin_connection)
        .await?;
    admin_connection.close().await?;

    let search_path = schema.clone();
    let pool_result = PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |connection, _| {
            let search_path = search_path.clone();
            Box::pin(async move {
                sqlx::query("SELECT set_config('search_path', $1, false)")
                    .bind(search_path)
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&database_url)
        .await;

    let test_result = match pool_result {
        Ok(pool) => {
            let result = async {
                run_migrations(&pool).await?;
                seed_initial_data(&pool).await?;
                run_migrations(&pool).await?;

                let table_count = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM information_schema.tables \
                     WHERE table_schema = $1 AND table_type = 'BASE TABLE'",
                )
                .bind(&schema)
                .fetch_one(&pool)
                .await?;
                let role_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM roles")
                    .fetch_one(&pool)
                    .await?;
                let migration_count =
                    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM schema_migrations")
                        .fetch_one(&pool)
                        .await?;
                let staff_management_grants = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM role_permissions rp \
                     JOIN roles r ON r.id = rp.role_id \
                     JOIN permissions p ON p.id = rp.permission_id \
                     WHERE r.name = 'staff' AND p.name = 'staff:manage'",
                )
                .fetch_one(&pool)
                .await?;
                let user_management_grants = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM role_permissions rp \
                     JOIN roles r ON r.id = rp.role_id \
                     JOIN permissions p ON p.id = rp.permission_id \
                     WHERE r.name IN ('superuser', 'admin', 'owner', 'manager') \
                       AND p.name = 'users:manage'",
                )
                .fetch_one(&pool)
                .await?;
                let direct_permission_column_count = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM information_schema.columns \
                     WHERE table_schema = $1 AND table_name = 'user_permissions' \
                       AND column_name IN \
                           ('user_id', 'permission_id', 'granted_by_user_id', 'created_at')",
                )
                .bind(&schema)
                .fetch_one(&pool)
                .await?;
                let direct_permission_foreign_key_count = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM information_schema.table_constraints \
                     WHERE table_schema = $1 AND table_name = 'user_permissions' \
                       AND constraint_type = 'FOREIGN KEY'",
                )
                .bind(&schema)
                .fetch_one(&pool)
                .await?;
                let sync_receipt_column_count = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM information_schema.columns \
                     WHERE table_schema = $1 AND table_name = 'sync_queue' \
                       AND column_name IN \
                           ('source_device_id', 'source_batch_id', \
                            'source_chunk_index', 'source_mutation_id')",
                )
                .bind(&schema)
                .fetch_one(&pool)
                .await?;

                assert_eq!(
                    table_count, 73,
                    "expected 72 domain/support tables plus migration history"
                );
                assert_eq!(role_count, 8, "all specified role variants must be seeded");
                assert_eq!(
                    migration_count, 1,
                    "rerunning must not apply the migration twice"
                );
                assert_eq!(
                    sync_receipt_column_count, 4,
                    "sync mutation acknowledgements must retain batch and device identity"
                );
                assert_eq!(
                    staff_management_grants, 0,
                    "the general staff role must not manage staff accounts"
                );
                assert_eq!(
                    user_management_grants, 4,
                    "user administration must be granted only to privileged roles"
                );
                assert_eq!(
                    direct_permission_column_count, 4,
                    "direct user permissions must store assignment and grant metadata"
                );
                assert_eq!(
                    direct_permission_foreign_key_count, 3,
                    "direct user permissions must reference users and permission definitions"
                );
                let notification_permission_grants = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM role_permissions rp \
                     JOIN roles r ON r.id = rp.role_id \
                     JOIN permissions p ON p.id = rp.permission_id \
                     WHERE r.name IN ('waiter', 'cashier', 'chef') \
                       AND p.name = 'notifications:read'",
                )
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    notification_permission_grants, 3,
                    "front-of-house, cashier, and kitchen roles must read their inbox"
                );
                let expected_index_count = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM pg_indexes \
                     WHERE schemaname = $1 AND indexname IN (\
                         'idx_menu_items_cafe_name_prefix', \
                         'idx_customers_cafe_phone_prefix', \
                         'idx_orders_cafe_created_live', \
                         'idx_api_failure_logs_occurred', \
                         'idx_notifications_inbox', \
                         'idx_notifications_unread', \
                         'idx_user_logins_cafe_created', \
                         'idx_user_logins_cafe_first_name_prefix', \
                         'idx_user_logins_cafe_last_name_prefix', \
                         'idx_user_logins_cafe_username_prefix', \
                         'idx_user_logins_cafe_email_prefix', \
                         'idx_user_logins_cafe_phone_prefix', \
                         'idx_user_logins_cafe_iso_code_prefix', \
                         'idx_auth_sessions_user_created', \
                         'idx_user_permissions_permission_user', \
                         'idx_sync_queue_device_mutation', \
                         'idx_sync_queue_batch', \
                         'idx_menu_categories_cafe_name_trgm', \
                         'idx_menu_items_cafe_name_trgm', \
                         'idx_menu_items_cafe_search_tsv', \
                         'idx_customers_cafe_name_trgm', \
                         'idx_customers_cafe_phone_trgm', \
                         'idx_customers_cafe_email_trgm', \
                         'idx_user_logins_cafe_search_trgm', \
                         'idx_void_refund_logs_cafe_search_trgm', \
                         'idx_void_refund_logs_cafe_search_tsv'\
                     )",
                )
                .bind(&schema)
                .fetch_one(&pool)
                .await?;
                assert_eq!(
                    expected_index_count, 26,
                    "expected optimized service indexes"
                );
                let permission_count = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM permissions \
                     WHERE name IN ('activity:read', 'activity:delete', 'reservations:write', \
                                    'sold_out:write', 'expenditure:write', 'ai:use')",
                )
                .fetch_one(&pool)
                .await?;
                assert_eq!(permission_count, 6, "expected 6 Drift v3 RBAC permissions");
                let variation_qty_type = sqlx::query_scalar::<_, String>(
                    "SELECT data_type FROM information_schema.columns \
                     WHERE table_schema = $1 AND table_name = 'menu_item_variations' \
                       AND column_name = 'quantity'",
                )
                .bind(&schema)
                .fetch_one(&pool)
                .await?;
                assert_eq!(variation_qty_type, "character varying");
                let variation_name_nullable = sqlx::query_scalar::<_, String>(
                    "SELECT is_nullable FROM information_schema.columns \
                     WHERE table_schema = $1 AND table_name = 'menu_item_variations' \
                       AND column_name = 'name'",
                )
                .bind(&schema)
                .fetch_one(&pool)
                .await?;
                assert_eq!(variation_name_nullable, "YES");
                Ok::<(), Box<dyn Error + Send + Sync>>(())
            }
            .await;
            pool.close().await;
            result
        }
        Err(error) => Err(Box::new(error) as Box<dyn Error + Send + Sync>),
    };

    let mut cleanup_connection = PgConnection::connect(&database_url).await?;
    let cleanup_result = sqlx::query(&format!("DROP SCHEMA \"{schema}\" CASCADE"))
        .execute(&mut cleanup_connection)
        .await;
    cleanup_connection.close().await?;
    cleanup_result?;
    test_result
}
