use std::sync::{OnceLock, RwLock};

use redis::Client as RedisClient;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

const CACHE_TTL_SECONDS: u64 = 45;

fn contract_version_store() -> &'static RwLock<String> {
    static CONTRACT: OnceLock<RwLock<String>> = OnceLock::new();
    CONTRACT.get_or_init(|| {
        RwLock::new(format!(
            "{}-s{}",
            env!("CARGO_PKG_VERSION"),
            crate::database::CURRENT_SCHEMA_VERSION
        ))
    })
}

pub(crate) fn configure_contract_version(version: &str) {
    let trimmed = version.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(mut guard) = contract_version_store().write() {
        *guard = trimmed.to_owned();
    }
}

pub(crate) fn contract_version() -> String {
    contract_version_store()
        .read()
        .map(|guard| guard.clone())
        .unwrap_or_else(|_| {
            format!(
                "{}-s{}",
                env!("CARGO_PKG_VERSION"),
                crate::database::CURRENT_SCHEMA_VERSION
            )
        })
}

pub(super) fn read_cache_key(
    contract: &str,
    namespace: &str,
    cafe_id: i64,
    generation: u64,
    filter: &str,
) -> String {
    let filter_hash = Sha256::digest(filter.as_bytes());
    format!("coozy:read:{contract}:{namespace}:{cafe_id}:{generation}:{filter_hash:x}")
}

pub(super) async fn versioned_key(
    redis: &RedisClient,
    cafe_id: i64,
    namespace: &str,
    filter: &str,
) -> Option<String> {
    let version_key = format!("coozy:cache-version:{namespace}:{cafe_id}");
    let mut connection = match redis.get_multiplexed_async_connection().await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::warn!(%error, namespace, cafe_id, "cache connection unavailable");
            return None;
        }
    };
    let version = match redis::cmd("GET")
        .arg(&version_key)
        .query_async::<Option<String>>(&mut connection)
        .await
    {
        Ok(Some(version)) => match version.parse::<u64>() {
            Ok(version) => version,
            Err(error) => {
                tracing::warn!(%error, namespace, cafe_id, "invalid cache generation");
                return None;
            }
        },
        Ok(None) => 0,
        Err(error) => {
            tracing::warn!(%error, namespace, cafe_id, "cache generation lookup failed");
            return None;
        }
    };
    Some(read_cache_key(
        &contract_version(),
        namespace,
        cafe_id,
        version,
        filter,
    ))
}

pub(super) async fn get<T: DeserializeOwned>(redis: &RedisClient, key: &str) -> Option<T> {
    let mut connection = match redis.get_multiplexed_async_connection().await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::warn!(%error, cache_key = key, "cache connection unavailable");
            return None;
        }
    };
    let cached = match redis::cmd("GET")
        .arg(key)
        .query_async::<Option<String>>(&mut connection)
        .await
    {
        Ok(Some(cached)) => cached,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(%error, cache_key = key, "cache read failed");
            return None;
        }
    };
    match serde_json::from_str(&cached) {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(%error, cache_key = key, "cached response could not be decoded");
            None
        }
    }
}

pub(super) async fn set<T: Serialize>(redis: &RedisClient, key: &str, value: &T) {
    let cached = match serde_json::to_string(value) {
        Ok(cached) => cached,
        Err(error) => {
            tracing::warn!(%error, cache_key = key, "response could not be serialized for cache");
            return;
        }
    };
    let mut connection = match redis.get_multiplexed_async_connection().await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::warn!(%error, cache_key = key, "cache connection unavailable");
            return;
        }
    };
    if let Err(error) = redis::cmd("SET")
        .arg(key)
        .arg(cached)
        .arg("EX")
        .arg(CACHE_TTL_SECONDS)
        .query_async::<String>(&mut connection)
        .await
    {
        tracing::warn!(%error, cache_key = key, "cache write failed");
    }
}

pub(super) async fn invalidate(redis: &RedisClient, cafe_id: i64, namespace: &str) {
    let key = format!("coozy:cache-version:{namespace}:{cafe_id}");
    let mut connection = match redis.get_multiplexed_async_connection().await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::warn!(%error, namespace, cafe_id, "cache invalidation connection unavailable");
            return;
        }
    };
    if let Err(error) = redis::cmd("INCR")
        .arg(key)
        .query_async::<i64>(&mut connection)
        .await
    {
        tracing::warn!(%error, namespace, cafe_id, "cache invalidation failed");
    }
}

#[cfg(test)]
mod tests {
    use super::super::search::{normalize_search_term, prefix_pattern};
    use crate::error::RequestMeta;
    use uuid::Uuid;

    #[test]
    fn prefix_search_escapes_like_wildcards() {
        assert_eq!(prefix_pattern(r"Tea_50%\\"), r"Tea\_50\%\\\\%");
    }

    #[test]
    fn normalized_search_rejects_long_inputs_and_normalizes_case() {
        let meta = RequestMeta {
            transaction_id: Uuid::new_v4(),
        };
        assert_eq!(
            normalize_search_term(Some("  Latte  ".to_owned()), meta).unwrap(),
            Some("latte".to_owned())
        );
        assert!(normalize_search_term(Some("x".repeat(101)), meta).is_err());
    }

    #[test]
    fn read_cache_key_isolates_by_contract_version() {
        let k1 = super::read_cache_key("0.1.0-s1", "menu", 7, 3, "q=latte");
        let k1_again = super::read_cache_key("0.1.0-s1", "menu", 7, 3, "q=latte");
        let k2 = super::read_cache_key("0.2.0-s2", "menu", 7, 3, "q=latte");

        assert_eq!(k1, k1_again);
        assert_ne!(k1, k2);
        assert!(k1.starts_with("coozy:read:0.1.0-s1:menu:7:3:"));
    }
}
