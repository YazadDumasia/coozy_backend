use redis::Client as RedisClient;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use crate::error::{ApiError, RequestMeta};

const CACHE_TTL_SECONDS: u64 = 45;

pub(super) fn normalize_search(
    search: Option<String>,
    meta: RequestMeta,
) -> Result<Option<String>, ApiError> {
    let Some(search) = search else {
        return Ok(None);
    };
    let search = search.trim();
    if search.chars().count() > 100 {
        return Err(ApiError::validation(
            meta,
            "search must not exceed 100 characters.",
            "search",
        ));
    }
    if search.is_empty() {
        Ok(None)
    } else {
        Ok(Some(search.to_lowercase()))
    }
}

pub(super) fn prefix_pattern(search: &str) -> String {
    let escaped = search
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("{escaped}%")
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
    let filter_hash = Sha256::digest(filter.as_bytes());
    Some(format!(
        "coozy:read:{namespace}:{cafe_id}:{version}:{filter_hash:x}"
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
    use super::{normalize_search, prefix_pattern};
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
            normalize_search(Some("  Latte  ".to_owned()), meta).unwrap(),
            Some("latte".to_owned())
        );
        assert!(normalize_search(Some("x".repeat(101)), meta).is_err());
    }
}
