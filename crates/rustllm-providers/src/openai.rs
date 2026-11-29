use crate::sse::SseStream;
use crate::Result;
use async_trait::async_trait;
use futures::StreamExt;
use rustllm_core::{
    gen_id, ChatCompletionChunk, ChatCompletionResponse, ChatProvider, ChatRequest, Deployment,
    EmbeddingRequest, EmbeddingResponse, LiteLLMError, StreamEvent, Usage,
};
use serde_json::{json, Map, Value};
use std::pin::Pin;

/// OpenAI and every OpenAI-compatible endpoint (Azure OpenAI, vLLM, Ollama,
/// Together, Groq, DeepSeek, ... selected via `api_base` + `api_key`).
pub struct OpenAiProvider {
    deployment_id: String,
    pub model: String,
    pub api_base: String,
    pub api_key: String,
    pub api_version: Option<String>,
    pub deployment_name: Option<String>,
}

impl OpenAiProvider {
    pub fn new(model: impl Into<String>, api_base: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            deployment_id: gen_id("dep"),
            model: model.into(),
            api_base: api_base.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            api_version: None,
            deployment_name: None,
        }
    }

    pub fn azure(model: impl Into<String>, api_base: impl Into<String>, api_key: impl Into<String>, deployment: impl Into<String>, api_version: impl Into<String>) -> Self {
        Self {
            deployment_id: gen_id("dep"),
            model: model.into(),
            api_base: api_base.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            api_version: Some(api_version.into()),
            deployment_name: Some(deployment.into()),
        }
    }

    fn chat_url(&self) -> String {
        if let (Some(dep), Some(ver)) = (&self.deployment_name, &self.api_version) {
            format!(
                "{}/openai/deployments/{}/chat/completions?api-version={}",
                self.api_base, dep, ver
            )
        } else {
            format!("{}/chat/completions", self.api_base)
        }
    }

    fn embeddings_url(&self) -> String {
        if let (Some(dep), Some(ver)) = (&self.deployment_name, &self.api_version) {
            format!(
                "{}/openai/deployments/{}/embeddings?api-version={}",
                self.api_base, dep, ver
            )
        } else {
            format!("{}/embeddings", self.api_base)
        }
    }

    fn auth_headers(&self) -> reqwest::header::HeaderMap {
        let mut h = reqwest::header::HeaderMap::new();
        let key = if self.api_version.is_some() {
            format!("Bearer {}", self.api_key)
        } else {
            format!("Bearer {}", self.api_key)
        };
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&key) {
            h.insert(reqwest::header::AUTHORIZATION, v);
        }
        h
    }

    pub fn to_json(&self, req: &ChatRequest) -> Value {
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model));
        body.insert("messages".into(), json!(req.messages));
        body.insert("stream".into(), json!(req.stream));
        if let Some(t) = req.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(p) = req.top_p {
            body.insert("top_p".into(), json!(p));
        }
        if let Some(m) = req.max_tokens {
            body.insert("max_tokens".into(), json!(m));
        }
        if let Some(tools) = &req.tools {
            body.insert("tools".into(), json!(tools));
        }
        if let Some(tc) = &req.tool_choice {
            body.insert("tool_choice".into(), tc.clone());
        }
        if let Some(stop) = &req.stop {
            body.insert("stop".into(), json!(stop));
        }
        if let Some(u) = &req.user {
            body.insert("user".into(), json!(u));
        }
        if let Some(rf) = &req.response_format {
            body.insert("response_format".into(), rf.clone());
        }
        for (k, v) in &req.extra {
            body.insert(k.clone(), v.clone());
        }
        Value::Object(body)
    }
}

impl Deployment for OpenAiProvider {
    fn id(&self) -> String {
        self.deployment_id.clone()
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn provider(&self) -> &str {
        if self.api_version.is_some() { "azure" } else { "openai" }
    }
    fn cost_per_1k_input(&self) -> Option<f64> {
        rustllm_core::ModelPricing::lookup(&self.model)
            .and_then(|p| p.input_cost_per_token)
            .map(|c| c * 1000.0)
    }
    fn cost_per_1k_output(&self) -> Option<f64> {
        rustllm_core::ModelPricing::lookup(&self.model)
            .and_then(|p| p.output_cost_per_token)
            .map(|c| c * 1000.0)
    }
}

fn map_upstream(err: reqwest::Error, status_hint: Option<reqwest::StatusCode>) -> LiteLLMError {
    if err.is_timeout() {
        return LiteLLMError::Timeout(0);
    }
    if let Some(status) = err.status().or(status_hint) {
        LiteLLMError::Upstream { status: status.as_u16(), body: err.to_string() }
    } else {
        LiteLLMError::Other(err.to_string())
    }
}

#[async_trait]
impl ChatProvider for OpenAiProvider {
    async fn chat(&self, req: &ChatRequest) -> Result<ChatCompletionResponse> {
        let client = crate::shared_client().clone();
        let resp = client
            .post(self.chat_url())
            .headers(self.auth_headers())
            .json(&self.to_json(req))
            .send()
            .await
            .map_err(|e| map_upstream(e, None))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(LiteLLMError::Upstream { status: status.as_u16(), body });
        }
        let out: ChatCompletionResponse =
            resp.json().await.map_err(|e| map_upstream(e, Some(status)))?;
        Ok(out)
    }

    fn stream(&self, req: &ChatRequest) -> Pin<Box<dyn futures::Stream<Item = Result<StreamEvent>> + Send>> {
        let url = self.chat_url();
        let headers = self.auth_headers();
        let mut body = self.to_json(req);
        body["stream_options"] = json!({"include_usage": true});
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamEvent>>(64);
        tokio::spawn(async move {
            let client = crate::shared_client().clone();
            let resp = match client.post(&url).headers(headers).json(&body).send().await {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(Err(LiteLLMError::from(e))).await;
                    return;
                }
            };
            let status = resp.status();
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                let _ = tx.send(Err(LiteLLMError::Upstream { status: status.as_u16(), body: text })).await;
                return;
            }
            let mut sse = SseStream::new(resp.bytes_stream());
            let mut saw_any = false;
            while let Some(item) = sse.next().await {
                let line = match item {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                };
                if line == "[DONE]" {
                    let _ = tx.send(Ok(StreamEvent::Done(Usage::zero()))).await;
                    return;
                }
                let mut chunk: ChatCompletionChunk = match serde_json::from_str(&line) {
                    Ok(c) => c,
                    Err(_) => continue,
                };
                saw_any = true;
                if chunk.choices.is_empty() {
                    if let Some(u) = chunk.usage.take() {
                        let _ = tx.send(Ok(StreamEvent::Done(u))).await;
                    }
                    continue;
                }
                chunk.usage = None;
                if tx.send(Ok(StreamEvent::Chunk(chunk))).await.is_err() {
                    return;
                }
            }
            if !saw_any {
                let _ = tx.send(Ok(StreamEvent::Done(Usage::zero()))).await;
            }
        });
        Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx))
    }

    async fn completion(&self, mut body: Value) -> Result<Value> {
        let mut b = match body.take() {
            Value::Object(m) => m,
            _ => return Err(LiteLLMError::BadRequest("completion body must be an object".into())),
        };
        b.insert("model".into(), json!(self.model));
        let url = format!("{}/completions", self.api_base);
        let client = crate::shared_client().clone();
        let resp = client
            .post(url)
            .headers(self.auth_headers())
            .json(&Value::Object(b))
            .send()
            .await
            .map_err(|e| map_upstream(e, None))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(LiteLLMError::Upstream { status: status.as_u16(), body: text });
        }
        resp.json().await.map_err(|e| map_upstream(e, Some(status)))
    }

    async fn passthrough(&self, path: &str, body: Value) -> Result<Value> {
        if path.is_empty()
            || path.len() > 128
            || path.contains("..")
            || !path
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
        {
            return Err(rustllm_core::LiteLLMError::BadRequest(
                "invalid passthrough path".into(),
            ));
        }
        let url = format!("{}/{path}", self.api_base);
        let client = crate::shared_client().clone();
        let resp = client
            .post(url)
            .headers(self.auth_headers())
            .json(&body)
            .send()
            .await
            .map_err(|e| map_upstream(e, None))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(LiteLLMError::Upstream { status: status.as_u16(), body: text });
        }
        resp.json().await.map_err(|e| map_upstream(e, Some(status)))
    }

    async fn embeddings(&self, req: &EmbeddingRequest) -> Result<EmbeddingResponse> {
        let client = crate::shared_client().clone();
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model));
        body.insert("input".into(), req.input.clone());
        if let Some(d) = req.dimensions {
            body.insert("dimensions".into(), json!(d));
        }
        if let Some(u) = &req.user {
            body.insert("user".into(), json!(u));
        }
        let resp = client
            .post(self.embeddings_url())
            .headers(self.auth_headers())
            .json(&Value::Object(body))
            .send()
            .await
            .map_err(|e| map_upstream(e, None))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(LiteLLMError::Upstream { status: status.as_u16(), body });
        }
        resp.json().await.map_err(|e| map_upstream(e, Some(status)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustllm_core::{ChatRequest, Message};

    #[test]
    fn serializes_only_set_fields() {
        let mut r = ChatRequest::new("gpt-4o", vec![Message::user("hi")]);
        r.temperature = Some(0.5);
        r.max_tokens = Some(100);
        r.extra.insert("custom_field".into(), json!("x"));
        let v = OpenAiProvider::new("gpt-4o", "http://127.0.0.1:9/v1", "k").to_json(&r);
        assert_eq!(v["model"], "gpt-4o");
        assert_eq!(v["messages"][0]["role"], "user");
        assert_eq!(v["temperature"], 0.5);
        assert_eq!(v["max_tokens"], 100);
        assert_eq!(v["custom_field"], "x");
        assert!(!v.as_object().unwrap().contains_key("top_p"));
    }

    #[test]
    fn azure_urls_and_provider_tag() {
        let p = OpenAiProvider::azure(
            "gpt-4o",
            "https://x.openai.azure.com",
            "k",
            "my-deploy",
            "2024-02-01",
        );
        assert_eq!(p.provider(), "azure");
        assert!(p.chat_url().starts_with("https://x.openai.azure.com/openai/deployments/my-deploy/chat/completions?api-version=2024-02-01"));
        assert!(p.embeddings_url().contains("/embeddings?api-version="));
    }

    #[test]
    fn openai_urls_and_provider_tag() {
        let p = OpenAiProvider::new("m", "http://127.0.0.1:9/v1/", "k");
        assert_eq!(p.provider(), "openai");
        assert_eq!(p.chat_url(), "http://127.0.0.1:9/v1/chat/completions");
        assert_eq!(p.embeddings_url(), "http://127.0.0.1:9/v1/embeddings");
    }

    #[test]
    fn cost_from_catalog() {
        let p = OpenAiProvider::new("gpt-4o", "http://127.0.0.1:9/v1", "k");
        assert!(p.cost_per_1k_input().unwrap_or(0.0) > 0.0);
        assert!(p.cost_per_1k_output().unwrap_or(0.0) > 0.0);
        let usage = rustllm_core::Usage { prompt_tokens: 1000, completion_tokens: 1000, total_tokens: 2000 };
        assert!(p.cost(&usage) > 0.0);
    }
}
