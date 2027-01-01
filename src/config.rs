use std::{collections::HashSet, net::IpAddr};

use config::{Config, Environment, File};
use serde::{Deserialize, Deserializer};
use thiserror::Error;
use validator::ValidateEmail;

fn default_true() -> bool {
    true
}

fn default_shutdown_drain_delay_seconds() -> u64 {
    5
}

fn default_shutdown_grace_seconds() -> u64 {
    20
}

fn deserialize_string_or_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrVec {
        String(String),
        Vec(Vec<String>),
    }

    match StringOrVec::deserialize(deserializer)? {
        StringOrVec::String(raw) => Ok(raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()),
        StringOrVec::Vec(items) => Ok(items
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpCidr {
    V4 { network: u32, mask: u32 },
    V6 { network: u128, mask: u128 },
}

impl IpCidr {
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ConfigError::Invalid(
                "trusted proxy CIDR entry must not be empty".to_owned(),
            ));
        }
        if let Some((ip_str, prefix_str)) = trimmed.split_once('/') {
            let ip: IpAddr = ip_str.trim().parse().map_err(|_| {
                ConfigError::Invalid(format!("invalid IP address in CIDR '{trimmed}'"))
            })?;
            let prefix: u32 = prefix_str.trim().parse().map_err(|_| {
                ConfigError::Invalid(format!("invalid prefix length in CIDR '{trimmed}'"))
            })?;
            match ip {
                IpAddr::V4(v4) => {
                    if prefix > 32 {
                        return Err(ConfigError::Invalid(format!(
                            "IPv4 CIDR prefix must be 0..=32 in '{trimmed}'"
                        )));
                    }
                    let mask = if prefix == 0 {
                        0
                    } else {
                        !0u32 << (32 - prefix)
                    };
                    let network = u32::from(v4) & mask;
                    Ok(Self::V4 { network, mask })
                }
                IpAddr::V6(v6) => {
                    if prefix > 128 {
                        return Err(ConfigError::Invalid(format!(
                            "IPv6 CIDR prefix must be 0..=128 in '{trimmed}'"
                        )));
                    }
                    let mask = if prefix == 0 {
                        0
                    } else {
                        !0u128 << (128 - prefix)
                    };
                    let network = u128::from(v6) & mask;
                    Ok(Self::V6 { network, mask })
                }
            }
        } else {
            let ip: IpAddr = trimmed.parse().map_err(|_| {
                ConfigError::Invalid(format!("invalid trusted proxy IP/CIDR '{trimmed}'"))
            })?;
            Ok(match ip {
                IpAddr::V4(v4) => Self::V4 {
                    network: u32::from(v4),
                    mask: !0u32,
                },
                IpAddr::V6(v6) => Self::V6 {
                    network: u128::from(v6),
                    mask: !0u128,
                },
            })
        }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self, ip) {
            (Self::V4 { network, mask }, IpAddr::V4(v4)) => (u32::from(v4) & *mask) == *network,
            (Self::V6 { network, mask }, IpAddr::V6(v6)) => (u128::from(v6) & *mask) == *network,
            (Self::V4 { network, mask }, IpAddr::V6(v6)) => v6
                .to_ipv4_mapped()
                .is_some_and(|v4| (u32::from(v4) & *mask) == *network),
            (Self::V6 { network, mask }, IpAddr::V4(v4)) => {
                (u128::from(v4.to_ipv6_mapped()) & *mask) == *network
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TrustedProxies {
    exact: HashSet<IpAddr>,
    cidrs: Vec<IpCidr>,
}

impl TrustedProxies {
    pub fn from_ips(ips: impl IntoIterator<Item = IpAddr>) -> Self {
        Self {
            exact: ips.into_iter().collect(),
            cidrs: Vec::new(),
        }
    }

    pub fn from_ips_and_cidrs(ips: &[IpAddr], cidrs: &[String]) -> Result<Self, ConfigError> {
        let mut parsed_cidrs = Vec::with_capacity(cidrs.len());
        for raw in cidrs {
            parsed_cidrs.push(IpCidr::parse(raw)?);
        }
        Ok(Self {
            exact: ips.iter().copied().collect(),
            cidrs: parsed_cidrs,
        })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        self.exact.contains(&ip) || self.cidrs.iter().any(|cidr| cidr.contains(ip))
    }
}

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
    pub trusted_proxy_ips: Vec<IpAddr>,
    #[serde(default, deserialize_with = "deserialize_string_or_vec")]
    pub trusted_proxy_cidrs: Vec<String>,
    pub worker_threads: usize,
    pub max_in_flight_requests: usize,
    pub request_timeout_seconds: u64,
    #[serde(default = "default_shutdown_drain_delay_seconds")]
    pub shutdown_drain_delay_seconds: u64,
    #[serde(default = "default_shutdown_grace_seconds")]
    pub shutdown_grace_seconds: u64,
    #[serde(default = "default_true")]
    pub enable_background_workers: bool,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub cache_contract_version: String,
    pub enable_docs: bool,
    pub cors_allowed_origins: Vec<String>,
    pub sync_snapshot_row_limit: i64,
    pub max_report_days: i64,
    pub failure_log_retention_days: u32,
}

impl ServerConfig {
    pub fn trusted_proxies(&self) -> Result<TrustedProxies, ConfigError> {
        TrustedProxies::from_ips_and_cidrs(&self.trusted_proxy_ips, &self.trusted_proxy_cidrs)
    }

    pub fn effective_cache_contract_version(&self, schema_version: i64) -> String {
        let trimmed = self.cache_contract_version.trim();
        if trimmed.is_empty() {
            format!("{}-s{schema_version}", self.effective_app_version())
        } else {
            trimmed.to_owned()
        }
    }

    pub fn effective_app_version(&self) -> String {
        let trimmed = self.app_version.trim();
        if trimmed.is_empty() {
            option_env!("COOZY_APP_VERSION")
                .unwrap_or(env!("CARGO_PKG_VERSION"))
                .to_owned()
        } else {
            trimmed.to_owned()
        }
    }
}

#[derive(Clone, Deserialize)]
pub struct DatabaseConfig {
    pub url: String,
    #[serde(default = "default_true")]
    pub auto_migrate: bool,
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

        let config = builder
            .add_source(Environment::with_prefix("COOZY").separator("__"))
            .build()?;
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
        if self.server.shutdown_drain_delay_seconds > 120 {
            return Err(ConfigError::Invalid(
                "server.shutdown_drain_delay_seconds must be 0..=120".to_owned(),
            ));
        }
        if !(1..=300).contains(&self.server.shutdown_grace_seconds) {
            return Err(ConfigError::Invalid(
                "server.shutdown_grace_seconds must be between 1 and 300".to_owned(),
            ));
        }
        self.server.trusted_proxies()?;
        for (label, value) in [
            ("server.app_version", self.server.app_version.trim()),
            (
                "server.cache_contract_version",
                self.server.cache_contract_version.trim(),
            ),
        ] {
            if value.len() > 64
                || (!value.is_empty()
                    && !value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
            {
                return Err(ConfigError::Invalid(format!(
                    "{label} must be <= 64 ASCII characters (letters, digits, '.', '_', '-')"
                )));
            }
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
        assert!(settings.server.trusted_proxy_cidrs.is_empty());
        assert_eq!(settings.server.shutdown_drain_delay_seconds, 5);
        assert_eq!(settings.server.shutdown_grace_seconds, 20);
        assert!(settings.server.enable_background_workers);
        assert!(settings.database.auto_migrate);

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
    fn trusted_proxy_cidrs_parse_from_csv_and_validate_ranges() {
        let env_config = config::Config::builder()
            .add_source(File::with_name("config/default"))
            .set_override("database.url", "postgres://localhost/coozy")
            .unwrap()
            .set_override(
                "auth.jwt_secret",
                "a-secure-test-secret-with-at-least-32-bytes",
            )
            .unwrap()
            .set_override(
                "server.trusted_proxy_cidrs",
                "10.0.0.0/8, 172.16.0.0/12, fc00::/7",
            )
            .unwrap()
            .build()
            .unwrap();
        let mut settings: AppConfig = env_config.try_deserialize().unwrap();
        assert_eq!(
            settings.server.trusted_proxy_cidrs,
            vec!["10.0.0.0/8", "172.16.0.0/12", "fc00::/7"]
        );
        assert!(settings.validate().is_ok());

        let matcher = settings.server.trusted_proxies().unwrap();
        assert!(matcher.contains("10.1.2.3".parse().unwrap()));
        assert!(matcher.contains("172.20.0.5".parse().unwrap()));
        assert!(matcher.contains("fd12::1".parse().unwrap()));
        assert!(!matcher.contains("198.51.100.4".parse().unwrap()));

        settings.server.trusted_proxy_cidrs = vec!["10.0.0.1/33".to_owned()];
        assert!(settings.validate().is_err());

        settings.server.trusted_proxy_cidrs = vec![];
        settings.server.shutdown_grace_seconds = 0;
        assert!(settings.validate().is_err());

        settings.server.shutdown_grace_seconds = 20;
        settings.server.shutdown_drain_delay_seconds = 121;
        assert!(settings.validate().is_err());
    }
}
