use std::{error::Error, net::SocketAddr};

use axum::serve;
use redis::Client as RedisClient;
use sqlx::PgPool;
use tokio::net::TcpListener;

use crate::{
    config::{AppConfig, AuthConfig, BootstrapConfig},
    database,
    http::{AppState, router},
    security::{PasswordService, TokenService},
};

const BOOTSTRAP_ADVISORY_LOCK_KEY: i64 = 0x434f_4f5a_5942_4f4f;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliCommand {
    Serve,
    Migrate,
    Worker,
    BootstrapAdmin,
}

pub fn parse_cli_command(arguments: &[String]) -> Result<CliCommand, String> {
    match arguments.get(1).map(String::as_str) {
        None | Some("serve") => Ok(CliCommand::Serve),
        Some("migrate") => Ok(CliCommand::Migrate),
        Some("worker") => Ok(CliCommand::Worker),
        Some("bootstrap-admin") => Ok(CliCommand::BootstrapAdmin),
        Some(arg) if arg.starts_with('-') => Ok(CliCommand::Serve),
        Some(other) => Err(format!(
            "unknown subcommand '{other}'; expected one of: serve, migrate, worker, bootstrap-admin"
        )),
    }
}

async fn ensure_database_prepared(
    pool: &PgPool,
    config: &AppConfig,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    if config.database.auto_migrate {
        database::run_migrations(pool).await?;
        database::seed_initial_data(pool).await?;
        if config.bootstrap.enabled {
            let created =
                provision_initial_admin(pool, &config.bootstrap, &config.auth, false).await?;
            if created {
                tracing::info!(
                    cafe = %config.bootstrap.cafe_name.trim(),
                    username = %config.bootstrap.username.trim(),
                    email = %config.bootstrap.email.trim().to_ascii_lowercase(),
                    "default administrator account provisioned"
                );
            }
        }
    } else {
        let row = sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
            "SELECT MAX(version), COALESCE(MAX(min_compatible_version), 1) FROM schema_migrations",
        )
        .fetch_one(pool)
        .await?;
        if !database::check_schema_readiness(row.0, row.1, database::CURRENT_SCHEMA_VERSION) {
            return Err(format!(
                "database schema is not compatible with binary schema version {}; run `coozy_backend migrate` before starting instances",
                database::CURRENT_SCHEMA_VERSION
            )
            .into());
        }
    }
    Ok(())
}

pub async fn migrate(config: AppConfig) -> Result<(), Box<dyn Error + Send + Sync>> {
    let pool: PgPool = database::connect(&config.database).await?;
    database::run_migrations(&pool).await?;
    database::seed_initial_data(&pool).await?;
    if config.bootstrap.enabled {
        let created =
            provision_initial_admin(&pool, &config.bootstrap, &config.auth, false).await?;
        if created {
            tracing::info!(
                cafe = %config.bootstrap.cafe_name.trim(),
                username = %config.bootstrap.username.trim(),
                email = %config.bootstrap.email.trim().to_ascii_lowercase(),
                "default administrator account provisioned"
            );
        }
    }
    pool.close().await;
    tracing::info!(
        schema_version = database::CURRENT_SCHEMA_VERSION,
        "database migration and seed step completed"
    );
    Ok(())
}

pub async fn run_workers(config: AppConfig) -> Result<(), Box<dyn Error + Send + Sync>> {
    let pool: PgPool = database::connect(&config.database).await?;
    ensure_database_prepared(&pool, &config).await?;
    let redis = RedisClient::open(config.redis.url.as_str())?;
    let tokens = TokenService::new(
        config.auth.jwt_secret.as_bytes(),
        config.auth.jwt_issuer.clone(),
        config.auth.jwt_audience.clone(),
        config.auth.access_token_ttl_seconds,
    )?;
    let passwords = PasswordService::new(
        config.auth.argon2_memory_kib,
        config.auth.argon2_iterations,
        config.auth.max_concurrent_password_hashes,
    )?;
    crate::http::cache::configure_contract_version(
        &config
            .server
            .effective_cache_contract_version(database::CURRENT_SCHEMA_VERSION),
    );
    let app_state = AppState::from_config(pool.clone(), redis, tokens, passwords, &config);
    app_state.initialize_rate_limiter().await?;

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let worker_handle = crate::http::workers::spawn_background_workers(app_state, shutdown_rx);
    tracing::info!("background worker runner started");
    shutdown_signal().await;
    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(config.server.shutdown_grace_seconds.max(1)),
        worker_handle,
    )
    .await;
    pool.close().await;
    Ok(())
}

pub async fn run(config: AppConfig) -> Result<(), Box<dyn Error + Send + Sync>> {
    let pool: PgPool = database::connect(&config.database).await?;
    ensure_database_prepared(&pool, &config).await?;
    crate::http::cache::configure_contract_version(
        &config
            .server
            .effective_cache_contract_version(database::CURRENT_SCHEMA_VERSION),
    );
    let redis = RedisClient::open(config.redis.url.as_str())?;
    let tokens = TokenService::new(
        config.auth.jwt_secret.as_bytes(),
        config.auth.jwt_issuer.clone(),
        config.auth.jwt_audience.clone(),
        config.auth.access_token_ttl_seconds,
    )?;
    let passwords = PasswordService::new(
        config.auth.argon2_memory_kib,
        config.auth.argon2_iterations,
        config.auth.max_concurrent_password_hashes,
    )?;

    let app_state = AppState::from_config(pool.clone(), redis, tokens, passwords, &config);
    app_state.initialize_rate_limiter().await?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let worker_handle = if config.server.enable_background_workers {
        Some(crate::http::workers::spawn_background_workers(
            app_state.clone(),
            shutdown_rx,
        ))
    } else {
        tracing::info!("background workers disabled on this HTTP instance");
        None
    };
    let app = router(app_state.clone(), config.server.max_request_body_bytes);

    let address: SocketAddr = format!("{}:{}", config.server.host, config.server.port).parse()?;
    let listener = TcpListener::bind(address).await?;
    tracing::info!(
        %address,
        version = app_state.app_version(),
        schema_version = database::CURRENT_SCHEMA_VERSION,
        "HTTP server listening"
    );

    let drain_delay = std::time::Duration::from_secs(config.server.shutdown_drain_delay_seconds);
    let grace_timeout = std::time::Duration::from_secs(config.server.shutdown_grace_seconds.max(1));
    let (drain_done_tx, drain_done_rx) = tokio::sync::oneshot::channel::<()>();
    let drain_state = app_state.clone();
    let serve_fut = serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        run_shutdown_drain(&drain_state, drain_delay, shutdown_signal()).await;
        let _ = drain_done_tx.send(());
    })
    .into_future();
    tokio::pin!(serve_fut);

    let serve_result = tokio::select! {
        result = &mut serve_fut => result,
        _ = async {
            let _ = drain_done_rx.await;
            tokio::time::sleep(grace_timeout).await;
        } => {
            tracing::warn!(
                grace_seconds = grace_timeout.as_secs(),
                "HTTP graceful shutdown timed out; forcing worker and pool cleanup"
            );
            Ok(())
        }
    };
    let _ = shutdown_tx.send(true);
    if let Some(handle) = worker_handle {
        let _ = tokio::time::timeout(grace_timeout, handle).await;
    }
    pool.close().await;
    serve_result?;
    Ok(())
}

pub(crate) async fn run_shutdown_drain<F>(
    state: &AppState,
    drain_delay: std::time::Duration,
    signal: F,
) where
    F: std::future::Future<Output = ()>,
{
    signal.await;
    state.begin_drain();
    if !drain_delay.is_zero() {
        tracing::info!(
            drain_delay_seconds = drain_delay.as_secs_f64(),
            "readiness marked unavailable; draining load balancer traffic before closing listener"
        );
        tokio::time::sleep(drain_delay).await;
    }
    state.signal_stream_shutdown();
}

pub async fn bootstrap_admin(config: AppConfig) -> Result<(), Box<dyn Error + Send + Sync>> {
    let arguments = std::env::args().collect::<Vec<_>>();
    let cafe_name = flag_value(&arguments, "--cafe-name")
        .ok_or("missing required --cafe-name")?
        .to_owned();
    let first_name = flag_value(&arguments, "--first-name")
        .ok_or("missing required --first-name")?
        .to_owned();
    let last_name = flag_value(&arguments, "--last-name")
        .ok_or("missing required --last-name")?
        .to_owned();
    let username = flag_value(&arguments, "--username")
        .ok_or("missing required --username")?
        .to_owned();
    let email = flag_value(&arguments, "--email")
        .ok_or("missing required --email")?
        .to_owned();
    if cafe_name.trim().is_empty()
        || first_name.trim().is_empty()
        || last_name.trim().is_empty()
        || username.trim().is_empty()
        || email.trim().is_empty()
    {
        return Err("bootstrap values must not be empty".into());
    }
    let password = rpassword::prompt_password("Administrator password: ")?
        .trim()
        .to_owned();
    let confirmation = rpassword::prompt_password("Confirm administrator password: ")?
        .trim()
        .to_owned();
    if password.len() < 12 {
        return Err("administrator password must contain at least 12 characters".into());
    }
    if password != confirmation {
        return Err("administrator passwords do not match".into());
    }

    let pool = database::connect(&config.database).await?;
    database::run_migrations(&pool).await?;
    database::seed_initial_data(&pool).await?;
    let spec = BootstrapConfig {
        enabled: true,
        cafe_name: cafe_name.clone(),
        first_name,
        last_name,
        username,
        email,
        password,
    };
    let created = provision_initial_admin(&pool, &spec, &config.auth, true).await?;
    pool.close().await;
    if created {
        tracing::info!(cafe = %cafe_name, "one-time administrator bootstrap completed");
    }
    Ok(())
}

async fn provision_initial_admin(
    pool: &PgPool,
    bootstrap: &BootstrapConfig,
    auth: &AuthConfig,
    fail_if_exists: bool,
) -> Result<bool, Box<dyn Error + Send + Sync>> {
    let mut transaction = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(BOOTSTRAP_ADVISORY_LOCK_KEY)
        .execute(&mut *transaction)
        .await?;

    let existing = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(*)
        FROM user_logins u
        JOIN roles r ON r.id = u.role_id
        WHERE LOWER(r.name) IN ('superuser', 'owner', 'admin')
        "#,
    )
    .fetch_one(&mut *transaction)
    .await?;
    if existing > 0 {
        transaction.rollback().await?;
        if fail_if_exists {
            return Err("an administrator already exists; bootstrap is refused".into());
        }
        return Ok(false);
    }

    let cafe_name = bootstrap.cafe_name.trim();
    let first_name = bootstrap.first_name.trim();
    let last_name = bootstrap.last_name.trim();
    let username = bootstrap.username.trim();
    let email = bootstrap.email.trim().to_ascii_lowercase();
    let password_service = PasswordService::new(
        auth.argon2_memory_kib,
        auth.argon2_iterations,
        auth.max_concurrent_password_hashes,
    )?;
    let password_hash = password_service
        .hash_password_async(bootstrap.password.clone())
        .await?;

    let cafe_id = sqlx::query_scalar::<_, i64>("INSERT INTO cafes (name) VALUES ($1) RETURNING id")
        .bind(cafe_name)
        .fetch_one(&mut *transaction)
        .await?;
    sqlx::query("INSERT INTO business_profiles (cafe_id, cafe_name) VALUES ($1, $2)")
        .bind(cafe_id)
        .bind(cafe_name)
        .execute(&mut *transaction)
        .await?;
    for default_mode in ["Cash", "Card", "UPI"] {
        sqlx::query(
            "INSERT INTO payment_modes (cafe_id, payment_method_name, is_enabled) VALUES ($1, $2, TRUE)",
        )
        .bind(cafe_id)
        .bind(default_mode)
        .execute(&mut *transaction)
        .await?;
    }
    let role_id =
        sqlx::query_scalar::<_, i64>("SELECT id FROM roles WHERE LOWER(name) = 'owner' LIMIT 1")
            .fetch_one(&mut *transaction)
            .await?;
    let user_id = sqlx::query_scalar::<_, i64>(
        r#"
        INSERT INTO user_logins
            (cafe_id, first_name, last_name, username, email, password_hash, role_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        RETURNING id
        "#,
    )
    .bind(cafe_id)
    .bind(first_name)
    .bind(last_name)
    .bind(username)
    .bind(&email)
    .bind(password_hash)
    .bind(role_id)
    .fetch_one(&mut *transaction)
    .await?;
    sqlx::query(
        r#"
        INSERT INTO user_roles (user_id, role_id)
        VALUES ($1, $2)
        ON CONFLICT DO NOTHING
        "#,
    )
    .bind(user_id)
    .bind(role_id)
    .execute(&mut *transaction)
    .await?;
    sqlx::query("INSERT INTO user_profiles (user_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(user_id)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(true)
}

fn flag_value<'a>(arguments: &'a [String], flag: &str) -> Option<&'a str> {
    arguments
        .iter()
        .position(|argument| argument == flag)
        .and_then(|index| arguments.get(index + 1))
        .map(String::as_str)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "failed to listen for Ctrl-C");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "failed to listen for SIGTERM");
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("graceful shutdown initiated");
}

#[cfg(test)]
mod tests {
    use super::{CliCommand, parse_cli_command};

    #[test]
    fn cli_subcommand_parser_routes_enterprise_modes() {
        assert_eq!(
            parse_cli_command(&["coozy_backend".to_owned()]).unwrap(),
            CliCommand::Serve
        );
        assert_eq!(
            parse_cli_command(&["coozy_backend".to_owned(), "serve".to_owned()]).unwrap(),
            CliCommand::Serve
        );
        assert_eq!(
            parse_cli_command(&["coozy_backend".to_owned(), "migrate".to_owned()]).unwrap(),
            CliCommand::Migrate
        );
        assert_eq!(
            parse_cli_command(&["coozy_backend".to_owned(), "worker".to_owned()]).unwrap(),
            CliCommand::Worker
        );
        assert_eq!(
            parse_cli_command(&["coozy_backend".to_owned(), "bootstrap-admin".to_owned()]).unwrap(),
            CliCommand::BootstrapAdmin
        );
        assert!(parse_cli_command(&["coozy_backend".to_owned(), "bogus".to_owned()]).is_err());
    }

    #[tokio::test]
    async fn shutdown_drain_flips_readiness_before_notifying_streams() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/coozy")
            .unwrap();
        let redis = redis::Client::open("redis://127.0.0.1/").unwrap();
        let tokens = crate::security::TokenService::new(
            b"development-only-test-secret-at-least-32-bytes",
            "coozy-test",
            "coozy-client-test",
            900,
        )
        .unwrap();
        let state = crate::http::AppState::new(
            pool,
            redis,
            tokens,
            crate::config::RateLimitConfig::default(),
            Vec::new(),
        );
        let mut stream_rx = state.subscribe_shutdown();
        let (sig_tx, sig_rx) = tokio::sync::oneshot::channel::<()>();

        let state_clone = state.clone();
        let drain_task = tokio::spawn(async move {
            super::run_shutdown_drain(
                &state_clone,
                std::time::Duration::from_millis(25),
                async move {
                    let _ = sig_rx.await;
                },
            )
            .await;
        });

        assert!(!state.is_draining());
        let _ = sig_tx.send(());
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        assert!(
            state.is_draining(),
            "/readyz must flip to draining immediately"
        );
        assert!(
            !*stream_rx.borrow(),
            "streams stay open during pre-stop drain window"
        );

        drain_task.await.unwrap();
        assert!(stream_rx.changed().await.is_ok());
        assert!(
            *stream_rx.borrow(),
            "streams receive shutdown after drain delay"
        );
    }
}
