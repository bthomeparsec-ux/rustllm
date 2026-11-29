//! Embedded admin dashboard: a single-file HTML app served at `/ui`.
//! The shell itself contains no sensitive data; every value is fetched from
//! the existing admin APIs, which require the master key.

use axum::response::IntoResponse;

const UI_HTML: &str = include_str!("ui.html");

pub fn dashboard() -> axum::response::Response {
    (
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
        UI_HTML,
    )
        .into_response()
}

pub fn redirect_to_ui() -> axum::response::Response {
    (
        [(axum::http::header::LOCATION, "/ui")],
        axum::http::StatusCode::FOUND,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_shell_contains_no_secrets_and_is_complete() {
        assert!(UI_HTML.contains("<!DOCTYPE html>"));
        assert!(UI_HTML.contains("</html>"));
        assert!(!UI_HTML.contains("sk-master"), "no key material");
    }
}
