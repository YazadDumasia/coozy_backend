use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::AppState;

const ALERT_DEDUP_TTL_SECONDS: u64 = 60;

pub(super) const RED_ALERT_RECIPIENT_SQL: &str = r#"
        INSERT INTO notifications (
            cafe_id, recipient_user_id, event_id, category, title, body, payload
        )
        SELECT DISTINCT
            u.cafe_id,
            u.id,
            $2,
            'security_red_alert',
            $3,
            $4,
            $5
        FROM user_logins u
        LEFT JOIN user_roles ur ON ur.user_id = u.id
        LEFT JOIN roles r ON r.id = COALESCE(ur.role_id, u.role_id)
        WHERE u.cafe_id = $1
          AND u.is_active = TRUE
          AND LOWER(r.name) IN ('owner', 'admin', 'superuser')
        ON CONFLICT (cafe_id, recipient_user_id, event_id) DO NOTHING
        "#;

#[derive(Debug, Clone)]
pub struct RedAlertEvent {
    pub alert_kind: &'static str,
    pub dedup_key: String,
    pub title: String,
    pub body: String,
    pub cafe_id: Option<i64>,
    pub actor_user_id: Option<i64>,
    pub transaction_id: Uuid,
    pub metadata: Value,
}

fn dedup_cache_key(alert_kind: &str, dedup_key: &str) -> String {
    format!("coozy:red_alert:dedup:v1:{alert_kind}:{dedup_key}")
}

fn truncate_str(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        input.to_string()
    } else {
        input.chars().take(max_chars).collect()
    }
}

pub fn emit_red_alert(state: &AppState, event: RedAlertEvent) {
    let pool = state.pool.clone();
    let state_for_redis = state.clone();

    tokio::spawn(async move {
        let should_emit = match state_for_redis.redis_connection().await {
            Ok(mut conn) => {
                let key = dedup_cache_key(event.alert_kind, &event.dedup_key);
                match redis::cmd("SET")
                    .arg(&key)
                    .arg("1")
                    .arg("NX")
                    .arg("EX")
                    .arg(ALERT_DEDUP_TTL_SECONDS)
                    .query_async::<Option<String>>(&mut conn)
                    .await
                {
                    Ok(Some(_)) => true,
                    Ok(None) => false,
                    Err(_) => true,
                }
            }
            Err(_) => true,
        };

        if !should_emit {
            return;
        }

        tracing::error!(
            target: "security_alert",
            severity = "CRITICAL",
            alert_kind = event.alert_kind,
            cafe_id = ?event.cafe_id,
            actor_user_id = ?event.actor_user_id,
            transaction_id = %event.transaction_id,
            title = %event.title,
            body = %event.body,
            metadata = %event.metadata,
            "SECURITY_RED_ALERT"
        );

        if let Some(cafe_id) = event.cafe_id {
            persist_cafe_red_alert(&pool, cafe_id, &event).await;
        }
    });
}

async fn persist_cafe_red_alert(pool: &PgPool, cafe_id: i64, event: &RedAlertEvent) {
    let title = truncate_str(&event.title, 160);
    let body = truncate_str(&event.body, 2000);
    let payload = json!({
        "severity": "CRITICAL",
        "alert_kind": event.alert_kind,
        "transaction_id": event.transaction_id,
        "metadata": event.metadata,
    });

    if let Err(error) = sqlx::query(
        r#"
        INSERT INTO audit_events (
            cafe_id, actor_user_id, event_type, resource_type, metadata, transaction_id
        )
        VALUES ($1, $2, $3, 'security', $4, $5)
        "#,
    )
    .bind(cafe_id)
    .bind(event.actor_user_id)
    .bind(format!("SECURITY_RED_ALERT:{}", event.alert_kind))
    .bind(&payload)
    .bind(event.transaction_id)
    .execute(pool)
    .await
    {
        tracing::warn!(%error, cafe_id, "Failed to persist security red alert audit event");
    }

    let alert_event_id = Uuid::new_v4();
    if let Err(error) = sqlx::query(RED_ALERT_RECIPIENT_SQL)
        .bind(cafe_id)
        .bind(alert_event_id)
        .bind(&title)
        .bind(&body)
        .bind(&payload)
        .execute(pool)
        .await
    {
        tracing::warn!(%error, cafe_id, "Failed to fan out security red alert notifications");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_cache_key_is_namespaced_and_deterministic() {
        assert_eq!(
            dedup_cache_key("token_reuse", "user:42"),
            "coozy:red_alert:dedup:v1:token_reuse:user:42"
        );
    }

    #[test]
    fn truncate_str_respects_char_boundaries() {
        assert_eq!(truncate_str("abcdef", 4), "abcd");
        assert_eq!(truncate_str("abc", 10), "abc");
    }

    #[test]
    fn red_alert_recipient_sql_matches_roles_case_insensitively() {
        assert!(
            RED_ALERT_RECIPIENT_SQL.contains("LOWER(r.name) IN ('owner', 'admin', 'superuser')")
        );
        assert!(RED_ALERT_RECIPIENT_SQL.contains("LEFT JOIN user_roles"));
        assert!(RED_ALERT_RECIPIENT_SQL.contains("COALESCE(ur.role_id, u.role_id)"));
    }
}
