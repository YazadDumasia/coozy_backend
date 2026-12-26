use std::str::FromStr;

use rust_decimal::Decimal;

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

#[cfg(test)]
mod tests {
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use uuid::Uuid;

    use super::{
        snake_to_camel_key, trim_non_empty, validate_https_url, validate_non_negative_decimal,
        validate_positive_decimal,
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
}
