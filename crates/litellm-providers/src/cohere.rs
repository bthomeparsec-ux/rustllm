use crate::sse::SseStream;
use crate::Result;
use async_trait::async_trait;
use futures::StreamExt;
use litellm_core::{
    gen_id, now_secs, ChatCompletionChoice, ChatCompletionChunk, ChatCompletionChunkChoice,
    ChatCompletionResponse, ChatProvider, ChatRequest, DeltaMessage, Deployment,
    EmbeddingRequest, EmbeddingResponse, LiteLLMError, Message, MessageContent, Role,
    StreamEvent, Usage,
};
use serde_json::{json, Map, Value};
use std::pin::Pin;

pub const COHERE_DEFAULT_BASE: &str = "https://api.cohere.com/v2";

pub struct CohereProvider {
    deployment_id: String,
    pub model: String,
    pub api_base: String,
    pub api_key: String,
}

impl CohereProvider {
    pub fn new(model: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self::with_base(model, COHERE_DEFAULT_BASE, api_key)
    }

    pub fn with_base(model: impl Into<String>, api_base: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            deployment_id: gen_id("dep"),
            model: model.into(),
            api_base: api_base.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
        }
    }

    /// Translate OpenAI-style messages into Cohere v2 chat payload.
    pub fn to_cohere(&self, req: &ChatRequest) -> Result<Value> {
        let mut messages: Vec<Value> = Vec::new();
        for m in &req.messages {
            let text = m.content.as_ref().map(|c| c.text()).unwrap_or_default();
            let content: Value = match &m.content {
                Some(MessageContent::Text(t)) if !t.is_empty() => json!([{"type": "text", "text": t}]),
                _ => json!([]),
            };
            let content = if content.as_array().map(|a| a.is_empty()).unwrap_or(true) {
                json!([{"type": "text", "text": text}])
            } else {
                content
            };
            match m.role {
                Role::Tool => {
                    let call_id = m.tool_call_id.clone().unwrap_or_default();
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": [{"type": "tool_result", "tool_result_id": call_id, "content": text}],
                    }));
                }
                _ => {
                    let mut entry = Map::new();
                    entry.insert("role".into(), json!(m.role.to_string()));
                    entry.insert("content".into(), content);
                    if let Some(calls) = &m.tool_calls {
                        let tool_calls: Vec<Value> = calls
                            .iter()
                            .map(|c| {
                                json!({
                                    "id": c.id,
                                    "type": "function",
                                    "function": {
                                        "name": c.function.name,
                                        "arguments": serde_json::from_str::<Value>(&c.function.arguments).unwrap_or(json!({})),
                                    },
                                })
                            })
                            .collect();
                        entry.insert("tool_calls".into(), Value::Array(tool_calls));
                    }
                    messages.push(Value::Object(entry));
                }
            }
        }
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model));
        body.insert("messages".into(), Value::Array(messages));
        body.insert("stream".into(), json!(req.stream));
        if let Some(t) = req.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(p) = req.top_p {
            body.insert("p".into(), json!(p));
        }
        if let Some(m) = req.max_tokens {
            body.insert("max_tokens".into(), json!(m));
        }
        if let Some(stop) = &req.stop {
            body.insert("stop_sequences".into(), json!(stop));
        }
        if let Some(tools) = &req.tools {
            let tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.function.name,
                            "description": t.function.description.clone().unwrap_or_default(),
                            "parameters": t.function.parameters.clone().unwrap_or(json!({"type": "object"})),
                        },
                    })
                })
                .collect();
            body.insert("tools".into(), Value::Array(tools));
        }
        for (k, v) in &req.extra {
            body.insert(k.clone(), v.clone());
        }
        Ok(Value::Object(body))
    }

    /// Convert a Cohere v2 chat response into OpenAI ChatCompletionResponse.
    pub fn from_cohere(&self, v: &Value) -> ChatCompletionResponse {
        let mut text = String::new();
        let mut tool_calls = Vec::new();
        if let Some(content) = v["message"]["content"].as_array() {
            for part in content {
                match part["type"].as_str().unwrap_or_default() {
                    "text" => text.push_str(part["text"].as_str().unwrap_or_default()),
                    "tool_call" => {
                        tool_calls.push(litellm_core::ToolCall {
                            tool_type: "function".into(),
                            id: part["id"].as_str().unwrap_or_default().to_string(),
                            function: litellm_core::FunctionCall {
                                name: part["function"]["name"].as_str().unwrap_or_default().to_string(),
                                arguments: serde_json::to_string(&part["function"]["arguments"])
                                    .unwrap_or_default(),
                            },
                        });
                    }
                    _ => {}
                }
            }
        }
        if tool_calls.is_empty() {
            if let Some(calls) = v["message"]["tool_calls"].as_array() {
                for call in calls {
                    tool_calls.push(litellm_core::ToolCall {
                        tool_type: "function".into(),
                        id: call["id"].as_str().unwrap_or_default().to_string(),
                        function: litellm_core::FunctionCall {
                            name: call["function"]["name"].as_str().unwrap_or_default().to_string(),
                            arguments: serde_json::to_string(&call["function"]["arguments"])
                                .unwrap_or_default(),
                        },
                    });
                }
            }
        }
        let finish_reason = match v["message"]["finish_reason"].as_str() {
            Some("complete") => "stop",
            Some("max_tokens") => "length",
            Some("tool_call") | Some("tool_use") => "tool_calls",
            other => other.unwrap_or("stop"),
        };
        ChatCompletionResponse {
            id: v["id"].as_str().unwrap_or("chatcmpl-cohere").to_string(),
            object: "chat.completion".into(),
            created: now_secs(),
            model: self.model.clone(),
            choices: vec![ChatCompletionChoice {
                index: 0,
                message: Message {
                    role: Role::Assistant,
                    content: if text.is_empty() { None } else { Some(MessageContent::Text(text)) },
                    name: None,
                    tool_calls: if tool_calls.is_empty() { None } else { Some(tool_calls) },
                    tool_call_id: None,
                },
                finish_reason: Some(finish_reason.to_string()),
            }],
            usage: Usage {
                prompt_tokens: v["usage"]["billed_units"]["input_tokens"].as_u64().unwrap_or(0),
                completion_tokens: v["usage"]["billed_units"]["output_tokens"].as_u64().unwrap_or(0),
                total_tokens: v["usage"]["billed_units"]["input_tokens"].as_u64().unwrap_or(0)
                    + v["usage"]["billed_units"]["output_tokens"].as_u64().unwrap_or(0),
            },
        }
    }
}

impl Deployment for CohereProvider {
    fn id(&self) -> String {
        self.deployment_id.clone()
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn provider(&self) -> &str {
        "cohere"
    }
    fn cost_per_1k_input(&self) -> Option<f64> {
        litellm_core::ModelPricing::lookup(&self.model)
            .and_then(|p| p.input_cost_per_token)
            .map(|c| c * 1000.0)
    }
    fn cost_per_1k_output(&self) -> Option<f64> {
        litellm_core::ModelPricing::lookup(&self.model)
            .and_then(|p| p.output_cost_per_token)
            .map(|c| c * 1000.0)
    }
}

#[async_trait]
impl ChatProvider for CohereProvider {
    async fn chat(&self, req: &ChatRequest) -> Result<ChatCompletionResponse> {
        let mut body = self.to_cohere(req)?;
        body["stream"] = json!(false);
        let client = crate::shared_client().clone();
        let resp = client
            .post(format!("{}/chat", self.api_base))
            .bearer_auth(&self.api_key)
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
        Ok(self.from_cohere(&v))
    }

    fn stream(&self, req: &ChatRequest) -> Pin<Box<dyn futures::Stream<Item = Result<StreamEvent>> + Send>> {
        let url = format!("{}/chat", self.api_base);
        let body = match self.to_cohere(req) {
            Ok(mut b) => {
                b["stream"] = json!(true);
                b
            }
            Err(e) => return Box::pin(futures::stream::once(async move { Err(e) })),
        };
        let model = self.model.clone();
        let api_key = self.api_key.clone();
        let id = gen_id("chatcmpl-cohere");
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamEvent>>(64);
        tokio::spawn(async move {
            let client = crate::shared_client().clone();
            let resp = match client.post(&url).bearer_auth(&api_key).json(&body).send().await {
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
            let mut usage = Usage::zero();
            let mut started = false;
            macro_rules! chunk {
                ($delta:expr, $finish:expr) => {
                    ChatCompletionChunk {
                        id: id.clone(),
                        object: "chat.completion.chunk".into(),
                        created: now_secs(),
                        model: model.clone(),
                        choices: vec![ChatCompletionChunkChoice {
                            index: 0,
                            delta: $delta,
                            finish_reason: $finish,
                        }],
                        usage: None,
                    }
                };
            }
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
                let ev = match v["type"].as_str().unwrap_or_default() {
                    "content-start" => {
                        if !started {
                            started = true;
                            Some(StreamEvent::Chunk(chunk!(
                                DeltaMessage { role: Some(Role::Assistant), content: None, tool_calls: None },
                                None
                            )))
                        } else {
                            None
                        }
                    }
                    "content-delta" => {
                        started = true;
                        let text = v["delta"]["message"]["content"]["text"]
                            .as_str()
                            .or_else(|| v["delta"]["text"].as_str())
                            .unwrap_or_default();
                        Some(StreamEvent::Chunk(chunk!(
                            DeltaMessage { role: None, content: Some(text.to_string()), tool_calls: None },
                            None
                        )))
                    }
                    "tool-call-chunk" => {
                        started = true;
                        Some(StreamEvent::Chunk(chunk!(
                            DeltaMessage {
                                role: None,
                                content: None,
                                tool_calls: Some(vec![litellm_core::ToolCall {
                                    tool_type: "function".into(),
                                    id: v["delta"]["id"].as_str().unwrap_or_default().to_string(),
                                    function: litellm_core::FunctionCall {
                                        name: v["delta"]["name"].as_str().unwrap_or_default().to_string(),
                                        arguments: String::new(),
                                    },
                                }]),
                            },
                            None
                        )))
                    }
                    "tool-call-delta" => {
                        started = true;
                        let args = v["delta"]["arguments"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string();
                        Some(StreamEvent::Chunk(chunk!(
                            DeltaMessage {
                                role: None,
                                content: None,
                                tool_calls: Some(vec![litellm_core::ToolCall {
                                    tool_type: "function".into(),
                                    id: String::new(),
                                    function: litellm_core::FunctionCall {
                                        name: String::new(),
                                        arguments: args,
                                    },
                                }]),
                            },
                            None
                        )))
                    }
                    "message-end" => {
                        usage.prompt_tokens =
                            v["delta"]["usage"]["billed_units"]["input_tokens"].as_u64().unwrap_or(0);
                        usage.completion_tokens =
                            v["delta"]["usage"]["billed_units"]["output_tokens"].as_u64().unwrap_or(0);
                        usage.total_tokens = usage.prompt_tokens + usage.completion_tokens;
                        let finish = match v["delta"]["finish_reason"].as_str() {
                            Some("complete") => "stop",
                            Some("max_tokens") => "length",
                            Some("tool_call") => "tool_calls",
                            _ => "stop",
                        };
                        Some(StreamEvent::Chunk(chunk!(
                            DeltaMessage { role: None, content: None, tool_calls: None },
                            Some(finish.to_string())
                        )))
                    }
                    _ => None,
                };
                if let Some(ev) = ev {
                    if tx.send(Ok(ev)).await.is_err() {
                        return;
                    }
                }
            }
            let _ = tx.send(Ok(StreamEvent::Done(usage))).await;
        });
        Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx))
    }

    async fn embeddings(&self, _req: &EmbeddingRequest) -> Result<EmbeddingResponse> {
        Err(LiteLLMError::BadRequest(
            "cohere embeddings not yet implemented; use the v1 embeddings API passthrough".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use litellm_core::{ChatRequest, FunctionCall, Message, Tool, ToolCall};

    fn provider() -> CohereProvider {
        CohereProvider::with_base("command-r-plus", "http://127.0.0.1:9/v2", "k")
    }

    #[test]
    fn translates_roles_and_params() {
        let mut r = ChatRequest::new(
            "command-r-plus",
            vec![Message::system("sys"), Message::user("hi"), Message::assistant("yo")],
        );
        r.temperature = Some(0.3);
        r.top_p = Some(0.9);
        r.max_tokens = Some(128);
        r.stop = Some(vec!["\n".into()]);
        let v = provider().to_cohere(&r).unwrap();
        assert_eq!(v["model"], "command-r-plus");
        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["content"][0]["type"], "text");
        assert_eq!(msgs[2]["role"], "assistant");
        assert_eq!(v["temperature"], 0.3);
        assert_eq!(v["p"], 0.9);
        assert_eq!(v["max_tokens"], 128);
        assert_eq!(v["stop_sequences"][0], "\n");
    }

    #[test]
    fn translates_tool_calls_and_tool_results() {
        let mut assistant = Message::assistant("");
        assistant.tool_calls = Some(vec![ToolCall {
            tool_type: "function".into(),
            id: "tc1".into(),
            function: FunctionCall { name: "get_weather".into(), arguments: "{\"city\":\"SF\"}".into() },
        }]);
        let mut tool = Message::user("");
        tool.role = Role::Tool;
        tool.tool_call_id = Some("tc1".into());
        let mut r = ChatRequest::new("command-r-plus", vec![Message::user("w?"), assistant, tool]);
        r.tools = Some(vec![Tool {
            tool_type: "function".into(),
            function: litellm_core::Function {
                name: "get_weather".into(),
                description: Some("w".into()),
                parameters: Some(json!({"type": "object"})),
            },
        }]);
        let v = provider().to_cohere(&r).unwrap();
        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(msgs[1]["tool_calls"][0]["function"]["name"], "get_weather");
        assert_eq!(msgs[1]["tool_calls"][0]["function"]["arguments"]["city"], "SF");
        assert_eq!(msgs[2]["role"], "tool");
        assert_eq!(msgs[2]["tool_call_id"], "tc1");
        assert_eq!(v["tools"][0]["function"]["name"], "get_weather");
    }

    #[test]
    fn from_cohere_maps_text_tools_usage_finish() {
        let v = json!({
            "id": "chat-1",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "hi"},
                    {"type": "tool_call", "id": "tc2", "function": {"name": "f", "arguments": {"a": 1}}},
                ],
                "finish_reason": "tool_call",
            },
            "usage": {"billed_units": {"input_tokens": 3, "output_tokens": 4}},
        });
        let out = provider().from_cohere(&v);
        let msg = &out.choices[0].message;
        assert_eq!(msg.content.as_ref().unwrap().text(), "hi");
        let tc = msg.tool_calls.as_ref().unwrap();
        assert_eq!(tc[0].function.name, "f");
        assert_eq!(tc[0].function.arguments, "{\"a\":1}");
        assert_eq!(out.choices[0].finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(out.usage.prompt_tokens, 3);
        assert_eq!(out.usage.completion_tokens, 4);
        assert_eq!(out.usage.total_tokens, 7);
        assert_eq!(out.id, "chat-1");
    }

    #[test]
    fn from_cohere_handles_complete_and_missing() {
        let v = json!({
            "message": {"content": [{"type": "text", "text": "ok"}], "finish_reason": "complete"},
            "usage": {"billed_units": {"input_tokens": 1, "output_tokens": 2}},
        });
        let out = provider().from_cohere(&v);
        assert_eq!(out.choices[0].finish_reason.as_deref(), Some("stop"));
        let out = provider().from_cohere(&json!({}));
        assert_eq!(out.choices[0].message.content, None);
        assert_eq!(out.usage.total_tokens, 0);
    }

    #[tokio::test]
    async fn legacy_completions_not_supported() {
        let err = provider()
            .completion(serde_json::json!({"model": "command-r-plus", "prompt": "hi"}))
            .await
            .unwrap_err();
        assert!(matches!(err, LiteLLMError::BadRequest(_)));
    }
}
