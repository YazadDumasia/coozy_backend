use redis::{Script, aio::ConnectionManager};
use sha2::{Digest, Sha256};

const TOKEN_BUCKET_SCRIPT: &str = r#"
local time = redis.call('TIME')
local now_ms = tonumber(time[1]) * 1000 + math.floor(tonumber(time[2]) / 1000)
local capacity = tonumber(ARGV[1])
local refill_per_ms = tonumber(ARGV[2])
local tokens = tonumber(redis.call('HGET', KEYS[1], 'tokens')) or capacity
local last_ms = tonumber(redis.call('HGET', KEYS[1], 'last_ms')) or now_ms

tokens = math.min(capacity, tokens + math.max(0, now_ms - last_ms) * refill_per_ms)
local allowed = 0
local retry_ms = 0
if tokens >= 1 then
    tokens = tokens - 1
    allowed = 1
else
    retry_ms = math.ceil((1 - tokens) / refill_per_ms)
end

local reset_ms = math.ceil((capacity - tokens) / refill_per_ms)
redis.call('HSET', KEYS[1], 'tokens', tokens, 'last_ms', now_ms)
redis.call('PEXPIRE', KEYS[1], math.max(60000, math.ceil(capacity / refill_per_ms) * 2))
return {allowed, math.floor(tokens), retry_ms, reset_ms}
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Decision {
    pub allowed: bool,
    pub remaining: u32,
    pub retry_after_seconds: u64,
    pub reset_after_seconds: u64,
}

pub(super) async fn consume(
    redis: &ConnectionManager,
    namespace: &str,
    identity: &str,
    limit_per_minute: u32,
) -> Result<Decision, redis::RedisError> {
    let identity_hash = Sha256::digest(identity.as_bytes());
    let key = format!("coozy:rate-limit:v1:{namespace}:{identity_hash:x}");
    let mut connection = redis.clone();
    let (allowed, remaining, retry_after_ms, reset_after_ms) = Script::new(TOKEN_BUCKET_SCRIPT)
        .key(key)
        .arg(limit_per_minute)
        .arg(f64::from(limit_per_minute) / 60_000.0)
        .invoke_async::<(i64, i64, i64, i64)>(&mut connection)
        .await?;

    Ok(Decision {
        allowed: allowed == 1,
        remaining: remaining.clamp(0, i64::from(u32::MAX)) as u32,
        retry_after_seconds: milliseconds_to_seconds(retry_after_ms),
        reset_after_seconds: milliseconds_to_seconds(reset_after_ms),
    })
}

pub(super) fn set_headers(
    headers: &mut axum::http::HeaderMap,
    limit_per_minute: u32,
    decision: Decision,
) {
    if let Ok(value) = limit_per_minute.to_string().parse() {
        headers.insert("ratelimit-limit", value);
    }
    if let Ok(value) = decision.remaining.to_string().parse() {
        headers.insert("ratelimit-remaining", value);
    }
    if let Ok(value) = decision.reset_after_seconds.to_string().parse() {
        headers.insert("ratelimit-reset", value);
    }
    if !decision.allowed
        && let Ok(value) = decision.retry_after_seconds.to_string().parse()
    {
        headers.insert("retry-after", value);
    }
}

fn milliseconds_to_seconds(milliseconds: i64) -> u64 {
    (milliseconds.max(0).saturating_add(999) / 1000) as u64
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderMap;

    use super::{Decision, milliseconds_to_seconds, set_headers};

    #[test]
    fn retry_time_rounds_up_to_a_whole_second() {
        assert_eq!(milliseconds_to_seconds(1), 1);
        assert_eq!(milliseconds_to_seconds(1_000), 1);
        assert_eq!(milliseconds_to_seconds(1_001), 2);
        assert_eq!(milliseconds_to_seconds(-1), 0);
    }

    #[test]
    fn rate_limit_decision_is_an_explicit_allow_or_deny() {
        let allowed = Decision {
            allowed: true,
            remaining: 3,
            retry_after_seconds: 0,
            reset_after_seconds: 8,
        };
        let denied = Decision {
            allowed: false,
            remaining: 0,
            retry_after_seconds: 2,
            reset_after_seconds: 60,
        };
        assert!(allowed.allowed);
        assert!(!denied.allowed);
    }

    #[test]
    fn throttled_responses_advertise_limit_and_retry_time() {
        let mut headers = HeaderMap::new();
        set_headers(
            &mut headers,
            10,
            Decision {
                allowed: false,
                remaining: 0,
                retry_after_seconds: 4,
                reset_after_seconds: 60,
            },
        );
        assert_eq!(headers["ratelimit-limit"], "10");
        assert_eq!(headers["ratelimit-remaining"], "0");
        assert_eq!(headers["ratelimit-reset"], "60");
        assert_eq!(headers["retry-after"], "4");
    }
}
