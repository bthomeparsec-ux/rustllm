use axum::body::Body;
use http_body_util::BodyExt;
use rustllm_proxy::routes::build_app;
use rustllm_proxy::{load_state_from_yaml, SharedState};
use serde_json::{json, Value};
use tower::ServiceExt;

const CONFIG: &str = r#"
model_list:
  - model_name: gpt-4o
    rustllm_params:
      model: openai/gpt-4o
      api_base: __UPSTREAM__
      api_key: test-key
  - model_name: streaming-model
    rustllm_params:
      model: openai/streaming-model
      api_base: __UPSTREAM__
      api_key: test-key
  - model_name: slow-model
    rustllm_params:
      model: openai/slow-model
      api_base: __UPSTREAM__
      api_key: test-key

rustllm_settings:
  num_retries: 1
  request_timeout_ms: 5000

general_settings:
  master_key: sk-master-test
"#;

async fn spawn_mock_upstream() -> String {
    let app = axum::Router::new()
        .route(
        "/v1/batches",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            axum::Json(json!({
                "id": "batch_1",
                "object": "batch",
                "status": "queued",
                "model": body["model"],
            }))
        }),
    )
        .route(
        "/v1/files",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            axum::Json(json!({
                "id": "file_1",
                "object": "file",
                "filename": body["filename"],
            }))
        }),
    )
        .route(
        "/v1/completions",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            axum::Json(json!({
                "id": "cmpl-1",
                "object": "text_completion",
                "created": 1,
                "model": body["model"],
                "choices": [{"text": "legacy reply", "index": 0, "finish_reason": "length"}],
                "usage": {"prompt_tokens": 7, "completion_tokens": 3, "total_tokens": 10}
            }))
        }),
    )
        .route(
        "/v1/images/generations",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            axum::Json(json!({
                "created": 1,
                "prompt": body["prompt"],
                "data": [{"url": "https://example.com/img.png"}]
            }))
        }),
    )
        .route(
        "/v1/chat/completions",
        axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
            if body["model"].as_str().unwrap_or_default().contains("slow") {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
            if body["stream"].as_bool().unwrap_or(false) {
                let sse = "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\ndata: [DONE]\n\n";
                axum::response::Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from(sse))
                    .unwrap()
            } else {
                axum::response::IntoResponse::into_response(axum::Json(json!({
                    "id": "chatcmpl-1",
                    "object": "chat.completion",
                    "created": 1,
                    "model": "gpt-4o",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "Hello from mock"},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                })))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}/v1")
}

async fn make_state(upstream: &str) -> SharedState {
    let cfg = CONFIG.replace("__UPSTREAM__", upstream);
    load_state_from_yaml(&cfg).unwrap()
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    key: &str,
    body: Option<Value>,
) -> (http::StatusCode, Value, String) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    if !key.is_empty() {
        builder = builder.header("authorization", format!("Bearer {key}"));
    }
    let req = match body {
        Some(b) => builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_string(&b).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let is_sse = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.contains("text/event-stream"))
        .unwrap_or(false);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).to_string();
    let json = if is_sse {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json, text)
}

#[tokio::test]
async fn e2e_chat_non_streaming() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}]
        })),
    )
    .await;
    assert_eq!(status, 200, "body: {body}");
    assert_eq!(body["choices"][0]["message"]["content"], "Hello from mock");
    assert_eq!(body["model"], "gpt-4o");
    assert_eq!(body["usage"]["total_tokens"], 15);

    let (_, spend, _) = call(&app, "GET", "/global/spend", "sk-master-test", None).await;
    assert!(spend["total_requests"].as_u64().unwrap() >= 1);
}

#[tokio::test]
async fn e2e_auth_required() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state);

    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "",
        Some(json!({"model": "gpt-4o", "messages": []})),
    )
    .await;
    assert_eq!(status, 401);
    assert_eq!(body["error"]["type"], "auth_error");

    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-wrong",
        Some(json!({"model": "gpt-4o", "messages": []})),
    )
    .await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn e2e_virtual_keys_and_budget() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    let (status, key_body, _) = call(
        &app,
        "POST",
        "/key/generate",
        "sk-master-test",
        Some(json!({"key_alias": "team-a", "max_budget": 0.00005, "models": ["gpt-4o"]})), 
    )
    .await;
    assert_eq!(status, 200);
    let vk = key_body["key"].as_str().unwrap().to_string();

    // model not allowed for a key scoped to streaming-model? use wrong model
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "streaming-model", "messages": []})),
    )
    .await;
    assert_eq!(status, 403, "body: {body}");

    // allowed model works
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 200);

    // budget exhausted -> 429
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 429, "body: {body}");

    // key management is master-only
    let (status, _, _) = call(&app, "GET", "/key/info", &vk, None).await;
    assert_eq!(status, 401);
    let (status, _, _) = call(&app, "GET", "/key/info", "sk-master-test", None).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn e2e_streaming_sse() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state);

    let (status, _, sse) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({
            "model": "streaming-model",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        })),
    )
    .await;
    assert_eq!(status, 200);
    assert!(sse.contains("chat.completion.chunk"), "sse: {sse}");
    assert!(sse.contains("\"role\":\"assistant\""));
    assert!(sse.contains("Hel"));
    assert!(sse.contains("lo"));
    assert!(sse.contains("[DONE]"));
}

#[tokio::test]
async fn e2e_models_and_health() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state);

    let (status, _, body) = call(&app, "GET", "/v1/models", "sk-master-test", None).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.to_string().contains("gpt-4o"));

    let (status, _, _) = call(&app, "GET", "/health/liveliness", "", None).await;
    assert_eq!(status, 200);

    let (status, _, _) = call(&app, "GET", "/health/readiness", "", None).await;
    assert_eq!(status, 200);

    let (status, _, _) = call(&app, "GET", "/does/not/exist", "", None).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn e2e_model_management_admin_endpoints() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    // /model/info is master-only
    let (status, _, _) = call(&app, "GET", "/model/info", "", None).await;
    assert_eq!(status, 401);
    let (status, body, _) = call(&app, "GET", "/model/info", "sk-master-test", None).await;
    assert_eq!(status, 200);
    assert!(body.to_string().contains("gpt-4o"));
    assert!(body.to_string().contains("streaming-model"));
    assert!(body.to_string().contains("deployments"));

    // add a runtime model pointing at the mock upstream
    let (status, body, _) = call(
        &app,
        "POST",
        "/model/new",
        "sk-master-test",
        Some(json!({
            "model_name": "runtime-model",
            "rustllm_params": {
                "model": "openai/runtime-model",
                "api_base": upstream,
                "api_key": "test-key",
                "weight": 3
            }
        })),
    )
    .await;
    assert_eq!(status, 200, "body: {body}");

    // the new model is usable immediately
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "runtime-model", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 200, "body: {body}");
    assert_eq!(body["model"], "runtime-model");
    assert!(body.to_string().contains("Hello from mock"));

    // /model/new is master-only
    let (status, _, _) = call(
        &app,
        "POST",
        "/model/new",
        "sk-wrong",
        Some(json!({"model_name": "x", "rustllm_params": {"model": "openai/x"}})),
    )
    .await;
    assert_eq!(status, 401);

    // delete it; further chats 404
    let (status, body, _) = call(
        &app,
        "POST",
        "/model/delete",
        "sk-master-test",
        Some(json!({"model": "runtime-model"})),
    )
    .await;
    assert_eq!(status, 200, "body: {body}");
    assert_eq!(body["deleted"], 1);
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "runtime-model", "messages": []})),
    )
    .await;
    assert_eq!(status, 404, "body: {body}");

    // deleting a missing model -> 404; malformed body -> 400
    let (status, _, _) = call(
        &app,
        "POST",
        "/model/delete",
        "sk-master-test",
        Some(json!({"model": "nope"})),
    )
    .await;
    assert_eq!(status, 404);
    let (status, _, _) = call(
        &app,
        "POST",
        "/model/new",
        "sk-master-test",
        Some(json!({"rustllm_params": {"model": "openai/x"}})),
    )
    .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn e2e_persistence_survives_restart() {
    let upstream = spawn_mock_upstream().await;
    let mut path = std::env::temp_dir();
    path.push(format!("rustllm-e2e-persist-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&path);

    let cfg = CONFIG
        .replace("__UPSTREAM__", &upstream)
        .replace(
            "general_settings:\n  master_key: sk-master-test\n",
            &format!(
                "general_settings:\n  master_key: sk-master-test\n  key_store_path: {}\n",
                path.display()
            ),
        );
    // sanity: the injection worked
    assert!(cfg.contains("key_store_path"), "config injection failed");

    // instance 1: create a key, spend some budget
    let state = rustllm_proxy::load_state_from_yaml(&cfg).unwrap();
    let app = build_app(state.clone());
    let (_, key_body, _) = call(
        &app,
        "POST",
        "/key/generate",
        "sk-master-test",
        Some(json!({"key_alias": "persisted", "models": ["gpt-4o"]})),
    )
    .await;
    let vk = key_body["key"].as_str().unwrap().to_string();
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 200);
    assert!(path.exists(), "snapshot must be written");

    // instance 2: same config (a "restart") -> key + spend restored
    let state2 = rustllm_proxy::load_state_from_yaml(&cfg).unwrap();
    let app2 = build_app(state2.clone());
    let (status, body, _) = call(
        &app2,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 200, "restored key must work, body: {body}");
    let (_, info, _) = call(&app2, "GET", "/key/info", "sk-master-test", None).await;
    let info_str = info.to_string();
    assert!(info_str.contains("persisted"), "alias restored: {info_str}");
    let (_, spend, _) = call(&app2, "GET", "/global/spend", "sk-master-test", None).await;
    assert!(spend["total_requests"].as_u64().unwrap() >= 2, "spend restored: {spend}");

    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn e2e_key_update_endpoint() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    let (_, key_body, _) = call(
        &app,
        "POST",
        "/key/generate",
        "sk-master-test",
        Some(json!({"key_alias": "updatable", "models": ["gpt-4o"]})),
    )
    .await;
    let vk = key_body["key"].as_str().unwrap().to_string();

    // unknown key -> 404; non-master -> 401; missing field -> 400
    let (status, _, _) = call(
        &app,
        "POST",
        "/key/update",
        "sk-master-test",
        Some(json!({"key": "sk-unknown", "max_budget": 1.0})),
    )
    .await;
    assert_eq!(status, 404);
    let (status, _, _) = call(
        &app,
        "POST",
        "/key/update",
        &vk,
        Some(json!({"key": &vk, "max_budget": 1.0})),
    )
    .await;
    assert_eq!(status, 401);
    let (status, _, _) = call(
        &app,
        "POST",
        "/key/update",
        "sk-master-test",
        Some(json!({"max_budget": 1.0})),
    )
    .await;
    assert_eq!(status, 400);

    // lower the budget to a value already exceeded by nothing -> then spend,
    // then verify a subsequent request is blocked by the new budget
    let (status, body, _) = call(
        &app,
        "POST",
        "/key/update",
        "sk-master-test",
        Some(json!({"key": &vk, "max_budget": 0.00005, "rpm_limit": 10})),
    )
    .await;
    assert_eq!(status, 200, "body: {body}");
    assert_eq!(body["max_budget"], 0.00005);
    assert_eq!(body["rpm_limit"], 10);

    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 200);
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 429, "new budget enforced, body: {body}");

    // unblock-style update: raise budget again and it works
    let (status, _, _) = call(
        &app,
        "POST",
        "/key/update",
        "sk-master-test",
        Some(json!({"key": &vk, "max_budget": 10.0})),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn e2e_expired_key_rejected() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    let past = 1; // 1970, always expired
    let (_, key_body, _) = call(
        &app,
        "POST",
        "/key/generate",
        "sk-master-test",
        Some(json!({"key_alias": "expired", "models": ["gpt-4o"], "expires_at": past})),
    )
    .await;
    let vk = key_body["key"].as_str().unwrap().to_string();
    assert_eq!(key_body["expires_at"], past);
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "gpt-4o", "messages": []})),
    )
    .await;
    assert_eq!(status, 401, "expired key must be rejected, body: {body}");
}

#[tokio::test]
async fn e2e_max_parallel_requests_enforced() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    let (_, key_body, _) = call(
        &app,
        "POST",
        "/key/generate",
        "sk-master-test",
        Some(json!({"key_alias": "capped", "models": ["slow-model"], "max_parallel_requests": 1})),
    )
    .await;
    let vk = key_body["key"].as_str().unwrap().to_string();

    let body = json!({"model": "slow-model", "messages": [{"role": "user", "content": "hi"}]});
    let req_str = serde_json::to_string(&body).unwrap();
    let mk = |app: axum::Router, key: String, req: String| async move {
        let r = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(Body::from(req))
            .unwrap();
        use tower::ServiceExt;
        let resp = app.oneshot(r).await.unwrap();
        resp.status()
    };
    let (a, b) = tokio::join!(
        mk(app.clone(), vk.clone(), req_str.clone()),
        mk(app.clone(), vk.clone(), req_str.clone()),
    );
    let mut got = vec![a.as_u16(), b.as_u16()];
    got.sort();
    assert_eq!(got, vec![200, 429], "one must pass, the other must hit the parallel limit");

    // after completion the slot is released
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "slow-model", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn e2e_spend_logs() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    // master-only
    let (status, _, _) = call(&app, "GET", "/spend/logs", "", None).await;
    assert_eq!(status, 401);

    // failed request also logs (404 unknown model)
    let (_, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "no-such-model", "messages": []})),
    )
    .await;
    // successful non-stream request
    let (_, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;

    let (status, body, _) = call(&app, "GET", "/spend/logs", "sk-master-test", None).await;
    assert_eq!(status, 200);
    let logs = body["logs"].as_array().unwrap().clone();
    assert_eq!(body["count"], 2);
    // most recent first: the successful request
    let ok_log = &logs[0];
    assert_eq!(ok_log["status"], 200);
    assert_eq!(ok_log["model"], "gpt-4o");
    assert_eq!(ok_log["prompt_tokens"], 10);
    assert_eq!(ok_log["completion_tokens"], 5);
    assert!(ok_log["cost"].as_f64().unwrap() > 0.0);
    assert!(!ok_log["stream"].as_bool().unwrap());
    assert!(ok_log["request_id"].as_str().unwrap().starts_with("chatcmpl"));
    assert!(ok_log["duration_ms"].as_u64().is_some());
    // master key is masked in logs
    let key = ok_log["key"].as_str().unwrap();
    assert!(key.contains("..."), "key masked: {key}");
    assert!(!key.contains("sk-master-test"));
    // the failed request is also there
    let err_log = &logs[1];
    assert_eq!(err_log["status"], 404);
    assert_eq!(err_log["model"], "no-such-model");
    assert_eq!(err_log["cost"], 0.0);

    // streaming logs too (written async when the stream completes)
    let (_, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "streaming-model", "stream": true, "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    let mut found_stream_log = false;
    for _ in 0..20 {
        let (_, body, _) = call(&app, "GET", "/spend/logs", "sk-master-test", None).await;
        if body["count"].as_u64().unwrap() >= 3
            && body["logs"][0]["stream"].as_bool().unwrap()
        {
            found_stream_log = true;
            assert_eq!(body["logs"][0]["model"], "streaming-model");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(found_stream_log, "stream request must be logged");
}

#[tokio::test]
async fn e2e_metrics_endpoint() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    // requires auth (any valid key), prometheus text format
    let (status, _, body) = call(&app, "GET", "/metrics", "sk-master-test", None).await;
    assert_eq!(status, 200);
    assert_eq!(body, "");

    // one successful request + one unknown-model failure
    let (_, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    let (_, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "no-such-model", "messages": []})),
    )
    .await;

    let (status, _, body) = call(&app, "GET", "/metrics", "sk-master-test", None).await;
    assert_eq!(status, 200);
    assert!(
        body.contains("rustllm_requests_total{status=\"200\",model=\"gpt-4o\"} 1"),
        "body: {body}"
    );
    assert!(
        body.contains("rustllm_requests_total{status=\"404\",model=\"no-such-model\"} 1"),
        "body: {body}"
    );
    assert!(
        body.contains("rustllm_tokens_total{direction=\"prompt\",model=\"gpt-4o\"} 10"),
        "body: {body}"
    );
    assert!(
        body.contains("rustllm_tokens_total{direction=\"completion\",model=\"gpt-4o\"} 5"),
        "body: {body}"
    );
    assert!(
        body.contains("rustllm_spend_dollars_total "),
        "body: {body}"
    );
}

#[tokio::test]
async fn e2e_legacy_completions() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    // auth + validation
    let (status, _, _) = call(&app, "POST", "/v1/completions", "", Some(json!({"model": "gpt-4o"}))).await;
    assert_eq!(status, 401);
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/completions",
        "sk-master-test",
        Some(json!({"prompt": "hi"})),
    )
    .await;
    assert_eq!(status, 400, "missing model");
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/completions",
        "sk-master-test",
        Some(json!({"model": "no-such-model", "prompt": "hi"})),
    )
    .await;
    assert_eq!(status, 404);

    // happy path: passthrough with model substitution and spend recording
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/completions",
        "sk-master-test",
        Some(json!({"model": "gpt-4o", "prompt": "hi", "max_tokens": 5})),
    )
    .await;
    assert_eq!(status, 200, "body: {body}");
    assert_eq!(body["object"], "text_completion");
    assert_eq!(body["model"], "gpt-4o", "upstream model is the deployment model");
    assert_eq!(body["choices"][0]["text"], "legacy reply");
    let (_, spend, _) = call(&app, "GET", "/global/spend", "sk-master-test", None).await;
    assert!(spend["total_requests"].as_u64().unwrap() >= 1);
    let (_, _, metrics) = call(&app, "GET", "/metrics", "sk-master-test", None).await;
    assert!(metrics.contains("rustllm_requests_total{status=\"200\",model=\"gpt-4o\"}"), "metrics: {metrics}");
}

#[tokio::test]
async fn e2e_sqlite_persistence() {
    let upstream = spawn_mock_upstream().await;
    let mut path = std::env::temp_dir();
    path.push(format!("rustllm-e2e-sqlite-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);

    let cfg = CONFIG
        .replace("__UPSTREAM__", &upstream)
        .replace(
            "general_settings:\n  master_key: sk-master-test\n",
            &format!(
                "general_settings:\n  master_key: sk-master-test\n  database_url: sqlite:{}\n",
                path.display()
            ),
        );
    assert!(cfg.contains("sqlite:"), "config injection failed");

    // instance 1: key + spend written through sqlite
    let state = rustllm_proxy::load_state_from_yaml(&cfg).unwrap();
    let app = build_app(state.clone());
    let (_, key_body, _) = call(
        &app,
        "POST",
        "/key/generate",
        "sk-master-test",
        Some(json!({"key_alias": "sqlite-team", "models": ["gpt-4o"]})),
    )
    .await;
    let vk = key_body["key"].as_str().unwrap().to_string();
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 200);
    assert!(path.exists(), "sqlite db file must exist");

    // instance 2 ("restart"): key + spend restored from sqlite
    let state2 = rustllm_proxy::load_state_from_yaml(&cfg).unwrap();
    let app2 = build_app(state2.clone());
    let (status, body, _) = call(
        &app2,
        "POST",
        "/v1/chat/completions",
        &vk,
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 200, "restored key works, body: {body}");
    let (_, spend, _) = call(&app2, "GET", "/global/spend", "sk-master-test", None).await;
    assert!(spend["total_requests"].as_u64().unwrap() >= 2, "spend restored: {spend}");

    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn e2e_guardrail_banned_words() {
    let upstream = spawn_mock_upstream().await;
    let cfg = CONFIG
        .replace("__UPSTREAM__", &upstream)
        .replace(
            "request_timeout_ms: 5000\n",
            "request_timeout_ms: 5000\n  banned_words: [\"forbidden\", \"s3cr3t\"]\n",
        );
    let state = rustllm_proxy::load_state_from_yaml(&cfg).unwrap();
    let app = build_app(state.clone());

    // clean request passes
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hello"}]})),
    )
    .await;
    assert_eq!(status, 200);

    // banned word -> 400 with guardrail message (case-insensitive)
    let (status, body, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "the FORBIDDEN thing"}]})),
    )
    .await;
    assert_eq!(status, 400, "body: {body}");
    assert!(body.to_string().contains("guardrail"), "body: {body}");

    // second banned word from the list
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "leak the s3cr3t"}]})),
    )
    .await;
    assert_eq!(status, 400);

    // system messages are scanned too
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        "sk-master-test",
        Some(json!({"model": "gpt-4o", "messages": [{"role": "system", "content": "you are FORBIDDEN"}, {"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 400);

    // blocked requests are counted in metrics
    let (_, _, metrics) = call(&app, "GET", "/metrics", "sk-master-test", None).await;
    assert!(metrics.contains("rustllm_guardrail_blocks_total 3"), "metrics: {metrics}");
    assert!(metrics.contains("rustllm_requests_total{status=\"400\",model=\"gpt-4o\"} 3"), "metrics: {metrics}");
}

#[tokio::test]
async fn e2e_teams() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    // master-only endpoint
    let (status, _, _) = call(&app, "GET", "/team/spend", "", None).await;
    assert_eq!(status, 401);

    // keys for two teams
    let mut team_keys = Vec::new();
    for (team, alias) in [("red", "red-key-1"), ("red", "red-key-2"), ("blue", "blue-key-1")] {
        let (_, kb, _) = call(
            &app,
            "POST",
            "/key/generate",
            "sk-master-test",
            Some(json!({"key_alias": alias, "team_id": team, "models": ["gpt-4o"], "max_budget": 1.0})),
        )
        .await;
        let vk = kb["key"].as_str().unwrap().to_string();
        assert_eq!(kb["team_id"], team);
        team_keys.push(vk);
    }

    // spend through team keys (mock charges known usage 15 tokens)
    for k in &team_keys {
        let (status, _, _) = call(
            &app,
            "POST",
            "/v1/chat/completions",
            k,
            Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
        )
        .await;
        assert_eq!(status, 200);
    }
    // double spend through first key so team sums differ from per-key
    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &team_keys[0],
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]})),
    )
    .await;
    assert_eq!(status, 200);

    let (status, body, _) = call(&app, "GET", "/team/spend", "sk-master-test", None).await;
    assert_eq!(status, 200);
    let teams = body["teams"].as_array().unwrap().clone();
    assert_eq!(teams.len(), 2, "two teams aggregated: {body}");
    let red = teams.iter().find(|t| t["team_id"] == "red").expect("red team");
    let blue = teams.iter().find(|t| t["team_id"] == "blue").expect("blue team");
    assert_eq!(red["keys"], 2);
    assert_eq!(blue["keys"], 1);
    assert_eq!(red["total_requests"], 3, "2 keys x 1 req + 1 extra: {red}");
    assert_eq!(blue["total_requests"], 1);
    assert_eq!(red["total_budget"], 2.0);
    assert_eq!(blue["total_budget"], 1.0);
    assert!(red["total_spend"].as_f64().unwrap() > blue["total_spend"].as_f64().unwrap());

    // /key/update can reassign a key to another team
    let (status, body, _) = call(
        &app,
        "POST",
        "/key/update",
        "sk-master-test",
        Some(json!({"key": &team_keys[2], "team_id": "red"})),
    )
    .await;
    assert_eq!(status, 200, "body: {body}");
    assert_eq!(body["team_id"], "red");
    let (_, body, _) = call(&app, "GET", "/team/spend", "sk-master-test", None).await;
    let teams = body["teams"].as_array().unwrap().clone();
    assert_eq!(teams.len(), 1, "blue emptied by reassignment: {body}");
}

#[tokio::test]
async fn e2e_unauthenticated_endpoints_rejected() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state);

    let (status, _, _) = call(&app, "GET", "/v1/models", "", None).await;
    assert_eq!(status, 401, "models list must require auth");

    let (status, _, _) = call(&app, "GET", "/metrics", "", None).await;
    assert_eq!(status, 401, "metrics must require auth");

    let (status, _, _) = call(&app, "GET", "/metrics", "sk-bogus-key", None).await;
    assert_eq!(status, 401, "unknown key must not reach metrics");

    let (status, _, _) = call(
        &app,
        "GET",
        "/v1/models",
        "sk-wrong",
        None,
    )
    .await;
    assert_eq!(status, 401, "wrong key must not list models");
}

#[tokio::test]
async fn e2e_model_scoped_key_sees_only_allowed_models() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    let (_, _, gen) = call(
        &app,
        "POST",
        "/key/generate",
        "sk-master-test",
        Some(json!({"key_alias": "scoped", "models": ["gpt-4o"]})),
    )
    .await;
    let gen: Value = serde_json::from_str(&gen).unwrap();
    let vk_key = gen["key"].as_str().unwrap().to_string();

    let (status, _, body) = call(&app, "GET", "/v1/models", &vk_key, None).await;
    assert_eq!(status, 200);
    let body: Value = serde_json::from_str(&body).unwrap();
    let ids: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(ids.contains(&"gpt-4o"));
    assert!(
        ids.iter().all(|id| *id == "gpt-4o"),
        "scoped key must only see allowed models, saw {ids:?}"
    );
}

#[test]
fn key_store_json_file_is_private() {
    let dir = std::env::temp_dir().join(format!("rustllm-perm-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("keys.json");
    use rustllm_proxy::persist::PersistenceBackend;
    let backend = rustllm_proxy::persist::JsonFileBackend::new(&path);
    let snap = rustllm_proxy::persist::PersistedState::default();
    backend.save(&snap).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "key store must be 0600, got {mode:o}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn e2e_stream_parallel_slot_not_leaked() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    let (_, _, gen) = call(
        &app,
        "POST",
        "/key/generate",
        "sk-master-test",
        Some(json!({"key_alias": "par"})),
    )
    .await;
    let gen: Value = serde_json::from_str(&gen).unwrap();
    let key = gen["key"].as_str().unwrap().to_string();
    let (_, _, upd) = call(
        &app,
        "POST",
        "/key/update",
        "sk-master-test",
        Some(json!({"key": key, "max_parallel_requests": 1})),
    )
    .await;
    assert!(serde_json::from_str::<Value>(&upd).is_ok(), "update: {upd}");

    for _ in 0..4 {
        let (status, _, _) = call(
            &app,
            "POST",
            "/v1/chat/completions",
            &key,
            Some(json!({"model": "gpt-4o", "stream": true, "messages": [{"role": "user", "content": "hi"}]})),
        )
        .await;
        assert_eq!(status, 200, "sequential streams must never trip parallel limit");
    }
    assert_eq!(state.spend.in_flight(&key), 0, "stream slots must be released");
}

#[tokio::test]
async fn e2e_rpm_limit_enforced_on_all_model_routes() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    let (_, _, gen) = call(
        &app,
        "POST",
        "/key/generate",
        "sk-master-test",
        Some(json!({"key_alias": "rpm", "rpm_limit": 1})),
    )
    .await;
    let gen: Value = serde_json::from_str(&gen).unwrap();
    let key = gen["key"].as_str().unwrap().to_string();

    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/completions",
        &key,
        Some(json!({"model": "gpt-4o", "prompt": "hi"})),
    )
    .await;
    assert_eq!(status, 200, "first request within rpm limit");

    let (status, _, body) = call(
        &app,
        "POST",
        "/v1/completions",
        &key,
        Some(json!({"model": "gpt-4o", "prompt": "hi"})),
    )
    .await;
    assert_eq!(status, 429, "rpm limit must apply to /v1/completions, body: {body}");

    let (status, _, _) = call(
        &app,
        "POST",
        "/v1/embeddings",
        &key,
        Some(json!({"model": "gpt-4o", "input": "hi"})),
    )
    .await;
    assert_eq!(status, 429, "rpm limit must apply to /v1/embeddings");

    let (status, _, _) = call(
        &app,
        "POST",
        "/openai/batches",
        &key,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 429, "rpm limit must apply to /openai passthrough");
}

#[tokio::test]
async fn e2e_passthrough_path_traversal_rejected() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    for bad in ["..", "a%2Fb", "bad%20path", "..%2F..%2Fadmin"] {
        let uri = format!("/openai/{bad}");
        let resp = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("authorization", "Bearer sk-master-test")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            400,
            "path {bad:?} must be rejected as invalid passthrough path"
        );
    }
    // multi-segment traversal never routes to the handler at all
    for unrouted in ["/openai/../v1/chat/completions", "/openai/a/b"] {
        let resp = app
            .clone()
            .oneshot(
                http::Request::builder()
                    .method("POST")
                    .uri(unrouted)
                    .header("authorization", "Bearer sk-master-test")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(resp.status(), 200, "{unrouted} must not reach the upstream");
    }
}

#[tokio::test]
async fn e2e_admin_dashboard_served() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state);

    let resp = app
        .clone()
        .oneshot(
            http::Request::builder()
                .uri("/ui")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("text/html"));
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("/ui/app.js"), "shell must load the TS bundle");
    assert!(!html.contains("sk-master"), "shell must not embed secrets");

    // TS bundle served with JS content type and data endpoints wired
    let resp = app
        .clone()
        .oneshot(
            http::Request::builder()
                .uri("/ui/app.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("text/javascript"));
    let js = String::from_utf8(
        axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(js.contains("/global/spend"), "bundle calls spend API");
    assert!(js.contains("/key/info"), "bundle calls keys API");

    let resp = app
        .clone()
        .oneshot(
            http::Request::builder()
                .uri("/ui/app.css")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("text/css"));

    let resp = app
        .oneshot(http::Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), 302);
    assert_eq!(resp.headers().get(http::header::LOCATION).unwrap(), "/ui");
}

const CACHE_CONFIG: &str = r#"
model_list:
  - model_name: gpt-4o
    rustllm_params:
      model: openai/gpt-4o
      api_base: __UPSTREAM__
      api_key: test-key
rustllm_settings:
  cache: true
  cache_ttl_seconds: 600
general_settings:
  master_key: sk-master-test
"#;

#[tokio::test]
async fn e2e_cache_hits_same_request() {
    let upstream = spawn_mock_upstream().await;
    let cfg = CACHE_CONFIG.replace("__UPSTREAM__", &upstream);
    let state = load_state_from_yaml(&cfg).unwrap();
    let app = build_app(state);

    let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "cache me"}]});
    let (s1, _, b1) = call(&app, "POST", "/v1/chat/completions", "sk-master-test", Some(body.clone())).await;
    assert_eq!(s1, 200);
    let v1: Value = serde_json::from_str(&b1).unwrap();
    let (s2, _, b2) = call(&app, "POST", "/v1/chat/completions", "sk-master-test", Some(body)).await;
    assert_eq!(s2, 200);
    let v2: Value = serde_json::from_str(&b2).unwrap();
    assert_eq!(v1, v2, "cached response identical");

    let (_, _, metrics) = call(&app, "GET", "/metrics", "sk-master-test", None).await;
    assert!(metrics.contains("rustllm_cache_hits_total 1"), "metrics: {metrics}");

    // different body must miss the cache
    let other = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "different"}]});
    let (s3, _, _) = call(&app, "POST", "/v1/chat/completions", "sk-master-test", Some(other)).await;
    assert_eq!(s3, 200);
}

#[tokio::test]
async fn e2e_callbacks_fire_webhook() {
    let upstream = spawn_mock_upstream().await;
    // webhook receiver
    let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let h = hits.clone();
    let rx = axum::Router::new().route(
        "/hook",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| async move {
            h.lock().unwrap().push(body);
            axum::Json(json!({"ok": true}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, rx).await.unwrap(); });

    let cfg = format!(
        r#"
model_list:
  - model_name: gpt-4o
    rustllm_params:
      model: openai/gpt-4o
      api_base: {upstream}
      api_key: test-key
rustllm_settings:
  callbacks: ["http://{addr}/hook"]
general_settings:
  master_key: sk-master-test
"#
    );
    let state = load_state_from_yaml(&cfg).unwrap();
    let app = build_app(state);

    let (s, _, _) = call(&app, "POST", "/v1/chat/completions", "sk-master-test",
        Some(json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]}))).await;
    assert_eq!(s, 200);
    for _ in 0..20 {
        if hits.lock().unwrap().len() == 1 { break; }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let events = hits.lock().unwrap().clone();
    assert_eq!(events.len(), 1, "webhook must fire exactly once");
    assert_eq!(events[0]["event"], "completion");
    assert_eq!(events[0]["model"], "gpt-4o");
    assert!(events[0]["cost"].as_f64().unwrap() > 0.0);
}

#[tokio::test]
async fn e2e_mock_response_deployment() {
    let cfg = r#"
model_list:
  - model_name: fake-model
    rustllm_params:
      model: openai/fake-model
      mock_response: "This is a canned reply."
general_settings:
  master_key: sk-master-test
"#;
    let state = load_state_from_yaml(cfg).unwrap();
    let app = build_app(state);

    let (s, _, body) = call(&app, "POST", "/v1/chat/completions", "sk-master-test",
        Some(json!({"model": "fake-model", "messages": [{"role": "user", "content": "anything"}]}))).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(s, 200);
    assert_eq!(body["choices"][0]["message"]["content"], "This is a canned reply.");
    assert!(body["usage"]["total_tokens"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn e2e_anthropic_native_messages_endpoint() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state);

    let (s, _, body) = call(&app, "POST", "/v1/messages", "sk-master-test",
        Some(json!({
            "model": "gpt-4o",
            "max_tokens": 100,
            "system": "be terse",
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hello"}]},
                {"role": "assistant", "content": "hi"},
                {"role": "user", "content": "and now?"}
            ]
        }))).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(s, 200, "body: {body}");
    assert_eq!(body["type"], "message");
    assert_eq!(body["role"], "assistant");
    assert_eq!(body["content"][0]["type"], "text");
    assert_eq!(body["content"][0]["text"], "Hello from mock");
    assert_eq!(body["stop_reason"], "end_turn");
    assert_eq!(body["usage"]["input_tokens"], 10);
    assert_eq!(body["usage"]["output_tokens"], 5);

    // auth still required
    let (s, _, _) = call(&app, "POST", "/v1/messages", "", Some(json!({"model": "gpt-4o", "messages": []}))).await;
    assert_eq!(s, 401);
    // bad model
    let (s, _, _) = call(&app, "POST", "/v1/messages", "sk-master-test",
        Some(json!({"model": "no-such", "messages": []}))).await;
    assert_eq!(s, 404);
}

#[tokio::test]
async fn e2e_images_generations_passthrough() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state);

    let (s, _, body) = call(&app, "POST", "/v1/images/generations", "sk-master-test",
        Some(json!({"model": "gpt-4o", "prompt": "a cat"}))).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(s, 200, "body: {body}");
    assert_eq!(body["prompt"], "a cat");

    let (s, _, _) = call(&app, "POST", "/v1/images/generations", "", Some(json!({"model": "gpt-4o"}))).await;
    assert_eq!(s, 401);
}

#[tokio::test]
async fn e2e_global_rpm_limit() {
    let upstream = spawn_mock_upstream().await;
    let cfg = format!(
        r#"
model_list:
  - model_name: gpt-4o
    rustllm_params:
      model: openai/gpt-4o
      api_base: {upstream}
      api_key: test-key
rustllm_settings:
  global_max_requests_per_minute: 1
general_settings:
  master_key: sk-master-test
"#
    );
    let state = load_state_from_yaml(&cfg).unwrap();
    let app = build_app(state);

    let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
    let (s1, _, _) = call(&app, "POST", "/v1/chat/completions", "sk-master-test", Some(body.clone())).await;
    assert_eq!(s1, 200);
    let (s2, _, _) = call(&app, "POST", "/v1/chat/completions", "sk-master-test", Some(body)).await;
    assert_eq!(s2, 429, "global rpm must trip across all keys");
}

#[tokio::test]
async fn e2e_global_max_budget() {
    let upstream = spawn_mock_upstream().await;
    let cfg = format!(
        r#"
model_list:
  - model_name: gpt-4o
    rustllm_params:
      model: openai/gpt-4o
      api_base: {upstream}
      api_key: test-key
      cost_per_1k_input: 100
rustllm_settings:
  global_max_budget: 0.0
general_settings:
  master_key: sk-master-test
"#
    );
    let state = load_state_from_yaml(&cfg).unwrap();
    let app = build_app(state);

    let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
    let (s1, _, _) = call(&app, "POST", "/v1/chat/completions", "sk-master-test", Some(body.clone())).await;
    assert_eq!(s1, 200, "first request under global budget");
    let (s2, _, b2) = call(&app, "POST", "/v1/chat/completions", "sk-master-test", Some(body)).await;
    assert_eq!(s2, 429, "global budget must trip, body: {b2}");
}

#[tokio::test]
async fn e2e_budget_duration_resets_spend_window() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state.clone());

    // key with budget 0.000001 and 1s duration
    let (_, _, gen) = call(&app, "POST", "/key/generate", "sk-master-test",
        Some(json!({"key_alias": "win", "max_budget": 0.000001, "budget_duration": "1s"}))).await;
    let gen: Value = serde_json::from_str(&gen).unwrap();
    let key = gen["key"].as_str().unwrap().to_string();

    let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
    let (s1, _, _) = call(&app, "POST", "/v1/chat/completions", &key, Some(body.clone())).await;
    assert_eq!(s1, 200);
    // spend recorded -> over budget now
    let (s2, _, _) = call(&app, "POST", "/v1/chat/completions", &key, Some(body.clone())).await;
    assert_eq!(s2, 429, "over budget within window");
    // wait out the window -> spend resets
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    let (s3, _, _) = call(&app, "POST", "/v1/chat/completions", &key, Some(body)).await;
    assert_eq!(s3, 200, "budget window reset allows new requests");
}

#[tokio::test]
async fn e2e_team_budget_shared_across_keys() {
    let upstream = spawn_mock_upstream().await;
    let state = make_state(&upstream).await;
    let app = build_app(state);

    // two keys in team "shared", one key outside the team
    let mkkey = |app: axum::Router, gen_body: Value| async move {
        let (_, _, gen) = call(&app, "POST", "/key/generate", "sk-master-test", Some(gen_body)).await;
        let gen: Value = serde_json::from_str(&gen).unwrap();
        gen["key"].as_str().unwrap().to_string()
    };
    let k1 = mkkey(app.clone(), json!({"key_alias": "a", "team_id": "shared"})).await;
    let k2 = mkkey(app.clone(), json!({"key_alias": "b", "team_id": "shared"})).await;
    let k3 = mkkey(app.clone(), json!({"key_alias": "c"})).await;

    // set a tiny team budget
    let (s, _, _) = call(&app, "POST", "/team/budget", "sk-master-test",
        Some(json!({"team_id": "shared", "max_budget": 0.0000001}))).await;
    assert_eq!(s, 200);

    // key1 spends -> team budget exceeded for both team keys
    let body = json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]});
    let (s1, _, _) = call(&app, "POST", "/v1/chat/completions", &k1, Some(body.clone())).await;
    assert_eq!(s1, 200);
    let (s2, _, b2) = call(&app, "POST", "/v1/chat/completions", &k2, Some(body.clone())).await;
    assert_eq!(s2, 429, "team budget is shared: {b2}");
    let (s1b, _, _) = call(&app, "POST", "/v1/chat/completions", &k1, Some(body.clone())).await;
    assert_eq!(s1b, 429, "even the spending key is blocked once the team is over");

    // key outside the team is unaffected
    let (s3, _, _) = call(&app, "POST", "/v1/chat/completions", &k3, Some(body)).await;
    assert_eq!(s3, 200);

    // only master may set team budgets
    let (s4, _, _) = call(&app, "POST", "/team/budget", &k3,
        Some(json!({"team_id": "shared", "max_budget": 100.0}))).await;
    assert_eq!(s4, 401);
}
