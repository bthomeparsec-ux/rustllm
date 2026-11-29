//! Google Vertex AI adapter (publishers/google/models Gemini endpoints).
//! Shares the Gemini wire format via `gemini::translate_request/response`;
//! differs in endpoint shape and auth (OAuth bearer token).

use crate::Result;
use async_trait::async_trait;
use futures::StreamExt;
use rustllm_core::{
    gen_id, now_secs, ChatCompletionChunk, ChatCompletionChunkChoice, ChatCompletionResponse,
    ChatProvider, ChatRequest, DeltaMessage, Deployment, EmbeddingRequest, EmbeddingResponse,
    LiteLLMError, StreamEvent, Usage,
};
use serde_json::Value;
use std::pin::Pin;

pub struct VertexProvider {
    deployment_id: String,
    pub model: String,
    pub project: String,
    pub region: String,
    pub access_token: String,
    pub api_base: String,
}

impl VertexProvider {
    pub fn new(
        model: impl Into<String>,
        project: impl Into<String>,
        region: impl Into<String>,
        access_token: impl Into<String>,
    ) -> Self {
        let region: String = region.into();
        let base = format!("https://{region}-aiplatform.googleapis.com/v1");
        Self {
            deployment_id: gen_id("dep"),
            model: model.into(),
            project: project.into(),
            region,
            access_token: access_token.into(),
            api_base: base,
        }
    }

    /// Test/override variant with an explicit base URL.
    pub fn with_base(
        model: impl Into<String>,
        project: impl Into<String>,
        region: impl Into<String>,
        access_token: impl Into<String>,
        api_base: impl Into<String>,
    ) -> Self {
        Self {
            deployment_id: gen_id("dep"),
            model: model.into(),
            project: project.into(),
            region: region.into(),
            access_token: access_token.into(),
            api_base: api_base.into().trim_end_matches('/').to_string(),
        }
    }

    pub fn method_url(&self, method: &str, sse: bool) -> String {
        let suffix = if sse { format!("{method}?alt=sse") } else { method.to_string() };
        format!(
            "{}/projects/{}/locations/{}/publishers/google/models/{}:{}",
            self.api_base, self.project, self.region, self.model, suffix
        )
    }
}

impl Deployment for VertexProvider {
    fn id(&self) -> String {
        self.deployment_id.clone()
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn provider(&self) -> &str {
        "vertex_ai"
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
impl ChatProvider for VertexProvider {
    async fn chat(&self, req: &ChatRequest) -> Result<ChatCompletionResponse> {
        let body = crate::gemini::translate_request(req)?;
        let client = crate::shared_client().clone();
        let resp = client
            .post(self.method_url("generateContent", false))
            .bearer_auth(&self.access_token)
            .json(&body)
            .send()
            .await
            .map_err(LiteLLMError::from)?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(LiteLLMError::Upstream { status: status.as_u16(), body: text });
        }
        let v: Value = resp.json().await.map_err(LiteLLMError::from)?;
        Ok(crate::gemini::translate_response(
            &self.model,
            &v,
            "chatcmpl-vertex",
        ))
    }

    fn stream(&self, req: &ChatRequest) -> Pin<Box<dyn futures::Stream<Item = Result<StreamEvent>> + Send>> {
        let body = match crate::gemini::translate_request(req) {
            Ok(b) => b,
            Err(e) => return Box::pin(futures::stream::once(async move { Err(e) })),
        };
        let url = self.method_url("streamGenerateContent", true);
        let token = self.access_token.clone();
        let model = self.model.clone();
        let id = gen_id("chatcmpl-vertex");
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamEvent>>(64);
        tokio::spawn(async move {
            let client = crate::shared_client().clone();
            let resp = match client
                .post(url)
                .bearer_auth(&token)
                .json(&body)
                .send()
                .await
            {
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
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                let full = crate::gemini::translate_response(&model, &v, "chatcmpl-vertex");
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
                    choices: vec![ChatCompletionChunkChoice {
                        index: 0,
                        delta: DeltaMessage { role: None, content: Some(content), tool_calls: None },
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
        Err(LiteLLMError::BadRequest(
            "vertex ai embeddings not yet implemented (text-embedding API)".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustllm_core::Message;
    use serde_json::json;

    fn provider() -> VertexProvider {
        VertexProvider::with_base(
            "gemini-2.0-flash",
            "my-project",
            "us-central1",
            "ya29.test-token",
            "http://127.0.0.1:9/v1",
        )
    }

    #[test]
    fn urls_match_vertex_shape() {
        let p = provider();
        assert_eq!(
            p.method_url("generateContent", false),
            "http://127.0.0.1:9/v1/projects/my-project/locations/us-central1/publishers/google/models/gemini-2.0-flash:generateContent"
        );
        assert_eq!(
            p.method_url("streamGenerateContent", true),
            "http://127.0.0.1:9/v1/projects/my-project/locations/us-central1/publishers/google/models/gemini-2.0-flash:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn default_base_is_regional_googleapis() {
        let p = VertexProvider::new("gemini-2.0-flash", "proj", "europe-west4", "tok");
        assert_eq!(
            p.method_url("generateContent", false),
            "https://europe-west4-aiplatform.googleapis.com/v1/projects/proj/locations/europe-west4/publishers/google/models/gemini-2.0-flash:generateContent"
        );
        assert_eq!(p.provider(), "vertex_ai");
    }

    #[test]
    fn translation_shared_with_gemini() {
        let mut r = ChatRequest::new(
            "gemini-2.0-flash",
            vec![Message::system("sys"), Message::user("hi")],
        );
        r.temperature = Some(0.1);
        let v = crate::gemini::translate_request(&r).unwrap();
        assert_eq!(v["systemInstruction"]["parts"][0]["text"], "sys");
        assert_eq!(v["contents"][0]["role"], "user");
        assert_eq!(v["generationConfig"]["temperature"], 0.1);
        let resp = crate::gemini::translate_response(
            "gemini-2.0-flash",
            &json!({
                "candidates": [{"content": {"parts": [{"text": "ok"}]}}],
                "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 2, "totalTokenCount": 5}
            }),
            "chatcmpl-vertex",
        );
        assert_eq!(resp.choices[0].message.content.as_ref().unwrap().text(), "ok");
        assert_eq!(resp.usage.total_tokens, 5);
        assert!(resp.id.starts_with("chatcmpl-vertex"));
    }

    #[tokio::test]
    async fn legacy_completions_not_supported() {
        let err = provider()
            .completion(serde_json::json!({"model": "m", "prompt": "x"}))
            .await
            .unwrap_err();
        assert!(matches!(err, LiteLLMError::BadRequest(_)));
    }
}
