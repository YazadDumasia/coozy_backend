use std::net::IpAddr;

use config::{Config, Environment, File};
use serde::Deserialize;
use thiserror::Error;

#[derive(Clone, Deserialize)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub redis: RedisConfig,
    pub auth: AuthConfig,
    pub rate_limit: RateLimitConfig,
}

#[derive(Clone, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub max_request_body_bytes: usize,
    pub trusted_proxy_ips: Vec<IpAddr>,
}

#[derive(Clone, Deserialize)]
pub struct DatabaseConfig {
    pub url: String,
    pub max_connections: u32,
    pub min_connections: u32,
    pub acquire_timeout_seconds: u64,
    pub statement_timeout_ms: u64,
    pub idle_transaction_timeout_ms: u64,
    pub max_lifetime_seconds: u64,
    pub idle_timeout_seconds: u64,
}

#[derive(Clone, Deserialize)]
pub struct RedisConfig {
    pub url: String,
}

#[derive(Clone, Deserialize)]
pub struct AuthConfig {
    pub jwt_secret: String,
    pub jwt_issuer: String,
    pub jwt_audience: String,
    pub access_token_ttl_seconds: u64,
}

#[derive(Clone, Copy, Deserialize)]
pub struct RateLimitConfig {
    pub per_ip_per_minute: u32,
    pub per_user_per_minute: u32,
    pub login_per_minute: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            per_ip_per_minute: 600,
            per_user_per_minute: 300,
            login_per_minute: 10,
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to load .env file: {0}")]
    Dotenv(#[from] dotenvy::Error),
    #[error("failed to load application configuration: {0}")]
    Load(#[from] config::ConfigError),
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

impl AppConfig {
    pub fn load() -> Result<Self, ConfigError> {
        match dotenvy::dotenv() {
            Ok(_) => {}
            Err(dotenvy::Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(ConfigError::Dotenv(error)),
        }

        let config = Config::builder()
            .add_source(File::with_name("config/default").required(false))
            .add_source(Environment::with_prefix("COOZY").separator("__"))
            .build()?;
        let settings: Self = config.try_deserialize()?;
        settings.validate()?;
        Ok(settings)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.server.host.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "COOZY__SERVER__HOST must not be empty".to_owned(),
            ));
        }
        if self.server.max_request_body_bytes == 0 {
            return Err(ConfigError::Invalid(
                "COOZY__SERVER__MAX_REQUEST_BODY_BYTES must be greater than zero".to_owned(),
            ));
        }
        if self.database.url.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "COOZY__DATABASE__URL must be set outside the default configuration".to_owned(),
            ));
        }
        if self.database.max_connections == 0
            || self.database.min_connections > self.database.max_connections
        {
            return Err(ConfigError::Invalid(
                "database pool limits are inconsistent".to_owned(),
            ));
        }
        if self.database.acquire_timeout_seconds == 0
            || self.database.statement_timeout_ms == 0
            || self.database.idle_transaction_timeout_ms == 0
            || self.database.max_lifetime_seconds == 0
            || self.database.idle_timeout_seconds > self.database.max_lifetime_seconds
        {
            return Err(ConfigError::Invalid(
                "database timeouts and connection lifetime must be positive, with idle timeout no greater than maximum lifetime"
                    .to_owned(),
            ));
        }
        if self.redis.url.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "COOZY__REDIS__URL must not be empty".to_owned(),
            ));
        }
        if self.auth.jwt_secret.len() < 32 {
            return Err(ConfigError::Invalid(
                "COOZY__AUTH__JWT_SECRET must be at least 32 bytes".to_owned(),
            ));
        }
        if self.auth.jwt_issuer.trim().is_empty()
            || self.auth.jwt_audience.trim().is_empty()
            || self.auth.access_token_ttl_seconds == 0
            || self.auth.access_token_ttl_seconds > 900
        {
            return Err(ConfigError::Invalid(
                "JWT issuer, audience, and an access-token lifetime between 1 and 900 seconds are required"
                    .to_owned(),
            ));
        }
        if self.rate_limit.per_ip_per_minute == 0
            || self.rate_limit.per_ip_per_minute > 100_000
            || self.rate_limit.per_user_per_minute == 0
            || self.rate_limit.per_user_per_minute > 100_000
            || self.rate_limit.login_per_minute == 0
            || self.rate_limit.login_per_minute > self.rate_limit.per_ip_per_minute
        {
            return Err(ConfigError::Invalid(
                "rate limits must be positive and no greater than 100000 per minute; the login limit cannot exceed the IP limit"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use config::{Config, File};

    use super::AppConfig;

    #[test]
    fn operator_defaults_deserialize_and_validate_with_secrets_supplied() {
        let source = Config::builder()
            .add_source(File::with_name("config/default"))
            .build()
            .expect("default configuration should load");
        let mut settings: AppConfig = source
            .try_deserialize()
            .expect("default settings should deserialize");
        assert_eq!(settings.database.max_connections, 20);
        assert_eq!(settings.database.statement_timeout_ms, 30_000);
        assert_eq!(settings.rate_limit.per_ip_per_minute, 600);
        assert!(settings.server.trusted_proxy_ips.is_empty());

        settings.database.url = "postgres://localhost/coozy".to_owned();
        settings.auth.jwt_secret = "a-secure-test-secret-with-at-least-32-bytes".to_owned();
        assert!(settings.validate().is_ok());

        settings.rate_limit.login_per_minute = settings.rate_limit.per_ip_per_minute + 1;
        assert!(settings.validate().is_err());
    }
}
