use crate::error::now_secs;
use crate::error::Result;
use crate::types::{ChatCompletionChunk, ChatCompletionResponse, StreamEvent, Usage};
use futures::Stream;
use std::pin::Pin;
use std::sync::Arc;

/// A single provider deployment (model + credentials + endpoint).
pub trait Deployment: Send + Sync {
    fn id(&self) -> String;

    /// litellm model string, e.g. "gpt-4o", "anthropic/claude-sonnet-4-5".
    fn model(&self) -> &str;

    fn provider(&self) -> &str;

    fn cost_per_1k_input(&self) -> Option<f64> {
        None
    }
    fn cost_per_1k_output(&self) -> Option<f64> {
        None
    }

    fn cost(&self, usage: &Usage) -> f64 {
        let in_c = self.cost_per_1k_input().unwrap_or(0.0);
        let out_c = self.cost_per_1k_output().unwrap_or(0.0);
        usage.prompt_tokens as f64 / 1000.0 * in_c
            + usage.completion_tokens as f64 / 1000.0 * out_c
    }
}

/// Chat + embedding capabilities every provider adapter implements.
#[async_trait::async_trait]
pub trait ChatProvider: Deployment {
    async fn chat(&self, req: &crate::ChatRequest) -> Result<ChatCompletionResponse>;

    fn stream(
        &self,
        req: &crate::ChatRequest,
    ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send>>;

    async fn embeddings(&self, req: &crate::EmbeddingRequest)
        -> Result<crate::EmbeddingResponse>;

    /// Legacy OpenAI text completions (/v1/completions). Providers that do
    /// not support the endpoint return BadRequest by default.
    async fn completion(&self, _body: serde_json::Value) -> Result<serde_json::Value> {
        Err(crate::error::LiteLLMError::BadRequest(
            "provider does not support legacy completions".into(),
        ))
    }

    /// Raw passthrough for provider-native management endpoints
    /// (batches, files, fine-tuning). `path` is relative to the provider
    /// base URL, e.g. "batches".
    async fn passthrough(&self, _path: &str, _body: serde_json::Value) -> Result<serde_json::Value> {
        Err(crate::error::LiteLLMError::BadRequest(
            "provider does not support passthrough endpoints".into(),
        ))
    }
}

/// Shared helpers for building chunk responses.
pub fn final_chunk(id: &str, model: &str, usage: &Usage) -> StreamEvent {
    let chunk = ChatCompletionChunk {
        id: id.to_string(),
        object: "chat.completion.chunk".into(),
        created: now_secs(),
        model: model.to_string(),
        choices: vec![crate::ChatCompletionChunkChoice {
            index: 0,
            delta: crate::DeltaMessage { role: None, content: None, tool_calls: None },
            finish_reason: Some("stop".into()),
        }],
        usage: Some(usage.clone()),
    };
    StreamEvent::Chunk(chunk)
}

pub type Shared<T> = Arc<T>;
