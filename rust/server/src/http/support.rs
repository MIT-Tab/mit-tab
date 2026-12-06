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
