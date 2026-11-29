use crate::keys::{KeyError, KeyStore, SpendTracker};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router as AxumRouter,
};
use futures::StreamExt;
use rustllm_core::{
    ChatRequest, EmbeddingRequest, ErrorBody, LiteLLMError, Message,
    StreamEvent, Usage,
};
use rustllm_router::{ProxyConfig, Router};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

pub struct AppState {
    pub router: Router,
    pub config: ProxyConfig,
    pub keys: KeyStore,
    pub spend: SpendTracker,
    pub cache: crate::cache::Cache,
    pub logs: crate::logs::LogStore,
    pub metrics: crate::metrics::MetricsStore,
    pub backend: Option<std::sync::Arc<dyn crate::persist::PersistenceBackend>>,
}

pub type SharedState = Arc<AppState>;

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|s| s.to_string())
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        })
}

fn error_response(err: &LiteLLMError) -> Response {
    let body = ErrorBody::from(err);
    let status =
        StatusCode::from_u16(err.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        status,
        Json(serde_json::to_value(body).unwrap_or_default()),
    )
        .into_response()
}

fn key_error_response(err: &KeyError) -> Response {
    let status = match err {
        KeyError::RpmExceeded(_)
        | KeyError::BudgetExceeded { .. }
        | KeyError::ParallelLimit(_) => StatusCode::TOO_MANY_REQUESTS,
        KeyError::Unauthorized | KeyError::Blocked | KeyError::Expired => StatusCode::UNAUTHORIZED,
        KeyError::ModelNotAllowed(_) => StatusCode::FORBIDDEN,
    };
    let body = json!({
        "error": {
            "message": err.to_string(),
            "type": "auth_error",
            "code": status.as_u16().to_string(),
        }
    });
    (status, Json(body)).into_response()
}

fn auth_error(key: Option<&str>) -> Response {
    let _err = KeyError::Unauthorized;
    let _ = key;
    let body = json!({
        "error": {
            "message": "Invalid or missing API key. Pass it as `Authorization: Bearer <key>`.",
            "type": "auth_error",
            "code": "401",
        }
    });
    (StatusCode::UNAUTHORIZED, Json(body)).into_response()
}

/// Parse an OpenAI chat completion JSON body into the generic ChatRequest.
pub fn parse_chat_request(body: &Value) -> Result<ChatRequest, LiteLLMError> {
    let model = body["model"]
        .as_str()
        .ok_or_else(|| LiteLLMError::BadRequest("missing field: model".into()))?
        .to_string();
    let messages: Vec<Message> = serde_json::from_value(body["messages"].clone())
        .map_err(|e| LiteLLMError::BadRequest(format!("missing or bad field messages: {e}")))?;
    let mut req = ChatRequest::new(model, messages);
    req.stream = body["stream"].as_bool().unwrap_or(false);
    req.temperature = body["temperature"].as_f64();
    req.top_p = body["top_p"].as_f64();
    req.max_tokens = body["max_tokens"]
        .as_u64()
        .or_else(|| body["max_completion_tokens"].as_u64());
    req.tools = if body["tools"].is_null() {
        None
    } else {
        Some(
            serde_json::from_value(body["tools"].clone())
                .map_err(|e| LiteLLMError::BadRequest(format!("bad tools: {e}")))?,
        )
    };
    req.tool_choice = body.get("tool_choice").filter(|v| !v.is_null()).cloned();
    req.stop = body.get("stop").and_then(|v| v.as_array()).map(|a| {
        a.iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect()
    });
    req.user = body["user"].as_str().map(|s| s.to_string());
    req.response_format = body.get("response_format").filter(|v| !v.is_null()).cloned();
    const KNOWN: &[&str] = &[
        "model", "messages", "stream", "temperature", "top_p", "max_tokens",
        "max_completion_tokens", "tools", "tool_choice", "stop", "user", "response_format",
    ];
    if let Some(obj) = body.as_object() {
        for (k, v) in obj {
            if !KNOWN.contains(&k.as_str()) {
                req.extra.insert(k.clone(), v.clone());
            }
        }
    }
    Ok(req)
}

/// RPM + parallel-slot + budget preflight shared by every model-invoking
/// route so limits cannot be bypassed via a secondary endpoint.
/// Reserves a parallel slot; callers must `finish_parallel` on every path.
fn preflight_limits(state: &SharedState, api_key: &str) -> Result<(), Response> {
    let global_rpm = state.config.rustllm_settings.global_max_requests_per_minute;
    if let Some(limit) = global_rpm {
        if !state.spend.check_rpm(GLOBAL_RPM_KEY, limit) {
            return Err(key_error_response(&KeyError::RpmExceeded(limit)));
        }
    }
    if let Some(vk) = state.keys.get(api_key) {
        if let Some(rpm) = vk.rpm_limit {
            if !state.spend.check_rpm(api_key, rpm) {
                return Err(key_error_response(&KeyError::RpmExceeded(rpm)));
            }
        }
        if let Some(limit) = vk.max_parallel_requests {
            if let Err(e) = state.spend.begin_parallel(api_key, limit) {
                return Err(key_error_response(&e));
            }
        }
        if let (Some(_), Some(dur)) = (vk.max_budget, vk.budget_duration.as_deref()) {
            if let Some(secs) = KeyStore::parse_budget_duration(dur) {
                state.spend.reset_budget_window_if_due(api_key, secs);
            }
        }
    }
    let spent = state.spend.spend_of(api_key).total_spend;
    if let Err(e) = state.keys.check_budget(Some(api_key), spent) {
        if state.keys.get(api_key).is_some() {
            state.spend.finish_parallel(api_key);
        }
        return Err(key_error_response(&e));
    }
    if let (Some(team), Some(budget)) = (
        state.keys.get(api_key).and_then(|vk| vk.team_id.clone()),
        state
            .keys
            .get(api_key)
            .and_then(|vk| vk.team_id.clone())
            .and_then(|t| state.keys.team_budget(&t)),
    ) {
        let team_spend: f64 = state
            .keys
            .keys_for_team(&team)
            .iter()
            .map(|vk| state.spend.spend_of(&vk.key).total_spend)
            .sum();
        if team_spend > budget {
            if state.keys.get(api_key).is_some() {
                state.spend.finish_parallel(api_key);
            }
            return Err(key_error_response(&KeyError::BudgetExceeded {
                spent: team_spend,
                budget,
            }));
        }
    }
    if let Some(max) = state.config.rustllm_settings.global_max_budget {
        let (global, _, _) = state.spend.global_spend();
        if global > max {
            if state.keys.get(api_key).is_some() {
                state.spend.finish_parallel(api_key);
            }
            return Err(key_error_response(&KeyError::BudgetExceeded {
                spent: global,
                budget: max,
            }));
        }
    }
    Ok(())
}

const GLOBAL_RPM_KEY: &str = "__global__";

async fn chat_completions(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let api_key = bearer(&headers);
    let Some(api_key) = api_key else {
        return auth_error(None);
    };

    let req = match parse_chat_request(&body) {
        Ok(r) => r,
        Err(e) => return error_response(&e),
    };
    let request_id = rustllm_core::gen_id("chatcmpl");
    let started = std::time::Instant::now();

    if let Err(e) = state.keys.authenticate(Some(&api_key), &req.model) {
        return key_error_response(&e);
    }
    if let Err(e) = crate::guardrails::check_banned_words(&req, &state.config.rustllm_settings.banned_words) {
        state.metrics.inc_counter("rustllm_requests_total", &[("status", "400"), ("model", &req.model)]);
        state.metrics.inc_counter("rustllm_guardrail_blocks_total", &[]);
        return error_response(&e);
    }
    if !state.router.has_model(&req.model) {
        let err = LiteLLMError::NotFound(format!(
            "model `{}` not found; call GET /v1/models to see available models",
            req.model
        ));
        state.metrics.inc_counter("rustllm_requests_total", &[("status", "404"), ("model", &req.model)]);
        state.logs.record(crate::logs::RequestLog {
            request_id,
            timestamp: rustllm_core::now_secs(),
            key: mask_key(&api_key),
            key_alias: state.keys.get(&api_key).map(|vk| vk.key_alias.clone()),
            model: req.model.clone(),
            prompt_tokens: 0,
            completion_tokens: 0,
            cost: 0.0,
            status: err.http_status(),
            duration_ms: started.elapsed().as_millis() as u64,
            stream: req.stream,
        });
        return error_response(&err);
    }
    if let Err(resp) = preflight_limits(&state, &api_key) {
        return resp;
    }

    if req.stream {
        stream_response(state, api_key, req, request_id, started).await
    } else if let Some(cached) = state.cache.get(&req) {
        state.metrics.inc_counter("rustllm_cache_hits_total", &[]);
        state.metrics.inc_counter("rustllm_requests_total", &[("status", "200"), ("model", &req.model)]);
        state.spend.finish_parallel(&api_key);
        let log = crate::logs::RequestLog {
            request_id,
            timestamp: rustllm_core::now_secs(),
            key: mask_key(&api_key),
            key_alias: state.keys.get(&api_key).map(|vk| vk.key_alias.clone()),
            model: req.model.clone(),
            prompt_tokens: 0,
            completion_tokens: 0,
            cost: 0.0,
            status: 200,
            duration_ms: started.elapsed().as_millis() as u64,
            stream: false,
        };
        state.logs.record(log.clone());
        crate::callbacks::fire_callbacks(&state.config.rustllm_settings.callbacks, &log);
        axum::Json(cached).into_response()
    } else {
        match state.router.chat(&req).await {
            Ok(resp) => {
                let cost = state
                    .router
                    .usage_cost(&resp.model, &resp.usage);
                state
                    .spend
                    .record(&api_key, cost, resp.usage.total_tokens);
                state.spend.finish_parallel(&api_key);
                state.metrics.add_counter("rustllm_tokens_total", &[("direction", "prompt"), ("model", &resp.model)], resp.usage.prompt_tokens);
                state.metrics.add_counter("rustllm_tokens_total", &[("direction", "completion"), ("model", &resp.model)], resp.usage.completion_tokens);
                state.metrics.add_counter("rustllm_spend_dollars_total", &[], (cost * 1_000_000.0) as u64);
                state.metrics.inc_counter("rustllm_requests_total", &[("status", "200"), ("model", &resp.model)]);
                let log = crate::logs::RequestLog {
                    request_id: request_id.clone(),
                    timestamp: rustllm_core::now_secs(),
                    key: mask_key(&api_key),
                    key_alias: state.keys.get(&api_key).map(|vk| vk.key_alias.clone()),
                    model: resp.model.clone(),
                    prompt_tokens: resp.usage.prompt_tokens,
                    completion_tokens: resp.usage.completion_tokens,
                    cost,
                    status: 200,
                    duration_ms: started.elapsed().as_millis() as u64,
                    stream: false,
                };
                if let Ok(v) = serde_json::to_value(&resp) {
                    state.cache.put(&req, &v);
                }
                state.logs.record(log.clone());
                crate::callbacks::fire_callbacks(&state.config.rustllm_settings.callbacks, &log);
                crate::persist::persist_if_configured(&state);
                Json(resp).into_response()
            }
            Err(e) => {
                record_failure_spend(&state, &api_key);
                state.spend.finish_parallel(&api_key);
                state.metrics.inc_counter("rustllm_requests_total", &[("status", &e.http_status().to_string()), ("model", &req.model)]);
                let log = crate::logs::RequestLog {
                    request_id: request_id.clone(),
                    timestamp: rustllm_core::now_secs(),
                    key: mask_key(&api_key),
                    key_alias: state.keys.get(&api_key).map(|vk| vk.key_alias.clone()),
                    model: req.model.clone(),
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    cost: 0.0,
                    status: e.http_status(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    stream: false,
                };
                state.logs.record(log.clone());
                crate::callbacks::fire_callbacks(&state.config.rustllm_settings.callbacks, &log);
                error_response(&e)
            }
        }
    }
}

fn valid_budget_duration(s: &str) -> Option<String> {
    KeyStore::parse_budget_duration(s)?;
    Some(s.to_string())
}

fn record_failure_spend(state: &SharedState, api_key: &str) {
    state.spend.record(api_key, 0.0, 0);
}

async fn stream_response(
    state: SharedState,
    api_key: String,
    req: ChatRequest,
    request_id: String,
    started: std::time::Instant,
) -> Response {
    let model = req.model.clone();
    let stream = state.router.stream(&req);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, std::convert::Infallible>>(64);
    tokio::spawn(async move {
        let mut usage = Usage::zero();
        let mut stream = Box::pin(stream);
        while let Some(item) = stream.next().await {
            let ev = match item {
                Ok(e) => e,
                Err(err) => {
                    let body = ErrorBody::from(&err);
                    if let Ok(v) = serde_json::to_string(&body) {
                        let _ = tx.send(Ok(Event::default().data(v))).await;
                    }
                    break;
                }
            };
            match ev {
                StreamEvent::Chunk(chunk) => {
                    for choice in &chunk.choices {
                        if let Some(fr) = &choice.finish_reason {
                            let _ = fr;
                        }
                    }
                    if let Ok(v) = serde_json::to_string(&chunk) {
                        if tx.send(Ok(Event::default().data(v))).await.is_err() {
                            break;
                        }
                    }
                }
                StreamEvent::Done(u) => {
                    usage.add(&u);
                }
            }
        }
        let _ = tx.send(Ok(Event::default().data("[DONE]"))).await;
        let cost = state.router.usage_cost(&model, &usage);
        state.spend.record(&api_key, cost, usage.total_tokens);
        state.spend.finish_parallel(&api_key);
        state.metrics.add_counter("rustllm_tokens_total", &[("direction", "prompt"), ("model", &model)], usage.prompt_tokens);
        state.metrics.add_counter("rustllm_tokens_total", &[("direction", "completion"), ("model", &model)], usage.completion_tokens);
        state.metrics.add_counter("rustllm_spend_dollars_total", &[], (cost * 1_000_000.0) as u64);
        state.metrics.inc_counter("rustllm_requests_total", &[("status", "200"), ("model", &model)]);
        state.logs.record(crate::logs::RequestLog {
            request_id,
            timestamp: rustllm_core::now_secs(),
            key: mask_key(&api_key),
            key_alias: state.keys.get(&api_key).map(|vk| vk.key_alias.clone()),
            model: model.clone(),
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            cost,
            status: 200,
            duration_ms: started.elapsed().as_millis() as u64,
            stream: true,
        });
        crate::persist::persist_if_configured(&state);
    });
    let body_stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    Sse::new(body_stream.map(|r| Ok::<_, std::convert::Infallible>(r.expect("infallible"))))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

async fn embeddings(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    let req: EmbeddingRequest = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(e) => return error_response(&LiteLLMError::BadRequest(e.to_string())),
    };
    if let Err(e) = state.keys.authenticate(Some(&api_key), &req.model) {
        return key_error_response(&e);
    }
    if let Err(resp) = preflight_limits(&state, &api_key) {
        return resp;
    }
    match state.router.embeddings(&req).await {
        Ok(resp) => {
            state.spend.record(&api_key, 0.0, resp.usage.total_tokens);
            state.spend.finish_parallel(&api_key);
            Json(resp).into_response()
        }
        Err(e) => {
            state.spend.finish_parallel(&api_key);
            error_response(&e)
        }
    }
}

async fn list_models(
    State(state): State<SharedState>,
    headers: HeaderMap,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key)
        && state.keys.authenticate_any(&api_key).is_err()
    {
        return auth_error(Some(&api_key));
    }
    let mut names = state.router.model_names();
    if let Some(vk) = state.keys.get(&api_key) {
        if let Some(models) = &vk.models {
            if !models.is_empty() {
                names.retain(|n| models.iter().any(|m| n == m || n.starts_with(m)));
            }
        }
    }
    let data: Vec<Value> = names
        .into_iter()
        .map(|id| json!({"id": id, "object": "model", "owned_by": "rustllm"}))
        .collect();
    Json(json!({"object": "list", "data": data})).into_response()
}

async fn health_liveliness() -> &'static str {
    "I'm alive!"
}

async fn health_readiness(State(state): State<SharedState>) -> Response {
    let healthy = !state.router.model_names().is_empty();
    let body = json!({
        "status": if healthy { "healthy" } else { "unhealthy" },
        "models_configured": state.router.model_names().len(),
    });
    let status = if healthy { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (status, Json(body)).into_response()
}

/// POST /v1/messages — Anthropic-native messages API, translated to the
/// internal chat format and back, so Claude SDK clients work unchanged.
async fn anthropic_messages(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    let model = body["model"]
        .as_str()
        .map(|s| s.to_string())
        .unwrap_or_default();
    if model.is_empty() {
        return error_response(&LiteLLMError::BadRequest("missing field: model".into()));
    }
    if let Err(e) = state.keys.authenticate(Some(&api_key), &model) {
        return key_error_response(&e);
    }
    if !state.router.has_model(&model) {
        return error_response(&LiteLLMError::NotFound(format!(
            "model `{model}` not found"
        )));
    }
    if let Err(resp) = preflight_limits(&state, &api_key) {
        return resp;
    }

    // translate anthropic body -> ChatRequest
    let mut messages: Vec<rustllm_core::Message> = Vec::new();
    if let Some(system) = body["system"].as_str() {
        messages.push(rustllm_core::Message {
            role: rustllm_core::Role::System,
            content: Some(rustllm_core::MessageContent::Text(system.to_string())),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        });
    }
    let raw_msgs = match body["messages"].as_array() {
        Some(m) => m.clone(),
        None => {
            state.spend.finish_parallel(&api_key);
            return error_response(&LiteLLMError::BadRequest(
                "missing or bad field messages".into(),
            ));
        }
    };
    for m in &raw_msgs {
        let role = match m["role"].as_str().unwrap_or("user") {
            "assistant" => rustllm_core::Role::Assistant,
            _ => rustllm_core::Role::User,
        };
        let text = match &m["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p["text"].as_str().map(|s| s.to_string()))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };
        messages.push(rustllm_core::Message {
            role,
            content: Some(rustllm_core::MessageContent::Text(text)),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        });
    }
    let mut req = ChatRequest::new(model.clone(), messages);
    req.max_tokens = body["max_tokens"].as_u64();
    req.temperature = body["temperature"].as_f64();
    req.stream = false;

    let started = std::time::Instant::now();
    let request_id = rustllm_core::gen_id("msg");
    match state.router.chat(&req).await {
        Ok(resp) => {
            let cost = state.router.usage_cost(&model, &resp.usage);
            state.spend.record(&api_key, cost, resp.usage.total_tokens);
            state.spend.finish_parallel(&api_key);
            state.metrics.inc_counter("rustllm_requests_total", &[("status", "200"), ("model", &model)]);
            let text = resp
                .choices
                .first()
                .and_then(|c| c.message.content.as_ref().map(|c| c.text()))
                .unwrap_or_default();
            let out = json!({
                "id": format!("msg_{request_id}"),
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": [{"type": "text", "text": text}],
                "stop_reason": "end_turn",
                "stop_sequence": Value::Null,
                "usage": {
                    "input_tokens": resp.usage.prompt_tokens,
                    "output_tokens": resp.usage.completion_tokens,
                }
            });
            let log = crate::logs::RequestLog {
                request_id,
                timestamp: rustllm_core::now_secs(),
                key: mask_key(&api_key),
                key_alias: state.keys.get(&api_key).map(|vk| vk.key_alias.clone()),
                model: resp.model.clone(),
                prompt_tokens: resp.usage.prompt_tokens,
                completion_tokens: resp.usage.completion_tokens,
                cost,
                status: 200,
                duration_ms: started.elapsed().as_millis() as u64,
                stream: false,
            };
            state.logs.record(log.clone());
            crate::callbacks::fire_callbacks(&state.config.rustllm_settings.callbacks, &log);
            crate::persist::persist_if_configured(&state);
            Json(out).into_response()
        }
        Err(e) => {
            state.spend.finish_parallel(&api_key);
            state.metrics.inc_counter("rustllm_requests_total", &[("status", &e.http_status().to_string()), ("model", &model)]);
            error_response(&e)
        }
    }
}

/// POST /v1/images/generations — OpenAI image API forwarded to the
/// model's provider deployment.
async fn images_generations(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    let Some(model) = body["model"].as_str().map(|s| s.to_string()) else {
        return error_response(&LiteLLMError::BadRequest("missing field: model".into()));
    };
    if let Err(e) = state.keys.authenticate(Some(&api_key), &model) {
        return key_error_response(&e);
    }
    if let Err(resp) = preflight_limits(&state, &api_key) {
        return resp;
    }
    match state
        .router
        .passthrough(Some(&model), "images/generations", body)
        .await
    {
        Ok(resp) => {
            state.spend.record(&api_key, 0.0, 0);
            state.spend.finish_parallel(&api_key);
            state.metrics.inc_counter("rustllm_requests_total", &[("status", "200"), ("model", &model)]);
            Json(resp).into_response()
        }
        Err(e) => {
            state.spend.finish_parallel(&api_key);
            error_response(&e)
        }
    }
}

async fn key_generate(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let vk = state.keys.generate_extended(
        body["key_alias"].as_str().unwrap_or("default-key"),
        body["max_budget"].as_f64(),
        body["budget_duration"].as_str().and_then(valid_budget_duration),
        body.get("models").and_then(|m| m.as_array()).map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        }),
        body["rpm_limit"].as_u64().map(|v| v as u32),
        body["team_id"].as_str().map(|s| s.to_string()),
        body["expires_at"].as_u64(),
    );
    let mut response = vk.clone();
    if body.get("max_parallel_requests").is_some() || body.get("expires_at").is_some() {
        state.keys.update(&vk.key, &crate::keys::KeyPatch {
            budget_duration: None,
            team_id: None,
            max_budget: None,
            models: None,
            rpm_limit: None,
            max_parallel_requests: body["max_parallel_requests"].as_u64().map(|v| v as u32),
            expires_at: body["expires_at"].as_u64(),
            blocked: None,
        });
        if let Some(patched) = state.keys.get(&vk.key) {
            response = patched;
        }
    }
    crate::persist::persist_if_configured(&state);
    Json(serde_json::to_value(response).unwrap_or_default()).into_response()
}

async fn key_info(
    State(state): State<SharedState>,
    headers: HeaderMap,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let keys: Vec<Value> = state
        .keys
        .all_keys()
        .into_iter()
        .map(|vk| {
            let spend = state.spend.spend_of(&vk.key);
            json!({
                "key": mask_key(&vk.key),
                "alias": vk.key_alias,
                "team_id": vk.team_id,
                "max_budget": vk.max_budget,
                "spend": spend.total_spend,
                "total_requests": spend.total_requests,
                "rpm_limit": vk.rpm_limit,
                "models": vk.models,
                "blocked": vk.blocked,
            })
        })
        .collect();
    Json(json!({"keys": keys})).into_response()
}

fn mask_key(key: &str) -> String {
    if key.len() > 8 {
        format!("{}...{}", &key[..8], &key[key.len() - 4..])
    } else {
        key.to_string()
    }
}

async fn global_spend(
    State(state): State<SharedState>,
    headers: HeaderMap,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let (spend, requests, tokens) = state.spend.global_spend();
    Json(json!({
        "total_spend": spend,
        "total_requests": requests,
        "total_tokens": tokens,
    }))
    .into_response()
}

async fn legacy_completions(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    let model = match body["model"].as_str() {
        Some(m) => m.to_string(),
        None => return error_response(&LiteLLMError::BadRequest("missing field: model".into())),
    };
    if let Err(e) = state.keys.authenticate(Some(&api_key), &model) {
        return key_error_response(&e);
    }
    if !state.router.has_model(&model) {
        return error_response(&LiteLLMError::NotFound(format!(
            "model `{model}` not found; call GET /v1/models to see available models"
        )));
    }
    if let Err(resp) = preflight_limits(&state, &api_key) {
        return resp;
    }
    match state.router.completion(&model, body).await {
        Ok(resp) => {
            let usage = serde_json::from_value::<Usage>(
                resp.get("usage").cloned().unwrap_or(Value::Null),
            )
            .unwrap_or_default();
            let cost = state.router.usage_cost(&model, &usage);
            state.metrics.add_counter("rustllm_tokens_total", &[("direction", "prompt"), ("model", &model)], usage.prompt_tokens);
            state.metrics.add_counter("rustllm_tokens_total", &[("direction", "completion"), ("model", &model)], usage.completion_tokens);
            state.metrics.add_counter("rustllm_spend_dollars_total", &[], (cost * 1_000_000.0) as u64);
            state.metrics.inc_counter("rustllm_requests_total", &[("status", "200"), ("model", &model)]);
            state.spend.record(&api_key, cost, usage.total_tokens);
            crate::persist::persist_if_configured(&state);
            state.spend.finish_parallel(&api_key);
            Json(resp).into_response()
        }
        Err(e) => {
            state.metrics.inc_counter("rustllm_requests_total", &[("status", &e.http_status().to_string()), ("model", &model)]);
            state.spend.finish_parallel(&api_key);
            error_response(&e)
        }
    }
}

async fn openai_passthrough(
    State(state): State<SharedState>,
    headers: HeaderMap,
    path: axum::extract::Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    // any valid key may use management passthrough; model scoping applies
    // only when a model is named in the body
    let model = body.get("model").and_then(|v| v.as_str()).map(|s| s.to_string());
    if let Some(m) = &model {
        if let Err(e) = state.keys.authenticate(Some(&api_key), m) {
            return key_error_response(&e);
        }
    } else if state.keys.get(&api_key).is_none() && !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let path = match sanitize_passthrough_path(&path) {
        Some(p) => p,
        None => {
            return error_response(&LiteLLMError::BadRequest(
                "invalid passthrough path".into(),
            ))
        }
    };
    if let Err(resp) = preflight_limits(&state, &api_key) {
        return resp;
    }
    match state.router.passthrough(model.as_deref(), &path, body).await {
        Ok(resp) => {
            state.spend.finish_parallel(&api_key);
            Json(resp).into_response()
        }
        Err(e) => {
            state.spend.finish_parallel(&api_key);
            error_response(&e)
        }
    }
}

/// Restrict passthrough path segments to a conservative allowlist so the
/// path can never escape the provider base URL (no `..`, no slashes, no
/// percent-encoded or control characters).
fn sanitize_passthrough_path(path: &str) -> Option<String> {
    if path.is_empty() || path.len() > 128 {
        return None;
    }
    if !path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    if path.contains("..") {
        return None;
    }
    Some(path.to_string())
}

/// POST /team/budget — set the shared budget for a team (master only).
async fn team_budget(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let (Some(team), Some(budget)) = (
        body["team_id"].as_str(),
        body["max_budget"].as_f64(),
    ) else {
        return error_response(&LiteLLMError::BadRequest(
            "requires team_id and max_budget".into(),
        ));
    };
    state.keys.set_team_budget(team, budget);
    crate::persist::persist_if_configured(&state);
    Json(json!({"team_id": team, "max_budget": budget})).into_response()
}

async fn model_info(
    State(state): State<SharedState>,
    headers: HeaderMap,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let models: Vec<Value> = state
        .router
        .model_names()
        .into_iter()
        .map(|name| {
            let deployments: Vec<Value> = state
                .router
                .deployment_info(&name)
                .into_iter()
                .map(|(id, model, provider, weight)| {
                    json!({
                        "deployment_id": id,
                        "model": model,
                        "provider": provider,
                        "weight": weight.unwrap_or(1),
                    })
                })
                .collect();
            json!({"model_name": name, "deployments": deployments})
        })
        .collect();
    Json(json!({"models": models})).into_response()
}

async fn model_new(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let cfg: rustllm_router::ModelDeploymentConfig = match serde_json::from_value(body) {
        Ok(c) => c,
        Err(e) => return error_response(&LiteLLMError::BadRequest(format!("bad model config: {e}"))),
    };
    let key = cfg.rustllm_params.resolve_key();
    let provider = rustllm_router::construct_provider(
        &cfg.rustllm_params.model,
        cfg.rustllm_params.api_base.as_deref(),
        &key,
        &cfg.rustllm_params.extra,
    );
    let weight = cfg
        .rustllm_params
        .extra
        .get("weight")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);
    state
        .router
        .add_deployment(&cfg.model_name, provider, weight);
    Json(json!({"model_name": cfg.model_name, "added": true})).into_response()
}

async fn model_delete(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let Some(model) = body["model"].as_str() else {
        return error_response(&LiteLLMError::BadRequest("missing field: model".into()));
    };
    let removed = state.router.remove_model(model);
    if removed == 0 {
        return error_response(&LiteLLMError::NotFound(format!("model `{model}` not found")));
    }
    Json(json!({"model_name": model, "deleted": removed})).into_response()
}

async fn key_update(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let Some(key) = body["key"].as_str().map(|s| s.to_string()) else {
        return error_response(&LiteLLMError::BadRequest("missing field: key".into()));
    };
    let patch = crate::keys::KeyPatch {
        budget_duration: body["budget_duration"].as_str().map(|s| s.to_string()),
        team_id: body.get("team_id").map(|v| v.as_str().map(|s| s.to_string())),
        max_budget: body.get("max_budget").map(|v| v.as_f64()),
        models: body.get("models").and_then(|v| v.as_array()).map(|a| {
            Some(
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect::<Vec<_>>(),
            )
        }),
        rpm_limit: body["rpm_limit"].as_u64().map(|v| v as u32),
        max_parallel_requests: body["max_parallel_requests"].as_u64().map(|v| v as u32),
        expires_at: body["expires_at"].as_u64(),
        blocked: body["blocked"].as_bool(),
    };
    match state.keys.update(&key, &patch) {
        Some(vk) => {
            crate::persist::persist_if_configured(&state);
            Json(serde_json::to_value(vk).unwrap_or_default()).into_response()
        }
        None => error_response(&LiteLLMError::NotFound(format!("key not found"))),
    }
}

async fn spend_logs(
    State(state): State<SharedState>,
    headers: HeaderMap,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let logs = state.logs.recent(100);
    Json(json!({"logs": logs, "count": logs.len()})).into_response()
}

async fn metrics_endpoint(
    State(state): State<SharedState>,
    headers: HeaderMap,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if state.keys.authenticate_any(&api_key).is_err() {
        return auth_error(Some(&api_key));
    }
    let body = state.metrics.render();
    (
        [(axum::http::header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        body,
    )
        .into_response()
}

async fn team_spend(
    State(state): State<SharedState>,
    headers: HeaderMap,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    let teams = state.keys.all_keys();
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<Value> = Vec::new();
    for vk in &teams {
        let Some(team) = vk.team_id.clone() else { continue };
        if seen.contains(&team) {
            continue;
        }
        seen.push(team.clone());
        let keys = state.keys.keys_for_team(&team);
        let mut spend = 0.0f64;
        let mut requests = 0u64;
        let mut tokens = 0u64;
        let mut budget = 0.0f64;
        for k in &keys {
            let s = state.spend.spend_of(&k.key);
            spend += s.total_spend;
            requests += s.total_requests;
            tokens += s.total_tokens;
            budget += k.max_budget.unwrap_or(0.0);
        }
        out.push(json!({
            "team_id": team,
            "keys": keys.len(),
            "total_spend": spend,
            "total_requests": requests,
            "total_tokens": tokens,
            "total_budget": budget,
        }));
    }
    Json(json!({"teams": out})).into_response()
}

async fn block_key(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(api_key) = bearer(&headers) else {
        return auth_error(None);
    };
    if !state.keys.is_master(&api_key) {
        return auth_error(Some(&api_key));
    }
    match body["key"].as_str() {
        Some(k) => {
            state.keys.block(k);
            crate::persist::persist_if_configured(&state);
            Json(json!({"blocked": k})).into_response()
        }
        None => error_response(&LiteLLMError::BadRequest("missing field: key".into())),
    }
}

async fn not_found() -> Response {
    error_response(&LiteLLMError::NotFound("route not found".into()))
}

async fn dashboard() -> axum::response::Response {
    crate::ui::dashboard()
}

async fn dashboard_js() -> axum::response::Response {
    crate::ui::app_js()
}

async fn dashboard_css() -> axum::response::Response {
    crate::ui::app_css()
}

async fn root_redirect() -> axum::response::Response {
    crate::ui::redirect_to_ui()
}

pub fn build_app(state: SharedState) -> AxumRouter {
    AxumRouter::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/models", get(list_models))
        .route("/v1/messages", post(anthropic_messages))
        .route("/v1/images/generations", post(images_generations))
        .route("/v1/completions", post(legacy_completions))
        .route("/openai/{path}", post(openai_passthrough))
        .route("/health/liveliness", get(health_liveliness))
        .route("/health/readiness", get(health_readiness))
        .route("/key/generate", post(key_generate))
        .route("/model/info", get(model_info))
        .route("/model/new", post(model_new))
        .route("/model/delete", post(model_delete))
        .route("/key/info", get(key_info))
        .route("/team/spend", get(team_spend))
        .route("/team/budget", post(team_budget))
        .route("/key/update", post(key_update))
        .route("/key/block", post(block_key))
        .route("/global/spend", get(global_spend))
        .route("/spend/logs", get(spend_logs))
        .route("/metrics", get(metrics_endpoint))
        .route("/ui", get(dashboard))
        .route("/ui/app.js", get(dashboard_js))
        .route("/ui/app.css", get(dashboard_css))
        .route("/", get(root_redirect))
        .fallback(not_found)
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_full_chat_request() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "system", "content": "s"}, {"role": "user", "content": "hi"}],
            "stream": true,
            "temperature": 0.5,
            "top_p": 0.9,
            "max_tokens": 128,
            "stop": ["\n"],
            "user": "u1",
            "tools": [{"type": "function", "function": {"name": "f", "parameters": {"type": "object"}}}],
            "tool_choice": "auto",
            "response_format": {"type": "json_object"},
            "presence_penalty": 0.1
        });
        let r = parse_chat_request(&body).unwrap();
        assert_eq!(r.model, "gpt-4o");
        assert_eq!(r.messages.len(), 2);
        assert!(r.stream);
        assert_eq!(r.temperature, Some(0.5));
        assert_eq!(r.top_p, Some(0.9));
        assert_eq!(r.max_tokens, Some(128));
        assert_eq!(r.stop, Some(vec!["\n".into()]));
        assert_eq!(r.user.as_deref(), Some("u1"));
        assert_eq!(r.tools.as_ref().unwrap()[0].function.name, "f");
        assert_eq!(r.tool_choice, Some(json!("auto")));
        assert_eq!(r.extra.get("presence_penalty"), Some(&json!(0.1)));
    }

    #[test]
    fn accepts_max_completion_tokens_alias() {
        let body = json!({
            "model": "o1",
            "messages": [{"role": "user", "content": "hi"}],
            "max_completion_tokens": 4096
        });
        let r = parse_chat_request(&body).unwrap();
        assert_eq!(r.max_tokens, Some(4096));
    }

    #[test]
    fn rejects_missing_model_and_bad_messages() {
        assert!(parse_chat_request(&json!({"messages": []})).is_err());
        assert!(parse_chat_request(&json!({"model": "m"})).is_err());
        assert!(parse_chat_request(&json!({"model": "m", "messages": "not-a-list"})).is_err());
    }

    #[test]
    fn parses_multipart_content() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "look"},
                    {"type": "image_url", "image_url": {"url": "https://x/y.png"}}
                ]
            }]
        });
        let r = parse_chat_request(&body).unwrap();
        assert_eq!(r.messages.len(), 1);
        assert_eq!(r.messages[0].content.as_ref().unwrap().text(), "look");
    }

    #[test]
    fn mask_key_works() {
        assert_eq!(mask_key("sk-abcdefgh"), "sk-abcde...efgh");
        assert_eq!(mask_key("short"), "short");
    }
}

#[cfg(test)]
mod parsing_edge_tests {
    use super::*;

    #[test]
    fn parse_edge_empty_and_degenerate() {
        // empty messages array parses
        let r = parse_chat_request(&json!({"model": "m", "messages": []})).unwrap();
        assert!(r.messages.is_empty());
        // stream defaults to false
        assert!(!r.stream);
        // null optional fields do not error
        let r = parse_chat_request(&json!({
            "model": "m",
            "messages": [{"role": "user", "content": null}],
            "temperature": null,
            "tools": null,
            "stop": null,
        }))
        .unwrap();
        assert_eq!(r.temperature, None);
        assert!(r.messages[0].content.is_none());
    }

    #[test]
    fn parse_negative_and_out_of_range_numbers() {
        let r = parse_chat_request(&json!({
            "model": "m", "messages": [],
            "temperature": -1.5, "top_p": 2.0, "max_tokens": 999999999
        }))
        .unwrap();
        assert_eq!(r.temperature, Some(-1.5));
        assert_eq!(r.top_p, Some(2.0));
        assert_eq!(r.max_tokens, Some(999999999));
    }

    #[test]
    fn parse_stop_variants() {
        // stop as a plain string (OpenAI allows it) - current parser only
        // accepts an array; verify it does not panic
        let r = parse_chat_request(&json!({"model": "m", "messages": [], "stop": "END"}));
        assert!(r.is_ok(), "string stop should not error");
        let r = parse_chat_request(&json!({"model": "m", "messages": [], "stop": []})).unwrap();
        assert_eq!(r.stop, Some(vec![]));
    }

    #[test]
    fn parse_tool_choice_object() {
        let r = parse_chat_request(&json!({
            "model": "m", "messages": [],
            "tool_choice": {"type": "function", "function": {"name": "f"}}
        }))
        .unwrap();
        assert_eq!(r.tool_choice, Some(json!({"type": "function", "function": {"name": "f"}})));
    }

    #[test]
    fn parse_max_tokens_preferred_over_alias() {
        let r = parse_chat_request(&json!({
            "model": "m", "messages": [],
            "max_tokens": 100, "max_completion_tokens": 200
        }))
        .unwrap();
        assert_eq!(r.max_tokens, Some(100), "max_tokens wins when both present");
    }

    #[test]
    fn parse_extra_fields_isolated_from_known() {
        let r = parse_chat_request(&json!({
            "model": "m", "messages": [],
            "frequency_penalty": 0.5,
            "logprobs": true
        }))
        .unwrap();
        assert_eq!(r.extra.get("frequency_penalty"), Some(&json!(0.5)));
        assert_eq!(r.extra.get("logprobs"), Some(&json!(true)));
        // known fields never leak into extra
        assert!(r.extra.get("model").is_none());
        assert!(r.extra.get("messages").is_none());
        assert!(r.extra.get("stream").is_none());
    }

    #[test]
    fn mask_key_boundaries() {
        assert_eq!(mask_key("sk-12345678"), "sk-12345...5678");
        assert_eq!(mask_key("1234567890"), "12345678...7890");
        assert_eq!(mask_key("exactly9"), "exactly9");
    }
}
