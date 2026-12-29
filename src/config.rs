use std::{fmt, marker::PhantomData, net::IpAddr, str::FromStr};

use config::{Config, Environment, File};
use serde::{
    Deserialize, Deserializer,
    de::{self, SeqAccess, Visitor},
};
use thiserror::Error;
use validator::ValidateEmail;

#[derive(Clone, Deserialize)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub redis: RedisConfig,
    pub auth: AuthConfig,
    pub rate_limit: RateLimitConfig,
    #[serde(default)]
    pub search: SearchConfig,
    #[serde(default)]
    pub bootstrap: BootstrapConfig,
}

#[derive(Clone, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub max_request_body_bytes: usize,
    #[serde(deserialize_with = "deserialize_comma_list")]
    pub trusted_proxy_ips: Vec<IpAddr>,
    #[serde(default)]
    pub trust_private_proxy_ips: bool,
    pub worker_threads: usize,
    pub max_in_flight_requests: usize,
    pub request_timeout_seconds: u64,
    pub enable_docs: bool,
    #[serde(deserialize_with = "deserialize_comma_list")]
    pub cors_allowed_origins: Vec<String>,
    pub sync_snapshot_row_limit: i64,
    pub max_report_days: i64,
    pub failure_log_retention_days: u32,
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
    pub argon2_memory_kib: u32,
    pub argon2_iterations: u32,
    pub max_concurrent_password_hashes: usize,
    pub allow_legacy_ws_query_token: bool,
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

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    pub backend: String,
    pub default_limit: i64,
    pub max_limit: i64,
    pub suggestion_limit: i64,
    pub max_suggestion_limit: i64,
    pub fuzzy_min_chars: usize,
    pub max_query_tokens: usize,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            backend: "postgresql".to_owned(),
            default_limit: 100,
            max_limit: 500,
            suggestion_limit: 10,
            max_suggestion_limit: 25,
            fuzzy_min_chars: 3,
            max_query_tokens: 8,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct BootstrapConfig {
    pub enabled: bool,
    pub cafe_name: String,
    pub first_name: String,
    pub last_name: String,
    pub username: String,
    pub email: String,
    pub password: String,
}

impl Default for BootstrapConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cafe_name: "Coozy Cafe".to_owned(),
            first_name: "Cafe".to_owned(),
            last_name: "Admin".to_owned(),
            username: "admin".to_owned(),
            email: "admin@coozy.local".to_owned(),
            password: String::new(),
        }
    }
}

fn deserialize_comma_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + FromStr,
    T::Err: fmt::Display,
{
    struct CommaListVisitor<T>(PhantomData<T>);

    impl<'de, T> Visitor<'de> for CommaListVisitor<T>
    where
        T: Deserialize<'de> + FromStr,
        T::Err: fmt::Display,
    {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a sequence or comma-separated string")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            value
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(|item| T::from_str(item).map_err(de::Error::custom))
                .collect()
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(item) = seq.next_element()? {
                items.push(item);
            }
            Ok(items)
        }
    }

    deserializer.deserialize_any(CommaListVisitor(PhantomData))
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

        let profile = std::env::var("COOZY_PROFILE").ok();
        let settings = Self::load_with_profile(profile.as_deref())?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn load_with_profile(profile: Option<&str>) -> Result<Self, ConfigError> {
        Self::load_with_profile_and_env(profile, Environment::with_prefix("COOZY").separator("__"))
    }

    pub fn load_with_profile_and_env(
        profile: Option<&str>,
        env_source: Environment,
    ) -> Result<Self, ConfigError> {
        let mut builder =
            Config::builder().add_source(File::with_name("config/default").required(false));

        if let Some(raw_profile) = profile.map(str::trim).filter(|p| !p.is_empty()) {
            if raw_profile.contains('/') || raw_profile.contains('\\') || raw_profile.contains("..")
            {
                return Err(ConfigError::Invalid(
                    "COOZY_PROFILE must be a simple profile name without path separators"
                        .to_owned(),
                ));
            }
            let profile_path = format!("config/{raw_profile}");
            builder = builder.add_source(File::with_name(&profile_path).required(true));
        }

        let config = builder.add_source(env_source).build()?;
        let settings: Self = config.try_deserialize()?;
        Ok(settings)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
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
        if !(1..=64).contains(&self.server.worker_threads) {
            return Err(ConfigError::Invalid(
                "server.worker_threads must be between 1 and 64".to_owned(),
            ));
        }
        if self.server.max_in_flight_requests == 0 {
            return Err(ConfigError::Invalid(
                "server.max_in_flight_requests must be at least 1".to_owned(),
            ));
        }
        if self.server.request_timeout_seconds == 0 {
            return Err(ConfigError::Invalid(
                "server.request_timeout_seconds must be at least 1".to_owned(),
            ));
        }
        if self.server.sync_snapshot_row_limit < 100 {
            return Err(ConfigError::Invalid(
                "server.sync_snapshot_row_limit must be at least 100".to_owned(),
            ));
        }
        if self.server.max_report_days < 1 {
            return Err(ConfigError::Invalid(
                "server.max_report_days must be at least 1".to_owned(),
            ));
        }
        for origin in &self.server.cors_allowed_origins {
            let trimmed = origin.trim();
            if trimmed == "*"
                || (!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
            {
                return Err(ConfigError::Invalid(format!(
                    "invalid CORS origin '{origin}': wildcards are disallowed and origins must start with http:// or https://"
                )));
            }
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
        if !(19_456..=262_144).contains(&self.auth.argon2_memory_kib) {
            return Err(ConfigError::Invalid(
                "auth.argon2_memory_kib must be between 19456 and 262144 KiB".to_owned(),
            ));
        }
        if !(1..=10).contains(&self.auth.argon2_iterations) {
            return Err(ConfigError::Invalid(
                "auth.argon2_iterations must be between 1 and 10".to_owned(),
            ));
        }
        if !(1..=16).contains(&self.auth.max_concurrent_password_hashes) {
            return Err(ConfigError::Invalid(
                "auth.max_concurrent_password_hashes must be between 1 and 16".to_owned(),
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
        if !matches!(
            self.search.backend.trim().to_ascii_lowercase().as_str(),
            "postgresql"
        ) {
            return Err(ConfigError::Invalid(
                "search.backend must be 'postgresql'".to_owned(),
            ));
        }
        if self.search.max_limit < 1
            || self.search.max_limit > 1_000
            || self.search.default_limit < 1
            || self.search.default_limit > self.search.max_limit
        {
            return Err(ConfigError::Invalid(
                "search default_limit and max_limit must be between 1 and 1000 with default_limit <= max_limit"
                    .to_owned(),
            ));
        }
        if self.search.max_suggestion_limit < 1
            || self.search.max_suggestion_limit > 100
            || self.search.suggestion_limit < 1
            || self.search.suggestion_limit > self.search.max_suggestion_limit
        {
            return Err(ConfigError::Invalid(
                "search suggestion limits must be between 1 and 100 with suggestion_limit <= max_suggestion_limit"
                    .to_owned(),
            ));
        }
        if !(2..=10).contains(&self.search.fuzzy_min_chars)
            || !(1..=20).contains(&self.search.max_query_tokens)
        {
            return Err(ConfigError::Invalid(
                "search.fuzzy_min_chars must be 2..=10 and search.max_query_tokens must be 1..=20"
                    .to_owned(),
            ));
        }
        if self.bootstrap.enabled {
            let cafe_name = self.bootstrap.cafe_name.trim();
            let first_name = self.bootstrap.first_name.trim();
            let last_name = self.bootstrap.last_name.trim();
            let username = self.bootstrap.username.trim();
            let email = self.bootstrap.email.trim();
            let password = &self.bootstrap.password;

            if cafe_name.is_empty() || cafe_name.chars().count() > 200 {
                return Err(ConfigError::Invalid(
                    "bootstrap.cafe_name must be 1..=200 characters when bootstrap.enabled is true"
                        .to_owned(),
                ));
            }
            if first_name.is_empty()
                || first_name.chars().count() > 100
                || last_name.is_empty()
                || last_name.chars().count() > 100
            {
                return Err(ConfigError::Invalid(
                    "bootstrap.first_name and bootstrap.last_name must be 1..=100 characters"
                        .to_owned(),
                ));
            }
            if username.len() < 3
                || username.len() > 100
                || !username
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Err(ConfigError::Invalid(
                    "bootstrap.username must be 3..=100 ASCII characters (letters, digits, '.', '_', '-')".to_owned(),
                ));
            }
            if email.is_empty() || email.len() > 255 || !email.validate_email() {
                return Err(ConfigError::Invalid(
                    "bootstrap.email must be a valid email address".to_owned(),
                ));
            }
            if password.len() < 12 || password.len() > 128 {
                return Err(ConfigError::Invalid(
                    "bootstrap.password must be 12..=128 characters when bootstrap.enabled is true"
                        .to_owned(),
                ));
            }
            if password == username || password.eq_ignore_ascii_case(email) {
                return Err(ConfigError::Invalid(
                    "bootstrap.password must not match bootstrap.username or bootstrap.email"
                        .to_owned(),
                ));
            }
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
        assert_eq!(settings.search.backend, "postgresql");
        assert_eq!(settings.search.default_limit, 100);
        assert_eq!(settings.search.max_limit, 500);
        assert_eq!(settings.search.suggestion_limit, 10);
        assert_eq!(settings.search.max_suggestion_limit, 25);
        assert_eq!(settings.search.fuzzy_min_chars, 3);
        assert_eq!(settings.search.max_query_tokens, 8);
        assert!(settings.server.trusted_proxy_ips.is_empty());

        settings.database.url = "postgres://localhost/coozy".to_owned();
        settings.auth.jwt_secret = "a-secure-test-secret-with-at-least-32-bytes".to_owned();
        assert!(settings.validate().is_ok());

        settings.rate_limit.login_per_minute = settings.rate_limit.per_ip_per_minute + 1;
        assert!(settings.validate().is_err());
    }

    #[test]
    fn low_resource_profile_applies_expected_limits() {
        let settings = AppConfig::load_with_profile(Some("low-resource"))
            .expect("low-resource profile should load");
        assert_eq!(settings.server.port, 8081);
        assert_eq!(settings.server.worker_threads, 1);
        assert_eq!(settings.server.max_in_flight_requests, 64);
        assert_eq!(settings.server.sync_snapshot_row_limit, 2000);
        assert_eq!(settings.server.max_report_days, 366);
        assert_eq!(settings.database.max_connections, 5);
        assert_eq!(settings.database.min_connections, 1);
        assert_eq!(settings.auth.argon2_memory_kib, 19_456);
        assert_eq!(settings.auth.argon2_iterations, 2);
        assert_eq!(settings.auth.max_concurrent_password_hashes, 1);
        assert!(!settings.auth.allow_legacy_ws_query_token);
    }

    #[test]
    fn validate_rejects_unsafe_argon2_cors_and_worker_threads() {
        let mut settings = AppConfig::load_with_profile(Some("low-resource"))
            .expect("low-resource profile should load");
        settings.database.url = "postgres://localhost/coozy".to_owned();
        settings.auth.jwt_secret = "a-secure-test-secret-with-at-least-32-bytes".to_owned();
        assert!(settings.validate().is_ok());

        settings.auth.argon2_memory_kib = 16_384;
        assert!(settings.validate().is_err());
        settings.auth.argon2_memory_kib = 19_456;

        settings.server.cors_allowed_origins = vec!["*".to_owned()];
        assert!(settings.validate().is_err());

        settings.server.cors_allowed_origins = vec!["ftp://bad.test".to_owned()];
        assert!(settings.validate().is_err());
        settings.server.cors_allowed_origins = vec!["http://localhost:8081".to_owned()];

        settings.server.worker_threads = 0;
        assert!(settings.validate().is_err());
    }

    #[test]
    fn validate_rejects_invalid_search_config() {
        let mut settings = AppConfig::load_with_profile(Some("low-resource"))
            .expect("low-resource profile should load");
        settings.database.url = "postgres://localhost/coozy".to_owned();
        settings.auth.jwt_secret = "a-secure-test-secret-with-at-least-32-bytes".to_owned();
        assert!(settings.validate().is_ok());

        settings.search.backend = "unsupported".to_owned();
        assert!(settings.validate().is_err());
        settings.search.backend = "postgresql".to_owned();

        settings.search.max_limit = 0;
        assert!(settings.validate().is_err());
        settings.search.max_limit = 500;

        settings.search.default_limit = 501;
        assert!(settings.validate().is_err());
        settings.search.default_limit = 100;

        settings.search.suggestion_limit = 26;
        assert!(settings.validate().is_err());
        settings.search.suggestion_limit = 10;

        settings.search.fuzzy_min_chars = 1;
        assert!(settings.validate().is_err());
    }

    #[test]
    fn validate_checks_bootstrap_config_only_when_enabled() {
        let mut settings = AppConfig::load_with_profile(Some("low-resource"))
            .expect("low-resource profile should load");
        settings.database.url = "postgres://localhost/coozy".to_owned();
        settings.auth.jwt_secret = "a-secure-test-secret-with-at-least-32-bytes".to_owned();
        assert!(settings.bootstrap.enabled);
        assert!(settings.validate().is_ok());

        settings.bootstrap.password = "short".to_owned();
        assert!(settings.validate().is_err());

        settings.bootstrap.enabled = false;
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn default_config_disables_private_proxy_trust() {
        let source = Config::builder()
            .add_source(File::with_name("config/default"))
            .build()
            .expect("default configuration should load");
        let settings: AppConfig = source
            .try_deserialize()
            .expect("default settings should deserialize");
        assert!(!settings.server.trust_private_proxy_ips);
    }

    #[test]
    fn env_source_parses_comma_separated_cors_and_proxy_ips_while_keeping_secrets_as_strings() {
        let env_map = std::collections::HashMap::from([
            (
                "COOZY__DATABASE__URL".to_owned(),
                "postgres://localhost/coozy".to_owned(),
            ),
            (
                "COOZY__AUTH__JWT_SECRET".to_owned(),
                "123456,78901234567890123456789012".to_owned(),
            ),
            (
                "COOZY__SERVER__TRUST_PRIVATE_PROXY_IPS".to_owned(),
                "true".to_owned(),
            ),
            (
                "COOZY__SERVER__CORS_ALLOWED_ORIGINS".to_owned(),
                "https://app.example.com, https://admin.example.com, ".to_owned(),
            ),
            (
                "COOZY__SERVER__TRUSTED_PROXY_IPS".to_owned(),
                "10.0.0.1, 100.64.0.2".to_owned(),
            ),
        ]);
        let env_source = config::Environment::with_prefix("COOZY")
            .separator("__")
            .source(Some(env_map));
        let settings = AppConfig::load_with_profile_and_env(Some("low-resource"), env_source)
            .expect("environment overrides should deserialize");
        assert!(settings.validate().is_ok());
        assert!(settings.server.trust_private_proxy_ips);
        assert_eq!(
            settings.server.cors_allowed_origins,
            vec![
                "https://app.example.com".to_owned(),
                "https://admin.example.com".to_owned(),
            ]
        );
        assert_eq!(
            settings.server.trusted_proxy_ips,
            vec![
                "10.0.0.1".parse::<std::net::IpAddr>().expect("valid IP"),
                "100.64.0.2".parse::<std::net::IpAddr>().expect("valid IP"),
            ]
        );
        assert_eq!(
            settings.auth.jwt_secret,
            "123456,78901234567890123456789012"
        );
    }

    #[test]
    fn env_source_empty_cors_origins_yields_empty_vec() {
        let env_map = std::collections::HashMap::from([
            (
                "COOZY__DATABASE__URL".to_owned(),
                "postgres://localhost/coozy".to_owned(),
            ),
            (
                "COOZY__AUTH__JWT_SECRET".to_owned(),
                "a-secure-test-secret-with-at-least-32-bytes".to_owned(),
            ),
            (
                "COOZY__SERVER__CORS_ALLOWED_ORIGINS".to_owned(),
                " , ".to_owned(),
            ),
        ]);
        let env_source = config::Environment::with_prefix("COOZY")
            .separator("__")
            .source(Some(env_map));
        let settings = AppConfig::load_with_profile_and_env(Some("low-resource"), env_source)
            .expect("empty CORS override should deserialize");
        assert!(settings.server.cors_allowed_origins.is_empty());
        assert!(settings.validate().is_ok());
    }
}
