use std::{
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs},
    sync::{Arc, OnceLock},
    time::Duration,
};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Row, Transaction};
use tokio::sync::watch;
use uuid::Uuid;

use crate::error::{ApiError, RequestMeta};

use super::AppState;

pub(super) const MAX_OUTBOX_ATTEMPTS: i32 = 10;
const OUTBOX_BATCH_SIZE: i64 = 50;
const OUTBOX_POLL_INTERVAL: Duration = Duration::from_secs(2);
const RETENTION_INTERVAL: Duration = Duration::from_secs(3600);
const WEBHOOK_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const WEBHOOK_IO_TIMEOUT: Duration = Duration::from_secs(8);

pub(super) async fn enqueue_outbox_event(
    transaction: &mut Transaction<'_, sqlx::Postgres>,
    cafe_id: i64,
    event_type: &str,
    aggregate_id: Uuid,
    payload: Value,
    meta: RequestMeta,
) -> Result<Uuid, ApiError> {
    let event_id = sqlx::query_scalar::<_, Uuid>(
        r#"
        INSERT INTO outbox_events (cafe_id, event_type, aggregate_id, payload)
        VALUES ($1, $2, $3, $4)
        RETURNING event_id
        "#,
    )
    .bind(cafe_id)
    .bind(event_type)
    .bind(aggregate_id)
    .bind(payload)
    .fetch_one(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    Ok(event_id)
}

pub(super) fn is_kds_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "order.created"
            | "order.updated"
            | "order.cancelled"
            | "order.item_added"
            | "order.status_updated"
            | "order.table_transferred"
            | "kitchen.item_status_updated"
    )
}

pub(super) fn next_retry_delay_seconds(attempts: i32) -> i64 {
    let exp = u32::try_from(attempts.clamp(0, 8)).unwrap_or(0);
    5_i64.saturating_mul(1_i64 << exp).min(1800)
}

pub(super) fn hmac_sha256_hex(secret: &[u8], payload: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if secret.len() > BLOCK_SIZE {
        let digest = Sha256::digest(secret);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }

    let mut o_key_pad = [0x5cu8; BLOCK_SIZE];
    let mut i_key_pad = [0x36u8; BLOCK_SIZE];
    for idx in 0..BLOCK_SIZE {
        o_key_pad[idx] ^= key_block[idx];
        i_key_pad[idx] ^= key_block[idx];
    }

    let mut inner = Sha256::new();
    inner.update(i_key_pad);
    inner.update(payload);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(o_key_pad);
    outer.update(inner_hash);
    let digest = outer.finalize();
    hex_encode(&digest)
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(super) fn is_public_webhook_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ipv4(mapped);
            }
            is_public_ipv6(v6)
        }
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let is_cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
    let is_benchmark = o[0] == 198 && (o[1] == 18 || o[1] == 19);
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_documentation()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !is_cgnat
        && !is_benchmark
        && o[0] != 0
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let is_ula = (s[0] & 0xfe00) == 0xfc00;
    let is_link_local = (s[0] & 0xffc0) == 0xfe80;
    let is_doc = s[0] == 0x2001 && s[1] == 0x0db8;
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !is_ula
        && !is_link_local
        && !is_doc
}

struct ParsedWebhookUrl {
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_https_url(raw: &str) -> Result<ParsedWebhookUrl, String> {
    let after = raw
        .trim()
        .strip_prefix("https://")
        .ok_or_else(|| "webhook URL must start with https://".to_owned())?;
    let (authority, path_and_query) = match after.find('/') {
        Some(idx) => (&after[..idx], after[idx..].to_owned()),
        None => (after, "/".to_owned()),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err("webhook URL authority is invalid".to_owned());
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| "invalid IPv6 host in webhook URL".to_owned())?;
        let host = rest[..end].to_owned();
        let port = match rest[end + 1..].strip_prefix(':') {
            Some(p) => p
                .parse::<u16>()
                .map_err(|_| "invalid port in webhook URL".to_owned())?,
            None => 443,
        };
        (host, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| "invalid port in webhook URL".to_owned())?;
        (h.to_owned(), port)
    } else {
        (authority.to_owned(), 443)
    };
    if host.is_empty() {
        return Err("webhook host must not be empty".to_owned());
    }
    Ok(ParsedWebhookUrl {
        host,
        port,
        path_and_query,
    })
}

pub(super) fn validate_webhook_registration_url(
    meta: RequestMeta,
    raw: &str,
) -> Result<String, ApiError> {
    let cleaned = super::validation::validate_https_url(meta, "target_url", raw, 1000)?;
    let parsed = parse_https_url(&cleaned).map_err(|_| {
        ApiError::validation(meta, "target_url must be a valid HTTPS URL.", "target_url")
    })?;
    let host_lower = parsed.host.to_ascii_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".internal")
    {
        return Err(ApiError::validation(
            meta,
            "Webhook target_url host must not point to a local or internal address.",
            "target_url",
        ));
    }
    if let Ok(ip) = host_lower.parse::<IpAddr>()
        && !is_public_webhook_ip(ip)
    {
        return Err(ApiError::validation(
            meta,
            "Webhook target_url IP address must be publicly routable.",
            "target_url",
        ));
    }
    Ok(cleaned)
}

fn webhook_tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut root_store = rustls::RootCertStore::empty();
            root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("default TLS protocol versions are valid")
                .with_root_certificates(root_store)
                .with_no_client_auth();
            cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
            Arc::new(cfg)
        })
        .clone()
}

fn dispatch_webhook_https_blocking(
    target_url: &str,
    event_type: &str,
    delivery_id: Uuid,
    signing_secret: &str,
    body_json: &str,
) -> Result<u16, String> {
    let parsed = parse_https_url(target_url)?;
    let addrs: Vec<SocketAddr> = (parsed.host.as_str(), parsed.port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err("DNS returned no addresses".to_owned());
    }
    if addrs.iter().any(|addr| !is_public_webhook_ip(addr.ip())) {
        return Err("target host resolves to a non-public IP address".to_owned());
    }

    let stream = TcpStream::connect_timeout(&addrs[0], WEBHOOK_CONNECT_TIMEOUT)
        .map_err(|e| format!("TCP connect failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(WEBHOOK_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WEBHOOK_IO_TIMEOUT));

    let server_name = rustls_pki_types::ServerName::try_from(parsed.host.clone())
        .map_err(|_| "invalid TLS server name".to_owned())?;
    let conn = rustls::ClientConnection::new(webhook_tls_config(), server_name)
        .map_err(|e| format!("TLS init failed: {e}"))?;
    let mut tls = rustls::StreamOwned::new(conn, stream);

    let signature = hmac_sha256_hex(signing_secret.as_bytes(), body_json.as_bytes());
    let host_header = if parsed.port == 443 {
        parsed.host.clone()
    } else {
        format!("{}:{}", parsed.host, parsed.port)
    };
    let request = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: {host}\r\n\
         User-Agent: coozy-webhook/1.0\r\n\
         Content-Type: application/json\r\n\
         X-Coozy-Event: {event}\r\n\
         X-Coozy-Delivery: {delivery}\r\n\
         X-Coozy-Signature: sha256={sig}\r\n\
         Content-Length: {len}\r\n\
         Connection: close\r\n\r\n\
         {body}",
        path = parsed.path_and_query,
        host = host_header,
        event = event_type,
        delivery = delivery_id,
        sig = signature,
        len = body_json.len(),
        body = body_json,
    );
    tls.write_all(request.as_bytes())
        .map_err(|e| format!("TLS write failed: {e}"))?;
    tls.flush().map_err(|e| format!("TLS flush failed: {e}"))?;

    let mut head_buf = [0u8; 512];
    let n = tls
        .read(&mut head_buf)
        .map_err(|e| format!("TLS read failed: {e}"))?;
    let status_line = std::str::from_utf8(&head_buf[..n])
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {status_line}"))?;
    Ok(status_code)
}

pub(super) async fn send_signed_webhook_delivery(
    state: &AppState,
    delivery_id: i64,
    delivery_hash_id: Uuid,
    target_url: String,
    signing_secret: String,
    event_type: String,
    envelope_json: String,
) {
    let result = tokio::task::spawn_blocking(move || {
        dispatch_webhook_https_blocking(
            &target_url,
            &event_type,
            delivery_hash_id,
            &signing_secret,
            &envelope_json,
        )
    })
    .await;

    match result {
        Ok(Ok(code)) if (200..300).contains(&code) => {
            let _ = sqlx::query(
                "UPDATE webhook_deliveries \
                 SET status = 'delivered', response_status = $1, attempts = attempts + 1, \
                     last_error = NULL, delivered_at = NOW() \
                 WHERE id = $2",
            )
            .bind(code as i16)
            .bind(delivery_id)
            .execute(state.pool())
            .await;
        }
        Ok(Ok(code)) => {
            let err = format!("endpoint returned HTTP {code}");
            let _ = sqlx::query(
                "UPDATE webhook_deliveries \
                 SET status = 'failed', response_status = $1, attempts = attempts + 1, \
                     last_error = $2 \
                 WHERE id = $3",
            )
            .bind(code as i16)
            .bind(err)
            .bind(delivery_id)
            .execute(state.pool())
            .await;
        }
        Ok(Err(err)) => {
            let _ = sqlx::query(
                "UPDATE webhook_deliveries \
                 SET status = 'failed', attempts = attempts + 1, last_error = $1 \
                 WHERE id = $2",
            )
            .bind(err)
            .bind(delivery_id)
            .execute(state.pool())
            .await;
        }
        Err(join_err) => {
            let _ = sqlx::query(
                "UPDATE webhook_deliveries \
                 SET status = 'failed', attempts = attempts + 1, last_error = $1 \
                 WHERE id = $2",
            )
            .bind(format!("worker panic: {join_err}"))
            .bind(delivery_id)
            .execute(state.pool())
            .await;
        }
    }
}

pub(crate) async fn relay_outbox_once(state: &AppState) -> usize {
    if let Err(retry_after) = state.db_breaker().allow_request() {
        tracing::debug!(
            retry_after_secs = retry_after.as_secs(),
            "outbox relay skipped while postgres circuit breaker is open"
        );
        return 0;
    }

    let mut transaction = match state.pool().begin().await {
        Ok(tx) => {
            state.db_breaker().record_success();
            tx
        }
        Err(error) => {
            state.db_breaker().record_failure();
            tracing::warn!(%error, "outbox relay could not begin transaction");
            return 0;
        }
    };

    let rows = match sqlx::query(
        r#"
        SELECT o.id, o.cafe_id, c.hash_id AS cafe_hash_id, o.event_id,
               o.event_type, o.aggregate_id, o.payload, o.attempts, o.created_at
        FROM outbox_events o
        JOIN cafes c ON c.id = o.cafe_id
        WHERE o.published_at IS NULL
          AND o.next_attempt_at <= NOW()
          AND o.attempts < $1
        ORDER BY o.next_attempt_at ASC, o.id ASC
        LIMIT $2
        FOR UPDATE OF o SKIP LOCKED
        "#,
    )
    .bind(MAX_OUTBOX_ATTEMPTS)
    .bind(OUTBOX_BATCH_SIZE)
    .fetch_all(&mut *transaction)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "outbox relay query failed");
            return 0;
        }
    };

    if rows.is_empty() {
        let _ = transaction.rollback().await;
        return 0;
    }

    let mut redis_conn = if state.redis_breaker().allow_request().is_ok() {
        match state.redis().get_multiplexed_async_connection().await {
            Ok(conn) => {
                state.redis_breaker().record_success();
                Some(conn)
            }
            Err(error) => {
                state.redis_breaker().record_failure();
                tracing::warn!(%error, "outbox relay Redis connection unavailable");
                None
            }
        }
    } else {
        tracing::debug!("outbox relay skipping Redis while circuit breaker is open");
        None
    };

    let mut pending_webhooks: Vec<(i64, Uuid, String, String, String, String)> = Vec::new();
    let count = rows.len();

    for row in rows {
        let Ok(id) = row.try_get::<i64, _>("id") else {
            continue;
        };
        let Ok(cafe_id) = row.try_get::<i64, _>("cafe_id") else {
            continue;
        };
        let Ok(cafe_hash_id) = row.try_get::<Uuid, _>("cafe_hash_id") else {
            continue;
        };
        let Ok(event_id) = row.try_get::<Uuid, _>("event_id") else {
            continue;
        };
        let Ok(event_type) = row.try_get::<String, _>("event_type") else {
            continue;
        };
        let Ok(aggregate_id) = row.try_get::<Uuid, _>("aggregate_id") else {
            continue;
        };
        let Ok(payload) = row.try_get::<Value, _>("payload") else {
            continue;
        };
        let test_webhook_hash_id = payload
            .get("webhook_hash_id")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let attempts: i32 = row.try_get("attempts").unwrap_or(0);
        let created_at: DateTime<Utc> = row.try_get("created_at").unwrap_or_else(|_| Utc::now());

        let envelope = json!({
            "event_id": event_id,
            "event_type": event_type,
            "cafe_hash_id": cafe_hash_id,
            "aggregate_id": aggregate_id,
            "payload": payload,
            "created_at": created_at,
        });
        let encoded = match serde_json::to_string(&envelope) {
            Ok(encoded) => encoded,
            Err(error) => {
                let _ = sqlx::query(
                    "UPDATE outbox_events SET attempts = $1, last_error = $2 WHERE id = $3",
                )
                .bind(MAX_OUTBOX_ATTEMPTS)
                .bind(error.to_string())
                .bind(id)
                .execute(&mut *transaction)
                .await;
                state
                    .metrics()
                    .outbox_events_failed_total
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
        };

        let mut publish_err: Option<String> = None;
        if let Some(ref mut conn) = redis_conn {
            let general_channel = format!("events:cafe:{cafe_hash_id}");
            if let Err(err) = redis::cmd("PUBLISH")
                .arg(&general_channel)
                .arg(&encoded)
                .query_async::<i64>(conn)
                .await
            {
                publish_err = Some(err.to_string());
            } else if is_kds_event(&event_type) {
                let kds_channel = format!("kds:cafe:{cafe_hash_id}");
                if let Err(err) = redis::cmd("PUBLISH")
                    .arg(&kds_channel)
                    .arg(&encoded)
                    .query_async::<i64>(conn)
                    .await
                {
                    publish_err = Some(err.to_string());
                }
            }
        } else {
            publish_err = Some("Redis connection unavailable".to_owned());
        }

        if let Some(err) = publish_err {
            let delay = next_retry_delay_seconds(attempts);
            let _ = sqlx::query(
                r#"
                UPDATE outbox_events
                SET attempts = attempts + 1,
                    last_error = $1,
                    next_attempt_at = NOW() + make_interval(secs => $2)
                WHERE id = $3
                "#,
            )
            .bind(err)
            .bind(delay as f64)
            .bind(id)
            .execute(&mut *transaction)
            .await;
            state
                .metrics()
                .outbox_events_failed_total
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            continue;
        }

        let _ = sqlx::query(
            "UPDATE outbox_events SET published_at = NOW(), last_error = NULL WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *transaction)
        .await;
        state
            .metrics()
            .outbox_events_published_total
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        if let Ok(hooks) = sqlx::query(
            r#"
            SELECT id, target_url, signing_secret
            FROM webhooks
            WHERE cafe_id = $1
              AND is_active = TRUE
              AND (
                  $2 = ANY(events)
                  OR '*' = ANY(events)
                  OR ($2 = 'webhook.test' AND hash_id::text = COALESCE($3, ''))
              )
            "#,
        )
        .bind(cafe_id)
        .bind(&event_type)
        .bind(test_webhook_hash_id.as_deref())
        .fetch_all(&mut *transaction)
        .await
        {
            for hook in hooks {
                let Ok(webhook_id) = hook.try_get::<i64, _>("id") else {
                    continue;
                };
                let Ok(target_url) = hook.try_get::<String, _>("target_url") else {
                    continue;
                };
                let Ok(signing_secret) = hook.try_get::<String, _>("signing_secret") else {
                    continue;
                };
                if let Ok(Some((delivery_id, delivery_hash_id))) = sqlx::query_as::<_, (i64, Uuid)>(
                    r#"
                    INSERT INTO webhook_deliveries
                        (cafe_id, webhook_id, outbox_event_id, event_type, status)
                    VALUES ($1, $2, $3, $4, 'pending')
                    ON CONFLICT (webhook_id, outbox_event_id) DO NOTHING
                    RETURNING id, hash_id
                    "#,
                )
                .bind(cafe_id)
                .bind(webhook_id)
                .bind(event_id)
                .bind(&event_type)
                .fetch_optional(&mut *transaction)
                .await
                {
                    pending_webhooks.push((
                        delivery_id,
                        delivery_hash_id,
                        target_url,
                        signing_secret,
                        event_type.clone(),
                        encoded.clone(),
                    ));
                }
            }
        }
    }

    if let Err(error) = transaction.commit().await {
        tracing::warn!(%error, "outbox relay commit failed");
        return 0;
    }

    for (delivery_id, delivery_hash_id, target_url, signing_secret, event_type, encoded) in
        pending_webhooks
    {
        let st = state.clone();
        tokio::spawn(async move {
            send_signed_webhook_delivery(
                &st,
                delivery_id,
                delivery_hash_id,
                target_url,
                signing_secret,
                event_type,
                encoded,
            )
            .await;
        });
    }

    count
}

pub(crate) async fn run_retention_cleanup_once(state: &AppState) -> u64 {
    let retention_days = state.failure_log_retention_days().max(1) as i32;
    let pool = state.pool();
    let mut total_deleted: u64 = 0;

    let queries = [
        sqlx::query(
            "DELETE FROM api_failure_logs WHERE occurred_at < NOW() - make_interval(days => $1)",
        )
        .bind(retention_days)
        .execute(pool)
        .await,
        sqlx::query("DELETE FROM idempotency_records WHERE expires_at < NOW()")
            .execute(pool)
            .await,
        sqlx::query(
            "DELETE FROM auth_sessions \
             WHERE expires_at < NOW() - INTERVAL '7 days' \
                OR (revoked_at IS NOT NULL AND revoked_at < NOW() - INTERVAL '7 days')",
        )
        .execute(pool)
        .await,
        sqlx::query(
            "DELETE FROM password_reset_tokens \
             WHERE expires_at < NOW() - INTERVAL '1 day' \
                OR (consumed_at IS NOT NULL AND consumed_at < NOW() - INTERVAL '1 day')",
        )
        .execute(pool)
        .await,
        sqlx::query(
            "DELETE FROM outbox_events \
             WHERE published_at IS NOT NULL AND published_at < NOW() - INTERVAL '7 days'",
        )
        .execute(pool)
        .await,
        sqlx::query(
            "DELETE FROM sync_queue \
             WHERE status = 'COMPLETED' AND created_at < NOW() - make_interval(days => $1)",
        )
        .bind(retention_days)
        .execute(pool)
        .await,
    ];

    for res in queries {
        match res {
            Ok(done) => total_deleted = total_deleted.saturating_add(done.rows_affected()),
            Err(error) => tracing::warn!(%error, "retention cleanup query failed"),
        }
    }

    if total_deleted > 0 {
        state
            .metrics()
            .retention_deleted_rows_total
            .fetch_add(total_deleted, std::sync::atomic::Ordering::Relaxed);
        tracing::info!(total_deleted, retention_days, "retention cleanup completed");
    }
    total_deleted
}

pub fn spawn_background_workers(
    state: AppState,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut outbox_interval = tokio::time::interval(OUTBOX_POLL_INTERVAL);
        outbox_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut retention_interval = tokio::time::interval(RETENTION_INTERVAL);
        retention_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume initial immediate tick so retention runs on schedule rather than racing startup.
        retention_interval.tick().await;

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                _ = state.outbox_notify().notified() => {
                    let _ = relay_outbox_once(&state).await;
                }
                _ = outbox_interval.tick() => {
                    let _ = relay_outbox_once(&state).await;
                    let _ = super::sync::drain_pending_sync_queue(&state).await;
                }
                _ = retention_interval.tick() => {
                    let _ = run_retention_cleanup_once(&state).await;
                }
            }
        }
        tracing::info!("background workers stopped");
    })
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::{
        hmac_sha256_hex, is_kds_event, is_public_webhook_ip, next_retry_delay_seconds,
        parse_https_url,
    };

    #[test]
    fn retry_delay_backs_off_exponentially_and_caps() {
        assert_eq!(next_retry_delay_seconds(0), 5);
        assert_eq!(next_retry_delay_seconds(1), 10);
        assert_eq!(next_retry_delay_seconds(3), 40);
        assert_eq!(next_retry_delay_seconds(9), 1280);
        assert_eq!(next_retry_delay_seconds(50), 1280);
    }

    #[test]
    fn hmac_sha256_matches_rfc2104_test_vector() {
        let hex = hmac_sha256_hex(b"key", b"The quick brown fox jumps over the lazy dog");
        assert_eq!(
            hex,
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }

    #[test]
    fn ssrf_filter_blocks_private_loopback_and_link_local_ips() {
        assert!(!is_public_webhook_ip(
            "127.0.0.1".parse::<IpAddr>().unwrap()
        ));
        assert!(!is_public_webhook_ip("10.0.0.1".parse::<IpAddr>().unwrap()));
        assert!(!is_public_webhook_ip(
            "169.254.169.254".parse::<IpAddr>().unwrap()
        ));
        assert!(!is_public_webhook_ip(
            "192.168.1.50".parse::<IpAddr>().unwrap()
        ));
        assert!(!is_public_webhook_ip("::1".parse::<IpAddr>().unwrap()));
        assert!(!is_public_webhook_ip("fc00::1".parse::<IpAddr>().unwrap()));
        assert!(is_public_webhook_ip(
            "93.184.216.34".parse::<IpAddr>().unwrap()
        ));
        assert!(is_public_webhook_ip(
            "2606:4700:4700::1111".parse::<IpAddr>().unwrap()
        ));
    }

    #[test]
    fn https_url_parser_and_kds_classifier_work() {
        let parsed = parse_https_url("https://hooks.example.com:8443/v1/events?a=1").unwrap();
        assert_eq!(parsed.host, "hooks.example.com");
        assert_eq!(parsed.port, 8443);
        assert_eq!(parsed.path_and_query, "/v1/events?a=1");
        assert!(parse_https_url("http://hooks.example.com/v1").is_err());
        assert!(parse_https_url("https://user:pass@hooks.example.com/v1").is_err());

        assert!(is_kds_event("order.created"));
        assert!(is_kds_event("kitchen.item_status_updated"));
        assert!(!is_kds_event("inventory.low_stock"));
    }
}
