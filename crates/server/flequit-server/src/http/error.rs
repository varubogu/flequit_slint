use std::time::Duration;

use axum::Json;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use flequit_sync::api::Failure;

use crate::store::StoreError;

/// 失敗の応答（`api.md` §4 のコード）
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    retry_after: Option<Duration>,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            retry_after: None,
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

    /// 今は受けられない。`retry_after` だけ待ってもらう
    pub fn unavailable(retry_after: Duration) -> Self {
        Self {
            retry_after: Some(retry_after),
            ..Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "GENERAL_006",
                "the server is busy",
            )
        }
    }

    /// ブラウザが見ていた版を、サーバが知らない
    pub fn unknown_version() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "SYNC_010",
            "the server does not know the version the change is based on",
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
            StoreError::OtherMode => Self::new(StatusCode::CONFLICT, "SYNC_005", message),
            StoreError::OldKey => Self::new(StatusCode::CONFLICT, "SYNC_006", message),
            StoreError::BadCredentials => Self::unauthorized(),
            StoreError::TokenReused => Self::new(StatusCode::UNAUTHORIZED, "AUTH_003", message),
            StoreError::DeviceNotApproved => Self::new(StatusCode::FORBIDDEN, "AUTH_004", message),
            StoreError::NotDelegated => Self::new(StatusCode::FORBIDDEN, "AUTH_006", message),
            StoreError::NotAWriter => Self::new(StatusCode::FORBIDDEN, "SYNC_004", message),
            StoreError::OverLimit => Self::new(StatusCode::FORBIDDEN, "SYNC_009", message),
            StoreError::AlreadyInUse(_) => Self::new(StatusCode::CONFLICT, "AUTH_005", message),
            StoreError::TooManyAttempts(_) => {
                Self::new(StatusCode::TOO_MANY_REQUESTS, "GENERAL_005", message)
            }
            StoreError::NotReady(_)
            | StoreError::Configuration(_)
            | StoreError::Corrupt(_)
            | StoreError::Database(_) => {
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

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let wait = self
            .retry_after
            .map(|wait| [(header::RETRY_AFTER, wait.as_secs().to_string())]);
        (
            self.status,
            wait,
            Json(Failure::new(self.code, self.message)),
        )
            .into_response()
    }
}
