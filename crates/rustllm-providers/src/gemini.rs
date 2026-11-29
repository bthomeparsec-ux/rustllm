use crate::Result;
use async_trait::async_trait;
use futures::StreamExt;
use rustllm_core::{
    gen_id, now_secs, ChatCompletionChoice, ChatCompletionChunk, ChatCompletionResponse, ChatProvider, ChatRequest,
    Deployment, EmbeddingRequest, EmbeddingResponse, LiteLLMError, Message, MessageContent, Role,
    StreamEvent, Usage,
};
use serde_json::{json, Value};
use std::pin::Pin;

pub struct GeminiProvider {
    deployment_id: String,
    pub model: String,
    pub api_base: String,
    pub api_key: String,
}

impl GeminiProvider {
    pub fn new(model: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self::with_base(model, "https://generativelanguage.googleapis.com/v1beta", api_key)
    }

    pub fn with_base(model: impl Into<String>, api_base: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            deployment_id: gen_id("dep"),
            model: model.into(),
            api_base: api_base.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
        }
    }

    fn url(&self, method: &str) -> String {
        let m = method.trim_end_matches('?');
        if method.contains('?') {
            format!("{}/models/{}:{}?alt=sse&key={}", self.api_base, self.model, m, self.api_key)
        } else {
            format!("{}/models/{}:{}?key={}", self.api_base, self.model, m, self.api_key)
        }
    }

    pub fn to_gemini(&self, req: &ChatRequest) -> Result<Value> {
        translate_request(req)
    }

    pub fn from_gemini(&self, v: &Value) -> ChatCompletionResponse {
        translate_response(&self.model, v, "chatcmpl-gemini")
    }
}

/// Shared request translation (Gemini API and Vertex AI use the same body
/// shape for generateContent / streamGenerateContent).
pub fn translate_request(req: &ChatRequest) -> Result<Value> {
    let system: Vec<Value> = req
        .messages
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| json!({
            "text": m.content.as_ref().map(|c| c.text()).unwrap_or_default(),
            "type": "text",
        }))
        .collect();
    let contents: Vec<Value> = req
        .messages
        .iter()
        .filter(|m| m.role != Role::System)
        .map(|m| {
            let role = if m.role == Role::Assistant { "model" } else { "user" };
            json!({
                "role": role,
                "parts": [{"text": m.content.as_ref().map(|c| c.text()).unwrap_or_default()}],
            })
        })
        .collect();
    let mut body = json!({"contents": contents});
    if !system.is_empty() {
        body["systemInstruction"] = json!({"parts": system});
    }
    let mut gen = json!({});
    if let Some(t) = req.temperature {
        gen["temperature"] = json!(t);
    }
    if let Some(p) = req.top_p {
        gen["topP"] = json!(p);
    }
    if let Some(m) = req.max_tokens {
        gen["maxOutputTokens"] = json!(m);
    }
    if let Some(stop) = &req.stop {
        gen["stopSequences"] = json!(stop);
    }
    body["generationConfig"] = gen;
    for (k, v) in &req.extra {
        body[k.as_str()] = v.clone();
    }
    Ok(body)
}

/// Shared response translation; `id_prefix` differs per provider.
pub fn translate_response(model: &str, v: &Value, id_prefix: &str) -> ChatCompletionResponse {
    let text: String = v["candidates"]
        .as_array()
        .and_then(|c| c.first())
        .and_then(|c| c["content"]["parts"].as_array())
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    let usage = Usage {
        prompt_tokens: v["usageMetadata"]["promptTokenCount"].as_u64().unwrap_or(0),
        completion_tokens: v["usageMetadata"]["candidatesTokenCount"].as_u64().unwrap_or(0),
        total_tokens: v["usageMetadata"]["totalTokenCount"].as_u64().unwrap_or(0),
    };
    ChatCompletionResponse {
        id: gen_id(id_prefix),
        object: "chat.completion".into(),
        created: now_secs(),
        model: model.to_string(),
        choices: vec![ChatCompletionChoice {
            index: 0,
            message: Message {
                role: Role::Assistant,
                content: if text.is_empty() { None } else { Some(MessageContent::Text(text)) },
                name: None,
                tool_calls: None,
                tool_call_id: None,
            },
            finish_reason: Some("stop".into()),
        }],
        usage,
    }
}

impl Deployment for GeminiProvider {
    fn id(&self) -> String {
        self.deployment_id.clone()
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn provider(&self) -> &str {
        "gemini"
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

#[async_trait]
impl ChatProvider for GeminiProvider {
    async fn chat(&self, req: &ChatRequest) -> Result<ChatCompletionResponse> {
        let client = crate::shared_client().clone();
        let resp = client
            .post(self.url("generateContent"))
            .json(&self.to_gemini(req)?)
            .send()
            .await
            .map_err(LiteLLMError::from)?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(LiteLLMError::Upstream { status: status.as_u16(), body });
        }
        let v: Value = resp.json().await.map_err(LiteLLMError::from)?;
        Ok(self.from_gemini(&v))
    }

    fn stream(&self, req: &ChatRequest) -> Pin<Box<dyn futures::Stream<Item = Result<StreamEvent>> + Send>> {
        let url = self.url("streamGenerateContent?alt=sse");
        let body = match self.to_gemini(req) {
            Ok(b) => b,
            Err(e) => return Box::pin(futures::stream::once(async move { Err(e) })),
        };
        let model = self.model.clone();
        let id = gen_id("chatcmpl-gemini");
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamEvent>>(64);
        tokio::spawn(async move {
            let client = crate::shared_client().clone();
            let resp = match client.post(&url).json(&body).send().await {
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
            let mut sse = crate::sse::SseStream::new(resp.bytes_stream());
            let mut usage = Usage::zero();
            while let Some(item) = sse.next().await {
                let line = match item {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                };
                let v: Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let provider = GeminiProvider {
                    deployment_id: String::new(),
                    model: model.clone(),
                    api_base: String::new(),
                    api_key: String::new(),
                };
                let full = provider.from_gemini(&v);
                usage.add(&full.usage);
                let content = full
                    .choices
                    .first()
                    .and_then(|c| c.message.content.as_ref().map(|c| c.text()))
                    .unwrap_or_default();
                let ev = StreamEvent::Chunk(ChatCompletionChunk {
                    id: id.clone(),
                    object: "chat.completion.chunk".into(),
                    created: now_secs(),
                    model: model.clone(),
                    choices: vec![rustllm_core::ChatCompletionChunkChoice {
                        index: 0,
                        delta: rustllm_core::DeltaMessage { role: None, content: Some(content), tool_calls: None },
                        finish_reason: None,
                    }],
                    usage: None,
                });
                if tx.send(Ok(ev)).await.is_err() {
                    return;
                }
            }
            let _ = tx.send(Ok(StreamEvent::Done(usage))).await;
        });
        Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx))
    }

    async fn embeddings(&self, _req: &EmbeddingRequest) -> Result<EmbeddingResponse> {
        Err(LiteLLMError::BadRequest("use batchEmbedContents via gemini passthrough; not yet implemented".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustllm_core::Message;

    fn provider() -> GeminiProvider {
        GeminiProvider::with_base("gemini-test", "http://127.0.0.1:9/v1beta", "k")
    }

    #[test]
    fn translates_roles_and_system() {
        let mut r = ChatRequest::new("gemini-test", vec![
            Message::system("sys"),
            Message::user("u"),
            Message::assistant("a"),
        ]);
        r.temperature = Some(0.5);
        r.max_tokens = Some(64);
        r.stop = Some(vec!["END".into()]);
        let v = provider().to_gemini(&r).unwrap();
        assert_eq!(v["systemInstruction"]["parts"][0]["text"], "sys");
        let contents = v["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 2);
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(v["generationConfig"]["temperature"], 0.5);
        assert_eq!(v["generationConfig"]["maxOutputTokens"], 64);
        assert_eq!(v["generationConfig"]["stopSequences"][0], "END");
    }

    #[test]
    fn urls_contain_key_and_method() {
        let p = provider();
        assert!(p.url("generateContent").contains(":generateContent?"));
        assert!(p.url("streamGenerateContent?alt=sse").contains(":streamGenerateContent?"));
        assert!(p.url("generateContent").ends_with("key=k"));
    }

    #[test]
    fn from_gemini_concatenates_parts_and_maps_usage() {
        let v = json!({
            "candidates": [{
                "content": {"parts": [{"text": "a"}, {"text": "b"}]},
                "finishReason": "STOP",
            }],
            "usageMetadata": {"promptTokenCount": 4, "candidatesTokenCount": 2, "totalTokenCount": 6},
        });
        let out = provider().from_gemini(&v);
        assert_eq!(out.choices[0].message.content.as_ref().unwrap().text(), "ab");
        assert_eq!(out.usage.prompt_tokens, 4);
        assert_eq!(out.usage.completion_tokens, 2);
        assert_eq!(out.usage.total_tokens, 6);
        assert_eq!(out.object, "chat.completion");
    }

    #[test]
    fn from_gemini_handles_missing_fields() {
        let out = provider().from_gemini(&json!({}));
        assert_eq!(out.choices[0].message.content, None);
        assert_eq!(out.usage.total_tokens, 0);
    }
}
