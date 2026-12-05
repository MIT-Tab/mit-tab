//! Shared HTTP response builders and structured internal error logging.

use std::fmt::Display;

use axum::{
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

/// Records an unexpected internal error to stderr without leaking internals in HTTP responses.
pub fn log_internal_error(context: &str, error: &dyn Display) {
    eprintln!("MIT-Tab internal error [{context}]: {error}");
}

/// Logs an internal error and returns the standard 503 response.
#[allow(dead_code)]
pub fn unavailable_with(context: &str, error: impl Display) -> Response {
    log_internal_error(context, &error);
    unavailable()
}

pub fn private(response: impl IntoResponse) -> Response {
    let mut response = response.into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

pub fn unavailable() -> Response {
    private((
        StatusCode::SERVICE_UNAVAILABLE,
        "Unable to complete this request.",
    ))
}

pub fn not_found(message: &'static str) -> Response {
    private((StatusCode::NOT_FOUND, message))
}

pub fn csrf_failed() -> Response {
    private((StatusCode::FORBIDDEN, "CSRF verification failed."))
}

/// Unified HTTP error type for handlers returning `Result<Response, AppError>`.
#[allow(dead_code)]
pub enum AppError {
    Database {
        context: &'static str,
        source: sqlx::Error,
    },
    Unavailable(&'static str),
    Forbidden(&'static str),
    NotFound(&'static str),
    Conflict(&'static str),
}

impl AppError {
    #[allow(dead_code)]
    pub fn database(context: &'static str, source: sqlx::Error) -> Self {
        Self::Database { context, source }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            Self::Database { context, source } => {
                log_internal_error(context, &source);
                unavailable()
            }
            Self::Unavailable(context) => {
                eprintln!("MIT-Tab service unavailable [{context}]");
                unavailable()
            }
            Self::Forbidden(message) => private((StatusCode::FORBIDDEN, message)),
            Self::NotFound(message) => not_found(message),
            Self::Conflict(message) => private((StatusCode::CONFLICT, message)),
        }
    }
}
