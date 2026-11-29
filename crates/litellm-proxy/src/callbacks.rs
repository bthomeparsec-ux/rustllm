//! Callback webhooks (litellm's `callbacks` setting): every completed
//! request is POSTed as JSON to each configured URL, fire-and-forget with
//! a short timeout so a slow or dead webhook never blocks the proxy path.

use serde_json::json;

pub fn fire_callbacks(urls: &[String], log: &crate::logs::RequestLog) {
    if urls.is_empty() {
        return;
    }
    let payload = json!({
        "event": if log.status == 200 { "completion" } else { "completion_error" },
        "request_id": log.request_id,
        "timestamp": log.timestamp,
        "key": log.key,
        "key_alias": log.key_alias,
        "model": log.model,
        "prompt_tokens": log.prompt_tokens,
        "completion_tokens": log.completion_tokens,
        "cost": log.cost,
        "status": log.status,
        "duration_ms": log.duration_ms,
        "stream": log.stream,
    });
    let body = payload.to_string();
    for url in urls {
        let url = url.clone();
        let body = body.clone();
        tokio::spawn(async move {
            let client = litellm_providers::shared_client();
            let _ = client
                .post(&url)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await;
        });
    }
}
