use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    Json, Router,
    extract::{Extension, State},
    http::StatusCode,
    middleware,
    response::Response,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use validator::Validate;

use super::{
    AppState,
    auth::{AuthContext, authenticate, insert_audit_event, validate_payload},
    success,
};
use crate::error::{ApiError, RequestMeta};

const TOTP_PERIOD_SECONDS: u64 = 30;
const TOTP_SKEW_STEPS: i64 = 1;
const RECOVERY_CODE_COUNT: usize = 8;

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct EnableMfaRequest {
    #[validate(length(min = 6, max = 12))]
    totp_code: String,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct DisableMfaRequest {
    #[validate(length(min = 1, max = 128))]
    current_password: String,
    #[validate(length(min = 6, max = 12))]
    totp_code: Option<String>,
    #[validate(length(min = 4, max = 32))]
    recovery_code: Option<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct RegenerateRecoveryCodesRequest {
    #[validate(length(min = 6, max = 12))]
    totp_code: String,
}

#[derive(Debug, Serialize)]
struct MfaStatusData {
    is_enabled: bool,
    enabled_at: Option<DateTime<Utc>>,
    recovery_codes_remaining: usize,
}

#[derive(Debug, Serialize)]
struct MfaSetupData {
    secret: String,
    otpauth_uri: String,
    issuer: &'static str,
    period_seconds: u64,
    digits: usize,
}

#[derive(Debug, Serialize)]
struct MfaRecoveryCodesData {
    is_enabled: bool,
    recovery_codes: Vec<String>,
}

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/auth/mfa/status", get(get_mfa_status))
        .route("/api/v1/auth/mfa/setup", post(setup_mfa))
        .route("/api/v1/auth/mfa/enable", post(enable_mfa))
        .route("/api/v1/auth/mfa/disable", post(disable_mfa))
        .route(
            "/api/v1/auth/mfa/recovery-codes/regenerate",
            post(regenerate_recovery_codes),
        )
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

async fn get_mfa_status(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    let row = sqlx::query(
        "SELECT is_enabled, enabled_at, recovery_codes_hashes FROM user_mfa WHERE user_id = $1",
    )
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    let status = match row {
        Some(row) => {
            let hashes: serde_json::Value = row
                .try_get("recovery_codes_hashes")
                .map_err(|error| ApiError::internal(meta, error))?;
            let count = hashes.as_array().map_or(0, Vec::len);
            MfaStatusData {
                is_enabled: row
                    .try_get("is_enabled")
                    .map_err(|error| ApiError::internal(meta, error))?,
                enabled_at: row
                    .try_get("enabled_at")
                    .map_err(|error| ApiError::internal(meta, error))?,
                recovery_codes_remaining: count,
            }
        }
        None => MfaStatusData {
            is_enabled: false,
            enabled_at: None,
            recovery_codes_remaining: 0,
        },
    };
    Ok(success(
        meta,
        StatusCode::OK,
        "MFA status retrieved successfully.",
        status,
    ))
}

async fn setup_mfa(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    let mut secret_bytes = [0_u8; 20];
    OsRng.fill_bytes(&mut secret_bytes);
    let secret = base32_encode(&secret_bytes);

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let existing = sqlx::query_scalar::<_, bool>(
        "SELECT is_enabled FROM user_mfa WHERE user_id = $1 FOR UPDATE",
    )
    .bind(auth.user_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    if existing == Some(true) {
        return Err(ApiError::conflict(meta));
    }

    let username = sqlx::query_scalar::<_, String>(
        "SELECT username FROM user_logins WHERE id = $1 AND cafe_id = $2",
    )
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::unauthenticated(meta))?;

    sqlx::query(
        r#"
        INSERT INTO user_mfa (user_id, totp_secret, is_enabled, recovery_codes_hashes, updated_at)
        VALUES ($1, $2, FALSE, '[]'::jsonb, NOW())
        ON CONFLICT (user_id)
        DO UPDATE SET
            totp_secret = EXCLUDED.totp_secret,
            is_enabled = FALSE,
            enabled_at = NULL,
            recovery_codes_hashes = '[]'::jsonb,
            updated_at = NOW()
        "#,
    )
    .bind(auth.user_id)
    .bind(&secret)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;

    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "auth.mfa_setup_initiated",
        "user_mfa",
        Some(auth.user_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    let otpauth_uri = format!(
        "otpauth://totp/CoozyPOS:{username}?secret={secret}&issuer=CoozyPOS&algorithm=SHA1&digits=6&period=30"
    );
    Ok(success(
        meta,
        StatusCode::OK,
        "MFA setup initialized. Verify a code from your authenticator app to enable it.",
        MfaSetupData {
            secret,
            otpauth_uri,
            issuer: "CoozyPOS",
            period_seconds: TOTP_PERIOD_SECONDS,
            digits: 6,
        },
    ))
}

async fn enable_mfa(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<EnableMfaRequest>,
) -> Result<Response, ApiError> {
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row =
        sqlx::query("SELECT totp_secret, is_enabled FROM user_mfa WHERE user_id = $1 FOR UPDATE")
            .bind(auth.user_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| {
                ApiError::validation(meta, "Call MFA setup before enabling.", "totp_code")
            })?;
    let is_enabled: bool = row
        .try_get("is_enabled")
        .map_err(|error| ApiError::internal(meta, error))?;
    if is_enabled {
        return Err(ApiError::conflict(meta));
    }
    let secret: String = row
        .try_get("totp_secret")
        .map_err(|error| ApiError::internal(meta, error))?;
    if !verify_totp_code(&secret, &request.totp_code, current_unix_seconds()) {
        return Err(ApiError::validation(
            meta,
            "Provided TOTP verification code is invalid.",
            "totp_code",
        ));
    }

    let (codes, hashes) = generate_recovery_codes();
    sqlx::query(
        r#"
        UPDATE user_mfa
        SET is_enabled = TRUE,
            recovery_codes_hashes = $1,
            enabled_at = NOW(),
            updated_at = NOW()
        WHERE user_id = $2
        "#,
    )
    .bind(serde_json::to_value(&hashes).map_err(|error| ApiError::internal(meta, error))?)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "auth.mfa_enabled",
        "user_mfa",
        Some(auth.user_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    Ok(success(
        meta,
        StatusCode::OK,
        "MFA enabled successfully. Store these recovery codes securely; they will not be shown again.",
        MfaRecoveryCodesData {
            is_enabled: true,
            recovery_codes: codes,
        },
    ))
}

async fn disable_mfa(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<DisableMfaRequest>,
) -> Result<Response, ApiError> {
    validate_payload(&request, meta)?;
    if request.totp_code.is_none() && request.recovery_code.is_none() {
        return Err(ApiError::validation(
            meta,
            "Provide either totp_code or recovery_code to disable MFA.",
            "totp_code",
        ));
    }
    let password_hash = sqlx::query_scalar::<_, String>(
        "SELECT password_hash FROM user_logins WHERE id = $1 AND cafe_id = $2",
    )
    .bind(auth.user_id)
    .bind(auth.cafe_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    .ok_or_else(|| ApiError::unauthenticated(meta))?;
    if !state
        .password_service()
        .verify_password_async(request.current_password.clone(), password_hash)
        .await
        .map_err(|error| ApiError::internal(meta, error))?
    {
        return Err(ApiError::invalid_current_password(meta));
    }

    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    verify_user_mfa_challenge_tx(
        &mut transaction,
        auth.user_id,
        request.totp_code.as_deref(),
        request.recovery_code.as_deref(),
        meta,
    )
    .await?;
    let deleted = sqlx::query("DELETE FROM user_mfa WHERE user_id = $1")
        .bind(auth.user_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    if deleted.rows_affected() == 0 {
        return Err(ApiError::conflict(meta));
    }
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "auth.mfa_disabled",
        "user_mfa",
        Some(auth.user_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    Ok(success(
        meta,
        StatusCode::OK,
        "MFA disabled successfully.",
        serde_json::json!({ "is_enabled": false }),
    ))
}

async fn regenerate_recovery_codes(
    State(state): State<AppState>,
    Extension(meta): Extension<RequestMeta>,
    Extension(auth): Extension<AuthContext>,
    Json(request): Json<RegenerateRecoveryCodesRequest>,
) -> Result<Response, ApiError> {
    validate_payload(&request, meta)?;
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;
    let row =
        sqlx::query("SELECT totp_secret, is_enabled FROM user_mfa WHERE user_id = $1 FOR UPDATE")
            .bind(auth.user_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?
            .ok_or_else(|| ApiError::conflict(meta))?;
    let is_enabled: bool = row
        .try_get("is_enabled")
        .map_err(|error| ApiError::internal(meta, error))?;
    if !is_enabled {
        return Err(ApiError::conflict(meta));
    }
    let secret: String = row
        .try_get("totp_secret")
        .map_err(|error| ApiError::internal(meta, error))?;
    if !verify_totp_code(&secret, &request.totp_code, current_unix_seconds()) {
        return Err(ApiError::mfa_required(meta));
    }
    let (codes, hashes) = generate_recovery_codes();
    sqlx::query(
        "UPDATE user_mfa SET recovery_codes_hashes = $1, updated_at = NOW() WHERE user_id = $2",
    )
    .bind(serde_json::to_value(&hashes).map_err(|error| ApiError::internal(meta, error))?)
    .bind(auth.user_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?;
    insert_audit_event(
        &mut transaction,
        auth.cafe_id,
        Some(auth.user_id),
        "auth.mfa_recovery_codes_rotated",
        "user_mfa",
        Some(auth.user_hash_id),
        meta,
    )
    .await?;
    transaction
        .commit()
        .await
        .map_err(|error| ApiError::internal(meta, error))?;

    Ok(success(
        meta,
        StatusCode::OK,
        "Recovery codes regenerated successfully. Store them securely; they will not be shown again.",
        MfaRecoveryCodesData {
            is_enabled: true,
            recovery_codes: codes,
        },
    ))
}

pub(super) async fn verify_user_mfa_challenge_tx(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: i64,
    totp_code: Option<&str>,
    recovery_code: Option<&str>,
    meta: RequestMeta,
) -> Result<(), ApiError> {
    let Some(row) = sqlx::query(
        "SELECT totp_secret, is_enabled, recovery_codes_hashes FROM user_mfa WHERE user_id = $1 FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| ApiError::internal(meta, error))?
    else {
        return Ok(());
    };
    let is_enabled: bool = row
        .try_get("is_enabled")
        .map_err(|error| ApiError::internal(meta, error))?;
    if !is_enabled {
        return Ok(());
    }
    let secret: String = row
        .try_get("totp_secret")
        .map_err(|error| ApiError::internal(meta, error))?;
    if let Some(code) = totp_code
        && !code.trim().is_empty()
    {
        if verify_totp_code(&secret, code, current_unix_seconds()) {
            return Ok(());
        }
        return Err(ApiError::mfa_required(meta));
    }
    if let Some(recovery) = recovery_code
        && !recovery.trim().is_empty()
    {
        let mut hashes: Vec<String> = serde_json::from_value(
            row.try_get::<serde_json::Value, _>("recovery_codes_hashes")
                .map_err(|error| ApiError::internal(meta, error))?,
        )
        .unwrap_or_default();
        let target_hash = hash_recovery_code(recovery);
        if let Some(idx) = hashes
            .iter()
            .position(|existing| constant_time_eq(existing.as_bytes(), target_hash.as_bytes()))
        {
            hashes.remove(idx);
            sqlx::query(
                "UPDATE user_mfa SET recovery_codes_hashes = $1, updated_at = NOW() WHERE user_id = $2",
            )
            .bind(serde_json::to_value(&hashes).map_err(|error| ApiError::internal(meta, error))?)
            .bind(user_id)
            .execute(&mut **transaction)
            .await
            .map_err(|error| ApiError::internal(meta, error))?;
            return Ok(());
        }
        return Err(ApiError::mfa_required(meta));
    }
    Err(ApiError::mfa_required(meta))
}

fn current_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn generate_recovery_codes() -> (Vec<String>, Vec<String>) {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut codes = Vec::with_capacity(RECOVERY_CODE_COUNT);
    let mut hashes = Vec::with_capacity(RECOVERY_CODE_COUNT);
    let mut buf = [0_u8; 8];
    for _ in 0..RECOVERY_CODE_COUNT {
        OsRng.fill_bytes(&mut buf);
        let mut raw = String::with_capacity(9);
        for (i, byte) in buf.iter().enumerate() {
            if i == 4 {
                raw.push('-');
            }
            let ch = ALPHABET[(*byte as usize) % ALPHABET.len()] as char;
            raw.push(ch);
        }
        hashes.push(hash_recovery_code(&raw));
        codes.push(raw);
    }
    (codes, hashes)
}

fn hash_recovery_code(raw: &str) -> String {
    let normalized: String = raw
        .trim()
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let digest = Sha256::digest(normalized.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub(super) fn base32_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut buffer: u32 = 0;
    let mut bits: u8 = 0;
    for &byte in data {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buffer >> bits) & 0x1f) as usize;
            out.push(ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}

pub(super) fn base32_decode(encoded: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits: u8 = 0;
    for ch in encoded.trim().bytes() {
        if ch == b'=' || ch == b' ' || ch == b'-' {
            continue;
        }
        let val = match ch.to_ascii_uppercase() {
            b'A'..=b'Z' => ch.to_ascii_uppercase() - b'A',
            b'2'..=b'7' => 26 + (ch - b'2'),
            _ => return None,
        };
        buffer = (buffer << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0_u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let offset = i * 4;
            *word = u32::from_be_bytes([
                chunk[offset],
                chunk[offset + 1],
                chunk[offset + 2],
                chunk[offset + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999_u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1_u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc_u32),
                _ => (b ^ c ^ d, 0xca62_c1d6_u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut digest = [0_u8; 20];
    for (i, word) in [h0, h1, h2, h3, h4].iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut normalized_key = [0_u8; 64];
    if key.len() > 64 {
        let hashed = sha1_digest(key);
        normalized_key[..20].copy_from_slice(&hashed);
    } else {
        normalized_key[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36_u8; 64];
    let mut opad = [0x5c_u8; 64];
    for i in 0..64 {
        ipad[i] ^= normalized_key[i];
        opad[i] ^= normalized_key[i];
    }
    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(message);
    let inner_hash = sha1_digest(&inner);

    let mut outer = Vec::with_capacity(64 + 20);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    sha1_digest(&outer)
}

pub(super) fn totp_at_counter(secret: &[u8], counter: u64) -> String {
    let digest = hmac_sha1(secret, &counter.to_be_bytes());
    let offset = (digest[19] & 0x0f) as usize;
    let bin = ((u32::from(digest[offset]) & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    format!("{:06}", bin % 1_000_000)
}

pub(super) fn verify_totp_code(secret_b32: &str, code: &str, unix_seconds: u64) -> bool {
    let trimmed = code.trim();
    if trimmed.len() != 6 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some(secret) = base32_decode(secret_b32) else {
        return false;
    };
    let current_step = (unix_seconds / TOTP_PERIOD_SECONDS) as i64;
    let mut matched = false;
    for offset in -TOTP_SKEW_STEPS..=TOTP_SKEW_STEPS {
        if let Ok(step) = u64::try_from(current_step + offset) {
            let expected = totp_at_counter(&secret, step);
            if constant_time_eq(trimmed.as_bytes(), expected.as_bytes()) {
                matched = true;
            }
        }
    }
    matched
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::{
        base32_decode, base32_encode, hmac_sha1, sha1_digest, totp_at_counter, verify_totp_code,
    };

    #[test]
    fn sha1_and_hmac_sha1_match_standard_vectors() {
        let digest = sha1_digest(b"abc");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");

        let mac = hmac_sha1(b"Jefe", b"what do ya want for nothing?");
        let mac_hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(mac_hex, "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
    }

    #[test]
    fn base32_round_trips_and_rfc6238_totp_verifies() {
        let raw = b"12345678901234567890";
        let encoded = base32_encode(raw);
        assert_eq!(encoded, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(base32_decode(&encoded).unwrap(), raw);

        // RFC 6238 SHA1 test vector at T = 59s -> counter = 1 -> 94287082 (6 digits: 287082)
        assert_eq!(totp_at_counter(raw, 1), "287082");
        assert!(verify_totp_code(&encoded, "287082", 59));
        assert!(verify_totp_code(&encoded, "287082", 89)); // +1 skew window
        assert!(!verify_totp_code(&encoded, "287082", 180));
        assert!(!verify_totp_code(&encoded, "000000", 59));
    }
}
