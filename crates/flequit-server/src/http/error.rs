use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::store::StoreError;

/// 失敗の応答（`api.md` §4 のコード）
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub fn invalid(status: StatusCode, message: impl Into<String>) -> Self {
        Self::new(status, "GENERAL_002", message)
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::invalid(StatusCode::BAD_REQUEST, message)
    }

    pub fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "AUTH_001",
            StoreError::BadCredentials.to_string(),
        )
    }

    pub fn expired() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "AUTH_002",
            "the access token has expired",
        )
    }
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        let message = error.to_string();
        match error {
            StoreError::NotFound => Self::new(StatusCode::NOT_FOUND, "GENERAL_003", message),
            StoreError::NotAllowed(_) => Self::new(StatusCode::FORBIDDEN, "GENERAL_004", message),
            StoreError::Invalid(_) => Self::bad_request(message),
            StoreError::StaleAccess => Self::new(StatusCode::CONFLICT, "SYNC_007", message),
            StoreError::BadCredentials => Self::unauthorized(),
            StoreError::TokenReused => Self::new(StatusCode::UNAUTHORIZED, "AUTH_003", message),
            StoreError::DeviceNotApproved => Self::new(StatusCode::FORBIDDEN, "AUTH_004", message),
            StoreError::AlreadyInUse(_) => Self::new(StatusCode::CONFLICT, "AUTH_005", message),
            StoreError::TooManyAttempts(_) => {
                Self::new(StatusCode::TOO_MANY_REQUESTS, "GENERAL_005", message)
            }
            StoreError::Configuration(_) | StoreError::Corrupt(_) | StoreError::Database(_) => {
                // 詳しい理由は運営者だけに見せる
                tracing::error!(%message, "request failed");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "GENERAL_001",
                    "internal server error",
                )
            }
        }
    }
}

#[derive(Serialize)]
struct Failure {
    status: &'static str,
    error: Detail,
}

#[derive(Serialize)]
struct Detail {
    code: &'static str,
    message: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let error = Detail {
            code: self.code,
            message: self.message,
        };
        let failure = Failure {
            status: "error",
            error,
        };
        (self.status, Json(failure)).into_response()
    }
}
