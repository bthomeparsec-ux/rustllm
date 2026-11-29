//! Mock provider (litellm's `mock_response`): returns a canned completion
//! without any network traffic. Useful for testing, demos and load tests.

use litellm_core::error::Result;
use litellm_core::provider::{final_chunk, Deployment};
use litellm_core::StreamEvent;
use litellm_core::{
    ChatCompletionResponse, ChatProvider, ChatRequest, EmbeddingRequest, EmbeddingResponse,
    Role, Usage,
};
use std::pin::Pin;

pub struct MockProvider {
    id: String,
    model: String,
    response: String,
}

impl MockProvider {
    pub fn new(model: &str, response: &str) -> Self {
        Self {
            id: format!("mock-{model}"),
            model: model.to_string(),
            response: response.to_string(),
        }
    }

    fn usage(&self, req: &ChatRequest) -> Usage {
        let prompt: usize = req
            .messages
            .iter()
            .map(|m| m.content.as_ref().map(|c| c.text()).unwrap_or_default().len() / 4)
            .sum();
        Usage {
            prompt_tokens: prompt.max(1) as u64,
            completion_tokens: (self.response.len() / 4).max(1) as u64,
            total_tokens: (prompt + self.response.len() / 4).max(1) as u64,
        }
    }
}

impl Deployment for MockProvider {
    fn id(&self) -> String { self.id.clone() }
    fn model(&self) -> &str { &self.model }
    fn provider(&self) -> &str { "mock" }
}

#[async_trait::async_trait]
impl ChatProvider for MockProvider {
    async fn chat(&self, req: &ChatRequest) -> Result<ChatCompletionResponse> {
        Ok(ChatCompletionResponse {
            id: litellm_core::gen_id("chatcmpl-mock"),
            object: "chat.completion".into(),
            created: litellm_core::now_secs(),
            model: self.model.clone(),
            choices: vec![litellm_core::ChatCompletionChoice {
                index: 0,
                message: litellm_core::Message {
                    role: Role::Assistant,
                    content: Some(litellm_core::MessageContent::Text(self.response.clone())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                },
                finish_reason: Some("stop".into()),
            }],
            usage: self.usage(req),
        })
    }

    fn stream(
        &self,
        req: &ChatRequest,
    ) -> Pin<Box<dyn futures::Stream<Item = Result<StreamEvent>> + Send>> {
        let id = litellm_core::gen_id("chatcmpl-mock");
        let model = self.model.clone();
        let usage = self.usage(req);
        let text = self.response.clone();
        let s = futures::stream::iter(vec![
            Ok(StreamEvent::Chunk(litellm_core::ChatCompletionChunk {
                id: id.clone(),
                object: "chat.completion.chunk".into(),
                created: litellm_core::now_secs(),
                model: model.clone(),
                choices: vec![litellm_core::ChatCompletionChunkChoice {
                    index: 0,
                    delta: litellm_core::DeltaMessage {
                        role: Some(Role::Assistant),
                        content: Some(text),
                        tool_calls: None,
                    },
                    finish_reason: None,
                }],
                usage: None,
            })),
            Ok(final_chunk(&id, &model, &usage)),
        ]);
        Box::pin(s)
    }

    async fn embeddings(&self, req: &EmbeddingRequest) -> Result<EmbeddingResponse> {
        let n = match &req.input {
            serde_json::Value::String(s) => (s.len() / 16).max(1),
            serde_json::Value::Array(a) => a.len().max(1),
            _ => 1,
        };
        let dim = 8usize;
        let data: Vec<litellm_core::Embedding> = (0..n)
            .map(|i| litellm_core::Embedding {
                object: "embedding".into(),
                index: i as u32,
                embedding: (0..dim).map(|j| j as f32 + i as f32).collect(),
            })
            .collect();
        Ok(EmbeddingResponse {
            object: "list".into(),
            model: self.model.clone(),
            data,
            usage: Usage {
                prompt_tokens: n as u64 * 4,
                total_tokens: n as u64 * 4,
                completion_tokens: 0,
            },
        })
    }
}
