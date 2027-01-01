use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, PgPool, Row};
use thiserror::Error;

use super::MIGRATIONS;

#[derive(Clone, Copy)]
pub(crate) struct Migration {
    pub version: i64,
    pub min_compatible_version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SchemaCompatibility {
    UpToDate,
    NeedsMigration,
    CompatibleAhead,
}

pub const CURRENT_SCHEMA_VERSION: i64 = 1;
const ADVISORY_LOCK_KEY: i64 = 0x434f_4f5a_594d_4947;

#[derive(Debug, Error)]
pub enum MigrationError {
    #[error("database operation failed during migration: {0}")]
    Database(#[from] sqlx::Error),
    #[error("migration version {version} checksum does not match the recorded migration")]
    ChecksumMismatch { version: i64 },
    #[error("migration registry contains duplicate, unordered, or invalid compatibility versions")]
    InvalidRegistry,
    #[error(
        "database schema version {applied} (requires binary >= {required_min}) is newer than this binary supports ({current})"
    )]
    SchemaTooNew {
        applied: i64,
        required_min: i64,
        current: i64,
    },
    #[error("failed to release the PostgreSQL migration advisory lock")]
    LockLost,
}

pub async fn run_migrations(pool: &PgPool) -> Result<(), MigrationError> {
    validate_registry()?;
    let mut connection = pool.acquire().await?;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(ADVISORY_LOCK_KEY)
        .fetch_one(&mut *connection)
        .await?;

    let result = run_locked(&mut connection).await;
    let unlock_result = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(ADVISORY_LOCK_KEY)
        .fetch_one(&mut *connection)
        .await;

    match (result, unlock_result) {
        (Err(error), _) => Err(error),
        (Ok(()), Err(error)) => Err(MigrationError::Database(error)),
        (Ok(()), Ok(true)) => Ok(()),
        (Ok(()), Ok(false)) => Err(MigrationError::LockLost),
    }
}

async fn run_locked(connection: &mut PgConnection) -> Result<(), MigrationError> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS schema_migrations (
            version BIGINT PRIMARY KEY,
            name TEXT NOT NULL,
            checksum CHAR(64) NOT NULL,
            min_compatible_version BIGINT NOT NULL DEFAULT 1,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        );
        ALTER TABLE schema_migrations
            ADD COLUMN IF NOT EXISTS min_compatible_version BIGINT;
        UPDATE schema_migrations
            SET min_compatible_version = version
            WHERE min_compatible_version IS NULL;
        ALTER TABLE schema_migrations
            ALTER COLUMN min_compatible_version SET NOT NULL;
        "#,
    )
    .execute(&mut *connection)
    .await?;

    let state_row = sqlx::query(
        "SELECT MAX(version) AS max_version, \
                COALESCE(MAX(min_compatible_version), 1) AS required_min_version \
         FROM schema_migrations",
    )
    .fetch_one(&mut *connection)
    .await?;
    let applied_version = state_row
        .try_get::<Option<i64>, _>("max_version")?
        .unwrap_or_default();
    let required_min_version = state_row.try_get::<i64, _>("required_min_version")?;
    let compatibility = evaluate_schema_compatibility(
        applied_version,
        required_min_version,
        CURRENT_SCHEMA_VERSION,
    )?;
    if compatibility == SchemaCompatibility::CompatibleAhead {
        tracing::warn!(
            applied_version,
            required_min_version,
            current_schema_version = CURRENT_SCHEMA_VERSION,
            "database schema is ahead within the backward-compatible expand window; skipping forward migrations"
        );
    }

    for migration in MIGRATIONS {
        let checksum = checksum(migration.sql);
        let applied = sqlx::query("SELECT checksum FROM schema_migrations WHERE version = $1")
            .bind(migration.version)
            .fetch_optional(&mut *connection)
            .await?;

        if let Some(record) = applied {
            let recorded_checksum: String = record.try_get("checksum")?;
            if recorded_checksum.trim() != checksum {
                return Err(MigrationError::ChecksumMismatch {
                    version: migration.version,
                });
            }
            continue;
        }

        let mut transaction = connection.begin().await?;
        sqlx::raw_sql(migration.sql)
            .execute(&mut *transaction)
            .await?;
        sqlx::query(
            "INSERT INTO schema_migrations \
                (version, name, checksum, min_compatible_version) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(migration.version)
        .bind(migration.name)
        .bind(checksum)
        .bind(migration.min_compatible_version)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        tracing::info!(
            migration.version,
            migration.min_compatible_version,
            migration.name,
            "database migration applied"
        );
    }

    Ok(())
}

pub(crate) fn evaluate_schema_compatibility(
    applied_version: i64,
    required_min_version: i64,
    binary_version: i64,
) -> Result<SchemaCompatibility, MigrationError> {
    if applied_version > binary_version {
        if binary_version < required_min_version {
            return Err(MigrationError::SchemaTooNew {
                applied: applied_version,
                required_min: required_min_version,
                current: binary_version,
            });
        }
        return Ok(SchemaCompatibility::CompatibleAhead);
    }
    if applied_version < binary_version {
        return Ok(SchemaCompatibility::NeedsMigration);
    }
    Ok(SchemaCompatibility::UpToDate)
}

pub fn check_schema_readiness(
    max_version: Option<i64>,
    required_min_version: Option<i64>,
    binary_version: i64,
) -> bool {
    let Some(max_version) = max_version else {
        return false;
    };
    let required_min = required_min_version.unwrap_or(1);
    max_version >= binary_version && binary_version >= required_min
}

fn checksum(sql: &str) -> String {
    let digest = Sha256::digest(sql.as_bytes());
    format!("{digest:x}")
}

fn validate_registry() -> Result<(), MigrationError> {
    validate_migration_list(MIGRATIONS)
}

pub(crate) fn validate_migration_list(migrations: &[Migration]) -> Result<(), MigrationError> {
    if migrations.is_empty()
        || migrations.iter().any(|migration| {
            migration.version <= 0
                || migration.min_compatible_version < 1
                || migration.min_compatible_version > migration.version
        })
        || migrations.windows(2).any(|pair| {
            pair[0].version >= pair[1].version
                || pair[0].min_compatible_version > pair[1].min_compatible_version
        })
    {
        return Err(MigrationError::InvalidRegistry);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn audit_expand_migration_sql(migration: &Migration) -> Result<(), String> {
    if migration.version <= 1 || migration.min_compatible_version >= migration.version {
        return Ok(());
    }
    let normalized = migration
        .sql
        .lines()
        .map(|line| line.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase();
    for forbidden in [
        "DROP TABLE",
        "DROP COLUMN",
        "RENAME COLUMN",
        "RENAME TO",
        "TRUNCATE ",
        "SET NOT NULL",
        "DROP CONSTRAINT",
    ] {
        if normalized.contains(forbidden) {
            return Err(format!(
                "expand migration v{} ({}) contains rollback-breaking DDL '{}'; bump min_compatible_version to {} in a later contract release instead",
                migration.version, migration.name, forbidden, migration.version
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        Migration, SchemaCompatibility, audit_expand_migration_sql, check_schema_readiness,
        checksum, evaluate_schema_compatibility, validate_migration_list, validate_registry,
    };

    #[test]
    fn migration_registry_is_ordered_and_unique() {
        assert!(validate_registry().is_ok());
    }

    #[test]
    fn migration_checksum_is_stable() {
        assert_eq!(
            checksum("CREATE TABLE example (id INT)"),
            checksum("CREATE TABLE example (id INT)")
        );
        assert_ne!(
            checksum("CREATE TABLE example (id INT)"),
            checksum("CREATE TABLE example (id BIGINT)")
        );
    }

    #[test]
    fn schema_compatibility_allows_expand_rollback_and_blocks_contract_rollback() {
        assert_eq!(
            evaluate_schema_compatibility(1, 1, 1).unwrap(),
            SchemaCompatibility::UpToDate
        );
        assert_eq!(
            evaluate_schema_compatibility(1, 1, 2).unwrap(),
            SchemaCompatibility::NeedsMigration
        );
        // Binary v1 rolling back or overlapping while DB is at expand migration v2 (min_compatible=1)
        assert_eq!(
            evaluate_schema_compatibility(2, 1, 1).unwrap(),
            SchemaCompatibility::CompatibleAhead
        );
        // Binary v1 blocked once DB reaches contract migration v3 (min_compatible=2)
        assert!(evaluate_schema_compatibility(3, 2, 1).is_err());
    }

    #[test]
    fn readiness_requires_binary_version_within_compatible_window() {
        assert!(!check_schema_readiness(None, None, 1));
        assert!(check_schema_readiness(Some(1), Some(1), 1));
        assert!(check_schema_readiness(Some(2), Some(1), 1));
        assert!(!check_schema_readiness(Some(1), Some(1), 2));
        assert!(!check_schema_readiness(Some(3), Some(2), 1));
    }

    #[test]
    fn migration_registry_validates_compatibility_bounds_and_expand_safety() {
        let valid_expand = [
            Migration {
                version: 1,
                min_compatible_version: 1,
                name: "init",
                sql: "CREATE TABLE items (id BIGINT);",
            },
            Migration {
                version: 2,
                min_compatible_version: 1,
                name: "expand_notes",
                sql: "ALTER TABLE items ADD COLUMN IF NOT EXISTS notes TEXT;",
            },
        ];
        assert!(validate_migration_list(&valid_expand).is_ok());
        assert!(audit_expand_migration_sql(&valid_expand[1]).is_ok());

        let invalid_bounds = [Migration {
            version: 1,
            min_compatible_version: 2,
            name: "bad",
            sql: "SELECT 1;",
        }];
        assert!(validate_migration_list(&invalid_bounds).is_err());

        let unsafe_expand = Migration {
            version: 2,
            min_compatible_version: 1,
            name: "unsafe_drop",
            sql: "ALTER TABLE items DROP COLUMN old_col;",
        };
        assert!(audit_expand_migration_sql(&unsafe_expand).is_err());

        let explicit_contract = Migration {
            version: 3,
            min_compatible_version: 3,
            name: "contract_drop",
            sql: "ALTER TABLE items DROP COLUMN old_col;",
        };
        assert!(audit_expand_migration_sql(&explicit_contract).is_ok());
    }
}
