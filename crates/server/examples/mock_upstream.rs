//! Minimal OpenAI-compatible mock upstream for benchmarking.
//! Returns a fixed chat completion with a small sleep if MODEL_SLOW_MS is set.

use axum::routing::post;
use axum::Json;
use serde_json::{json, Value};
use std::time::Duration;

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(9100);
    let slow_ms: u64 = std::env::var("MODEL_SLOW_MS")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        post(move |Json(_body): Json<Value>| async move {
            if slow_ms > 0 {
                tokio::time::sleep(Duration::from_millis(slow_ms)).await;
            }
            Json(json!({
                "id": "chatcmpl-bench",
                "object": "chat.completion",
                "created": 1730000000,
                "model": "bench-model",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "The quick brown fox jumps over the lazy dog. ".repeat(20)},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 42, "completion_tokens": 137, "total_tokens": 179}
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    println!("mock upstream on 127.0.0.1:{port}");
    axum::serve(listener, app).await.unwrap();
}
