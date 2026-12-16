//! Errors as JSON responses.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use cadence_core::Error;
use serde_json::json;

/// An error that is returned to the HTTP client as `{"error": {"code", "message"}}`.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_input", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", message)
    }

    pub fn too_many_requests(message: impl Into<String>) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", message)
    }
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        let status = match &error {
            Error::Unauthenticated => StatusCode::UNAUTHORIZED,
            Error::PermissionDenied(_) => StatusCode::FORBIDDEN,
            Error::NotFound(_) => StatusCode::NOT_FOUND,
            Error::Conflict(_) => StatusCode::CONFLICT,
            Error::InvalidInput(_) | Error::Config(_) => StatusCode::BAD_REQUEST,
            Error::Proxy(_) | Error::Network(_) | Error::Provider { .. } => StatusCode::BAD_GATEWAY,
            Error::Service(_) | Error::TeamSpeak(_) => StatusCode::SERVICE_UNAVAILABLE,
            Error::Storage(_) | Error::Audio(_) | Error::Internal(_) | Error::Io(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        let code = match &error {
            Error::Unauthenticated => "unauthenticated",
            Error::PermissionDenied(_) => "forbidden",
            Error::NotFound(_) => "not_found",
            Error::Conflict(_) => "conflict",
            Error::InvalidInput(_) => "invalid_input",
            Error::Config(_) => "config",
            Error::Proxy(_) => "proxy",
            Error::Network(_) => "network",
            Error::Provider { .. } => "provider",
            Error::Service(_) => "unavailable",
            Error::TeamSpeak(_) => "teamspeak",
            Error::Storage(_) => "storage",
            Error::Audio(_) => "audio",
            Error::Internal(_) => "internal",
            Error::Io(_) => "io",
        };
        if status.is_server_error() {
            tracing::warn!(target: "cadence::server", "request failed: {error}");
        }
        Self {
            status,
            code,
            message: error.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = json!({ "error": { "code": self.code, "message": self.message } });
        (self.status, Json(body)).into_response()
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_status_codes() {
        let cases = [
            (Error::Unauthenticated, StatusCode::UNAUTHORIZED),
            (
                Error::PermissionDenied("no".into()),
                StatusCode::FORBIDDEN,
            ),
            (Error::NotFound("x".into()), StatusCode::NOT_FOUND),
            (Error::Conflict("x".into()), StatusCode::CONFLICT),
            (Error::InvalidInput("x".into()), StatusCode::BAD_REQUEST),
            (Error::Network("x".into()), StatusCode::BAD_GATEWAY),
            (Error::TeamSpeak("x".into()), StatusCode::SERVICE_UNAVAILABLE),
            (Error::Storage("x".into()), StatusCode::INTERNAL_SERVER_ERROR),
        ];
        for (error, status) in cases {
            assert_eq!(ApiError::from(error).status, status);
        }
    }
}
