use coozy_backend::{bootstrap, config::AppConfig};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

fn main() {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("coozy_backend=info,tower_http=info")
            }),
        )
        .with(tracing_subscriber::fmt::layer().json())
        .init();

    let config = match AppConfig::load() {
        Ok(config) => config,
        Err(error) => {
            tracing::error!(error = %error, "failed to load application configuration");
            std::process::exit(1);
        }
    };

    let worker_threads = config.server.worker_threads.clamp(1, 64);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(error = %error, "failed to build tokio runtime");
            std::process::exit(1);
        }
    };

    if let Err(error) = runtime.block_on(run(config)) {
        tracing::error!(error = %error, "server startup or shutdown failed");
        std::process::exit(1);
    }
}

async fn run(config: AppConfig) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let arguments = std::env::args().collect::<Vec<_>>();
    if arguments.get(1).map(String::as_str) == Some("bootstrap-admin") {
        bootstrap::bootstrap_admin(config).await
    } else {
        bootstrap::run(config).await
    }
}
