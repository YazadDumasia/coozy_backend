use coozy_backend::{bootstrap, config::AppConfig};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[tokio::main]
async fn main() {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("coozy_backend=info,tower_http=info")
            }),
        )
        .with(tracing_subscriber::fmt::layer().json())
        .init();

    if let Err(error) = run().await {
        tracing::error!(error = %error, "server startup or shutdown failed");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = AppConfig::load()?;
    let arguments = std::env::args().collect::<Vec<_>>();
    if arguments.get(1).map(String::as_str) == Some("bootstrap-admin") {
        bootstrap::bootstrap_admin(config).await
    } else {
        bootstrap::run(config).await
    }
}
