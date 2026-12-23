use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, PgPool, Row};
use thiserror::Error;

use super::MIGRATIONS;

#[derive(Clone, Copy)]
pub(crate) struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

pub const CURRENT_SCHEMA_VERSION: i64 = 10;
const ADVISORY_LOCK_KEY: i64 = 0x434f_4f5a_594d_4947;

#[derive(Debug, Error)]
pub enum MigrationError {
    #[error("database operation failed during migration: {0}")]
    Database(#[from] sqlx::Error),
    #[error("migration version {version} checksum does not match the recorded migration")]
    ChecksumMismatch { version: i64 },
    #[error("migration registry contains duplicate or unordered versions")]
    InvalidRegistry,
    #[error("database schema version {applied} is newer than this binary supports ({current})")]
    SchemaTooNew { applied: i64, current: i64 },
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
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )
        "#,
    )
    .execute(&mut *connection)
    .await?;

    let applied_version =
        sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(version) FROM schema_migrations")
            .fetch_one(&mut *connection)
            .await?
            .unwrap_or_default();
    if applied_version > CURRENT_SCHEMA_VERSION {
        return Err(MigrationError::SchemaTooNew {
            applied: applied_version,
            current: CURRENT_SCHEMA_VERSION,
        });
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
        sqlx::query("INSERT INTO schema_migrations (version, name, checksum) VALUES ($1, $2, $3)")
            .bind(migration.version)
            .bind(migration.name)
            .bind(checksum)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        tracing::info!(
            migration.version,
            migration.name,
            "database migration applied"
        );
    }

    Ok(())
}

fn checksum(sql: &str) -> String {
    let digest = Sha256::digest(sql.as_bytes());
    format!("{digest:x}")
}

fn validate_registry() -> Result<(), MigrationError> {
    if MIGRATIONS.is_empty()
        || MIGRATIONS.iter().any(|migration| migration.version <= 0)
        || MIGRATIONS
            .windows(2)
            .any(|pair| pair[0].version >= pair[1].version)
    {
        return Err(MigrationError::InvalidRegistry);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{checksum, validate_registry};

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
}
