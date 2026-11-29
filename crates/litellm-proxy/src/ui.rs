//! Embedded admin dashboard: the shell (`ui.html`) plus a TypeScript
//! frontend (`ui/`, bundled by esbuild into `ui-assets/`) served at `/ui`.
//! The shell holds no data; every value is fetched from the existing admin
//! APIs, which require the master key.

use axum::response::IntoResponse;

const UI_HTML: &str = include_str!("ui.html");
const APP_JS: &str = include_str!("ui-assets/app.js");
const APP_CSS: &str = include_str!("ui-assets/app.css");

pub fn dashboard() -> axum::response::Response {
    (
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
        UI_HTML,
    )
        .into_response()
}

pub fn app_js() -> axum::response::Response {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/javascript; charset=utf-8",
        )],
        APP_JS,
    )
        .into_response()
}

pub fn app_css() -> axum::response::Response {
    (
        [(axum::http::header::CONTENT_TYPE, "text/css; charset=utf-8")],
        APP_CSS,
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
    fn shell_contains_no_secrets_and_is_complete() {
        assert!(UI_HTML.contains("<!DOCTYPE html>"));
        assert!(UI_HTML.contains("</html>"));
        assert!(!UI_HTML.contains("sk-master"), "no key material");
    }

    #[test]
    fn bundle_is_built_and_data_driven() {
        assert!(!APP_JS.is_empty(), "app.js bundle must be committed");
        assert!(APP_JS.contains("/global/spend"), "bundle must call the spend API");
        assert!(APP_JS.contains("/key/info"), "bundle must call the keys API");
        assert!(APP_JS.contains("chat/completions"), "playground must call chat");
        assert!(!APP_JS.contains("sk-master"), "no key material in bundle");
        assert!(!APP_CSS.is_empty(), "app.css bundle must be committed");
    }
}
