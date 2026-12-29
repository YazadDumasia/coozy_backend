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

pub async fn run(config: AppConfig) -> Result<(), Box<dyn Error + Send + Sync>> {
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

    let app_state = AppState::from_config(pool, redis, tokens, passwords, &config);
    app_state.initialize_rate_limiter().await?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let worker_handle =
        crate::http::workers::spawn_background_workers(app_state.clone(), shutdown_rx);
    let app = router(app_state, config.server.max_request_body_bytes);

    let address: SocketAddr = format!("{}:{}", config.server.host, config.server.port).parse()?;
    let listener = TcpListener::bind(address).await?;
    tracing::info!(%address, "HTTP server listening");

    let serve_result = serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;
    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), worker_handle).await;
    serve_result?;
    Ok(())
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
