use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Clone, Copy)]
pub struct RequestMeta {
    pub transaction_id: Uuid,
}

#[derive(Debug, Clone, Copy)]
pub struct FailureCode(pub &'static str);

#[derive(Debug, Clone, Copy)]
pub enum ErrorKind {
    Validation,
    Unauthenticated,
    InvalidCredentials,
    InvalidCurrentPassword,
    Forbidden,
    NotFound,
    Conflict,
    IdempotencyConflict,
    InsufficientStock,
    MfaRequired,
    RateLimited,
    PayloadTooLarge,
    ServiceUnavailable,
    Internal,
}

impl ErrorKind {
    fn status(self) -> StatusCode {
        match self {
            Self::Validation | Self::InsufficientStock | Self::InvalidCurrentPassword => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            Self::Unauthenticated | Self::InvalidCredentials | Self::MfaRequired => {
                StatusCode::UNAUTHORIZED
            }
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Conflict | Self::IdempotencyConflict => StatusCode::CONFLICT,
            Self::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::ServiceUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::Validation => "VALIDATION_FAILED",
            Self::Unauthenticated => "UNAUTHENTICATED",
            Self::InvalidCredentials => "INVALID_CREDENTIALS",
            Self::InvalidCurrentPassword => "INVALID_CURRENT_PASSWORD",
            Self::Forbidden => "FORBIDDEN",
            Self::NotFound => "RESOURCE_NOT_FOUND",
            Self::Conflict => "CONFLICT_STATE",
            Self::IdempotencyConflict => "IDEMPOTENCY_CONFLICT",
            Self::InsufficientStock => "INSUFFICIENT_STOCK",
            Self::MfaRequired => "MFA_REQUIRED",
            Self::RateLimited => "RATE_LIMITED",
            Self::PayloadTooLarge => "PAYLOAD_TOO_LARGE",
            Self::ServiceUnavailable => "SERVICE_UNAVAILABLE",
            Self::Internal => "INTERNAL_SERVER_ERROR",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct FieldError {
    pub field: String,
    pub reason: String,
}

#[derive(Debug)]
pub struct ApiError {
    kind: ErrorKind,
    message: String,
    fields: Vec<FieldError>,
    meta: RequestMeta,
}

#[derive(Serialize)]
struct ErrorEnvelope {
    success: bool,
    transaction_id: Uuid,
    timestamp: DateTime<Utc>,
    error: ErrorBody,
}

#[derive(Serialize)]
struct ErrorBody {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    field_errors: Vec<FieldError>,
}

impl ApiError {
    pub(crate) fn is_transient_or_internal(&self) -> bool {
        matches!(
            self.kind,
            ErrorKind::Internal | ErrorKind::ServiceUnavailable
        )
    }

    pub(crate) fn sync_failure(&self) -> (&'static str, &'static str) {
        match self.kind {
            ErrorKind::Validation | ErrorKind::InsufficientStock => (
                "VALIDATION_FAILED",
                "The queued mutation failed validation.",
            ),
            ErrorKind::Conflict | ErrorKind::IdempotencyConflict => (
                "CONFLICT_STATE",
                "The queued mutation conflicts with server state.",
            ),
            ErrorKind::NotFound => ("RESOURCE_NOT_FOUND", "A referenced resource was not found."),
            ErrorKind::Forbidden => (
                "FORBIDDEN",
                "The caller is not allowed to apply this mutation.",
            ),
            ErrorKind::ServiceUnavailable => (
                "SERVICE_UNAVAILABLE",
                "The server is temporarily unable to apply this mutation.",
            ),
            _ => (
                "SYNC_APPLY_FAILED",
                "The server could not apply this mutation. Retry or reconcile it.",
            ),
        }
    }

    pub fn validation(meta: RequestMeta, message: &'static str, field: &'static str) -> Self {
        Self {
            kind: ErrorKind::Validation,
            message: message.to_owned(),
            fields: vec![FieldError {
                field: field.to_owned(),
                reason: message.to_owned(),
            }],
            meta,
        }
    }

    pub fn validation_fields(meta: RequestMeta, fields: Vec<FieldError>) -> Self {
        Self {
            kind: ErrorKind::Validation,
            message: "Request validation failed.".to_owned(),
            fields,
            meta,
        }
    }

    pub fn unauthenticated(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::Unauthenticated,
            message: "Authentication credentials are missing or invalid.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn invalid_credentials(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::InvalidCredentials,
            message: "The username or password provided is incorrect.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn invalid_current_password(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::InvalidCurrentPassword,
            message: "The current password provided does not match our records.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn mfa_required(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::MfaRequired,
            message: "Multi-factor authentication verification code is required or invalid."
                .to_owned(),
            fields: vec![FieldError {
                field: "totp_code".to_owned(),
                reason: "mfa_required".to_owned(),
            }],
            meta,
        }
    }

    pub fn forbidden(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::Forbidden,
            message: "You do not have permission to perform this operation.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn conflict(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::Conflict,
            message: "The operation conflicts with the current resource state.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn malformed_request(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::Validation,
            message: "The request body is malformed or has an unsupported content type.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn service_unavailable(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::ServiceUnavailable,
            message: "The service is temporarily unavailable.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn not_found(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::NotFound,
            message: "The requested resource was not found.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn payload_too_large(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::PayloadTooLarge,
            message: "The request body exceeds the allowed size.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn insufficient_stock(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::InsufficientStock,
            message: "The requested quantity is not available in stock.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn rate_limited(meta: RequestMeta) -> Self {
        Self {
            kind: ErrorKind::RateLimited,
            message: "The request rate limit has been exceeded.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }

    pub fn dependency_unavailable(meta: RequestMeta, error: impl std::fmt::Display) -> Self {
        tracing::error!(
            transaction_id = %meta.transaction_id,
            error_type = std::any::type_name_of_val(&error),
            "readiness dependency check failed"
        );
        Self::service_unavailable(meta)
    }

    pub fn internal(meta: RequestMeta, error: impl std::fmt::Display) -> Self {
        tracing::error!(
            transaction_id = %meta.transaction_id,
            error_type = std::any::type_name_of_val(&error),
            "request failed due to an internal error"
        );
        Self {
            kind: ErrorKind::Internal,
            message: "An unexpected error occurred.".to_owned(),
            fields: Vec::new(),
            meta,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.kind.status();
        let transaction_id = self.meta.transaction_id;
        let envelope = ErrorEnvelope {
            success: false,
            transaction_id,
            timestamp: Utc::now(),
            error: ErrorBody {
                code: self.kind.code(),
                message: self.message,
                field_errors: self.fields,
            },
        };
        let mut response = (status, Json(envelope)).into_response();
        response
            .extensions_mut()
            .insert(FailureCode(self.kind.code()));
        if let Ok(value) = HeaderValue::from_str(&transaction_id.to_string()) {
            response
                .headers_mut()
                .insert(header::HeaderName::from_static("x-transaction-id"), value);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::to_bytes, response::IntoResponse};
    use serde_json::Value;
    use uuid::Uuid;

    use super::{ApiError, FailureCode, RequestMeta};

    #[tokio::test]
    async fn validation_error_uses_safe_standard_envelope() {
        let transaction_id = Uuid::new_v4();
        let response = ApiError::validation(
            RequestMeta { transaction_id },
            "X-Transaction-ID must contain a UUIDv4.",
            "X-Transaction-ID",
        )
        .into_response();
        assert_eq!(
            response
                .extensions()
                .get::<FailureCode>()
                .map(|code| code.0),
            Some("VALIDATION_FAILED")
        );

        assert_eq!(
            response.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            response
                .headers()
                .get("x-transaction-id")
                .and_then(|value| value.to_str().ok()),
            Some(transaction_id.to_string().as_str())
        );
        let body = to_bytes(response.into_body(), 4096)
            .await
            .expect("small error response should be readable");
        let value: Value = serde_json::from_slice(&body).expect("error body should be JSON");
        assert_eq!(value["success"], false);
        assert_eq!(value["transaction_id"], transaction_id.to_string());
        assert_eq!(value["error"]["code"], "VALIDATION_FAILED");
        assert_eq!(
            value["error"]["field_errors"][0]["field"],
            "X-Transaction-ID"
        );
        assert_eq!(
            value["error"]["message"],
            "X-Transaction-ID must contain a UUIDv4."
        );
    }
}
