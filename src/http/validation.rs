use std::str::FromStr;

use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::error::{ApiError, RequestMeta};

#[allow(dead_code)]
pub(super) const MAX_MONEY_DECIMAL_STR: &str = "9999999999.99";

#[allow(dead_code)]
pub(super) fn max_money_decimal() -> Decimal {
    Decimal::from_str(MAX_MONEY_DECIMAL_STR).expect("MAX_MONEY_DECIMAL_STR is valid")
}

#[allow(dead_code)]
pub(super) fn validate_non_negative_decimal(
    meta: RequestMeta,
    field: &'static str,
    value: Decimal,
) -> Result<(), ApiError> {
    if value < Decimal::ZERO || value > max_money_decimal() {
        return Err(ApiError::validation(
            meta,
            "Value must be between 0 and 9999999999.99.",
            field,
        ));
    }
    Ok(())
}

#[allow(dead_code)]
pub(super) fn validate_positive_decimal(
    meta: RequestMeta,
    field: &'static str,
    value: Decimal,
) -> Result<(), ApiError> {
    if value <= Decimal::ZERO || value > max_money_decimal() {
        return Err(ApiError::validation(
            meta,
            "Value must be greater than 0 and at most 9999999999.99.",
            field,
        ));
    }
    Ok(())
}

pub(super) fn trim_non_empty(
    meta: RequestMeta,
    field: &'static str,
    value: &str,
    max_len: usize,
) -> Result<String, ApiError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ApiError::validation(
            meta,
            "Value must not be empty.",
            field,
        ));
    }
    if trimmed.chars().count() > max_len {
        return Err(ApiError::validation(
            meta,
            "Value exceeds the maximum allowed length.",
            field,
        ));
    }
    Ok(trimmed.to_owned())
}

#[allow(dead_code)]
pub(super) fn validate_https_url(
    meta: RequestMeta,
    field: &'static str,
    raw: &str,
    max_len: usize,
) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(ApiError::validation(
            meta,
            "URL must be non-empty and within the maximum allowed length.",
            field,
        ));
    }
    if !trimmed.starts_with("https://") {
        return Err(ApiError::validation(
            meta,
            "URL must use the https:// scheme.",
            field,
        ));
    }
    let after_scheme = &trimmed["https://".len()..];
    let host = after_scheme.split('/').next().unwrap_or("");
    if host.is_empty()
        || trimmed.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>' | '`')
        })
    {
        return Err(ApiError::validation(
            meta,
            "URL contains invalid host or characters.",
            field,
        ));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn snake_to_camel_key(key: &str) -> String {
    let mut result = String::with_capacity(key.len());
    let mut upper_next = false;
    for ch in key.chars() {
        if ch == '_' {
            upper_next = true;
        } else if upper_next {
            for upper in ch.to_uppercase() {
                result.push(upper);
            }
            upper_next = false;
        } else {
            result.push(ch);
        }
    }
    result
}

/// Parses an optional quantity JSON value (text, integer, or decimal) into normalized text.
pub(super) fn parse_optional_quantity_value(value: &Value) -> Result<Option<String>, &'static str> {
    match value {
        Value::Null => Ok(None),
        Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else if trimmed.chars().count() > 50 {
                Err("quantity must contain at most 50 characters.")
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                if i < 0 {
                    return Err("quantity must be non-negative.");
                }
                Ok(Some(i.to_string()))
            } else if let Some(u) = num.as_u64() {
                Ok(Some(u.to_string()))
            } else if let Some(f) = num.as_f64() {
                if !f.is_finite() || f < 0.0 {
                    return Err("quantity must be a finite non-negative number.");
                }
                Decimal::from_f64_retain(f)
                    .map(|d| Some(d.normalize().to_string()))
                    .ok_or("quantity must be a valid non-negative number or text.")
            } else {
                Err("quantity must be a valid non-negative number or text.")
            }
        }
        _ => Err("quantity must be a non-negative number or text."),
    }
}

/// Deserializes an optional menu/variation `quantity` field accepting either string or number.
pub(super) fn deserialize_optional_quantity_text<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        None => Ok(None),
        Some(raw) => parse_optional_quantity_value(&raw).map_err(serde::de::Error::custom),
    }
}

/// Extracts an optional text quantity from a flexible sync JSON payload.
pub(super) fn json_quantity_text(payload: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| payload.get(*key))
        .and_then(|val| parse_optional_quantity_value(val).ok().flatten())
}

/// Defaults missing quantity to `"1"` when the purchase unit is `"unit"` (case-insensitive).
pub(super) fn resolve_quantity_with_unit(
    quantity: Option<String>,
    purchase_unit: Option<&str>,
) -> Option<String> {
    let cleaned = quantity
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if cleaned.is_some() {
        return cleaned;
    }
    if purchase_unit
        .map(str::trim)
        .is_some_and(|u| u.eq_ignore_ascii_case("unit"))
    {
        return Some("1".to_owned());
    }
    None
}

/// Validates an optional `food_type` string, allowing arbitrary non-empty labels up to 50 chars.
pub(super) fn validate_food_type(
    meta: RequestMeta,
    field: &'static str,
    raw: Option<&str>,
) -> Result<Option<String>, ApiError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 50 {
        return Err(ApiError::validation(
            meta,
            "food_type must contain 1 to 50 characters.",
            field,
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Validates optional `duration_seconds` in the `0..=59` remainder-second range.
pub(super) fn validate_duration_seconds(
    meta: RequestMeta,
    field: &'static str,
    raw: Option<i32>,
) -> Result<Option<i32>, ApiError> {
    if let Some(secs) = raw
        && !(0..60).contains(&secs)
    {
        return Err(ApiError::validation(
            meta,
            "duration_seconds must be between 0 and 59.",
            field,
        ));
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use uuid::Uuid;

    use super::{
        parse_optional_quantity_value, resolve_quantity_with_unit, snake_to_camel_key,
        trim_non_empty, validate_duration_seconds, validate_food_type, validate_https_url,
        validate_non_negative_decimal, validate_positive_decimal,
    };
    use crate::error::RequestMeta;

    fn meta() -> RequestMeta {
        RequestMeta {
            transaction_id: Uuid::new_v4(),
        }
    }

    #[test]
    fn decimal_bounds_accept_valid_and_reject_out_of_range() {
        assert!(validate_non_negative_decimal(meta(), "price", Decimal::ZERO).is_ok());
        assert!(
            validate_non_negative_decimal(
                meta(),
                "price",
                Decimal::from_str("9999999999.99").unwrap()
            )
            .is_ok()
        );
        assert!(
            validate_non_negative_decimal(meta(), "price", Decimal::from_str("-0.01").unwrap())
                .is_err()
        );
        assert!(
            validate_non_negative_decimal(
                meta(),
                "price",
                Decimal::from_str("10000000000.00").unwrap()
            )
            .is_err()
        );
        assert!(validate_positive_decimal(meta(), "amount", Decimal::ZERO).is_err());
        assert!(
            validate_positive_decimal(meta(), "amount", Decimal::from_str("0.01").unwrap()).is_ok()
        );
    }

    #[test]
    fn trim_non_empty_rejects_whitespace_and_overlong() {
        assert_eq!(
            trim_non_empty(meta(), "name", "  Cafe  ", 10).unwrap(),
            "Cafe"
        );
        assert!(trim_non_empty(meta(), "name", "   ", 10).is_err());
        assert!(trim_non_empty(meta(), "name", "abcdefghijk", 10).is_err());
    }

    #[test]
    fn https_url_validation_rejects_insecure_and_malformed_values() {
        assert_eq!(
            validate_https_url(meta(), "avatar_url", "https://cdn.example.com/a.png", 256).unwrap(),
            "https://cdn.example.com/a.png"
        );
        assert!(
            validate_https_url(meta(), "avatar_url", "http://cdn.example.com/a.png", 256).is_err()
        );
        assert!(validate_https_url(meta(), "avatar_url", "https://", 256).is_err());
        assert!(validate_https_url(meta(), "avatar_url", "https://example.com/a\"b", 256).is_err());
        assert!(validate_https_url(meta(), "avatar_url", "https://example.com/a\nb", 256).is_err());
    }

    #[test]
    fn snake_to_camel_converts_snapshot_keys() {
        assert_eq!(snake_to_camel_key("hash_id"), "hashId");
        assert_eq!(snake_to_camel_key("table_label"), "tableLabel");
        assert_eq!(snake_to_camel_key("is_today_available"), "isTodayAvailable");
        assert_eq!(snake_to_camel_key("id"), "id");
    }

    #[test]
    fn quantity_and_duration_helpers_handle_text_and_numeric_inputs() {
        use serde_json::json;

        assert_eq!(
            parse_optional_quantity_value(&json!(1)).unwrap().as_deref(),
            Some("1")
        );
        assert_eq!(
            parse_optional_quantity_value(&json!(0.5))
                .unwrap()
                .as_deref(),
            Some("0.5")
        );
        assert_eq!(
            parse_optional_quantity_value(&json!(" 250 "))
                .unwrap()
                .as_deref(),
            Some("250")
        );
        assert_eq!(parse_optional_quantity_value(&json!("   ")).unwrap(), None);
        assert!(parse_optional_quantity_value(&json!(-1)).is_err());

        assert_eq!(
            resolve_quantity_with_unit(None, Some("Unit")).as_deref(),
            Some("1")
        );
        assert_eq!(resolve_quantity_with_unit(None, Some("ml")), None);
        assert_eq!(
            validate_food_type(meta(), "food_type", Some("Vegetarian"))
                .unwrap()
                .as_deref(),
            Some("Vegetarian")
        );
        assert!(validate_food_type(meta(), "food_type", Some("  ")).is_err());
        assert_eq!(
            validate_duration_seconds(meta(), "duration_seconds", Some(45)).unwrap(),
            Some(45)
        );
        assert!(validate_duration_seconds(meta(), "duration_seconds", Some(60)).is_err());
    }
}
