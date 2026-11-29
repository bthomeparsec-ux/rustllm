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

pub const ANTHROPIC_VERSION: &str = "2023-06-01";

pub struct AnthropicProvider {
    deployment_id: String,
    pub model: String,
    pub api_base: String,
    pub api_key: String,
}

impl AnthropicProvider {
    pub fn new(model: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self::with_base(model, "https://api.anthropic.com/v1", api_key)
    }

    pub fn with_base(model: impl Into<String>, api_base: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            deployment_id: gen_id("dep"),
            model: model.into(),
            api_base: api_base.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
        }
    }

    /// Translate OpenAI-style messages into Anthropic /v1/messages payload.
    pub fn to_anthropic(&self, req: &ChatRequest) -> Result<Value> {
        let mut system_parts: Vec<Value> = Vec::new();
        let mut messages: Vec<Value> = Vec::new();
        for m in &req.messages {
            match m.role {
                Role::System => system_parts.push(json!({
                    "type": "text",
                    "text": m.content.as_ref().map(|c| c.text()).unwrap_or_default(),
                })),
                Role::User => messages.push(json!({
                    "role": "user",
                    "content": m.content.as_ref().map(|c| c.text()).unwrap_or_default(),
                })),
                Role::Assistant => {
                    let mut blocks: Vec<Value> = Vec::new();
                    if let Some(c) = &m.content {
                        let t = c.text();
                        if !t.is_empty() {
                            blocks.push(json!({"type": "text", "text": t}));
                        }
                    }
                    if let Some(calls) = &m.tool_calls {
                        for call in calls {
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": call.id,
                                "name": call.function.name,
                                "input": serde_json::from_str::<Value>(&call.function.arguments)
                                    .unwrap_or(json!({})),
                            }));
                        }
                    }
                    messages.push(json!({"role": "assistant", "content": blocks}));
                }
                Role::Tool => messages.push(json!({
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                        "content": m.content.as_ref().map(|c| c.text()).unwrap_or_default(),
                    }],
                })),
            }
        }
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model));
        body.insert("messages".into(), Value::Array(messages));
        body.insert("max_tokens".into(), json!(req.max_tokens.unwrap_or(4096)));
        body.insert("stream".into(), json!(req.stream));
        if !system_parts.is_empty() {
            body.insert("system".into(), Value::Array(system_parts));
        }
        if let Some(t) = req.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(p) = req.top_p {
            body.insert("top_p".into(), json!(p));
        }
        if let Some(stop) = &req.stop {
            body.insert("stop_sequences".into(), json!(stop));
        }
        if let Some(tools) = &req.tools {
            let tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.function.name,
                        "description": t.function.description.clone().unwrap_or_default(),
                        "input_schema": t.function.parameters.clone().unwrap_or(json!({"type": "object"})),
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

    fn headers(&self) -> reqwest::header::HeaderMap {
        let mut h = reqwest::header::HeaderMap::new();
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&self.api_key) {
            h.insert("x-api-key", v);
        }
        h.insert(
            "anthropic-version",
            reqwest::header::HeaderValue::from_static(ANTHROPIC_VERSION),
        );
        h
    }

    /// Convert an Anthropic response into OpenAI ChatCompletionResponse.
    pub fn from_anthropic(&self, v: &Value) -> ChatCompletionResponse {
        let id = v["id"].as_str().unwrap_or("chatcmpl-anthropic").to_string();
        let mut tool_calls = Vec::new();
        let mut text = String::new();
        if let Some(blocks) = v["content"].as_array() {
            for b in blocks {
                match b["type"].as_str().unwrap_or_default() {
                    "text" => text.push_str(b["text"].as_str().unwrap_or_default()),
                    "tool_use" => tool_calls.push(litellm_core::ToolCall {
                        tool_type: "function".into(),
                        id: b["id"].as_str().unwrap_or_default().to_string(),
                        function: litellm_core::FunctionCall {
                            name: b["name"].as_str().unwrap_or_default().to_string(),
                            arguments: serde_json::to_string(&b["input"]).unwrap_or_default(),
                        },
                    }),
                    _ => {}
                }
            }
        }
        let stop_reason = match v["stop_reason"].as_str() {
            Some("end_turn") => "stop",
            Some("max_tokens") => "length",
            Some("tool_use") => "tool_calls",
            other => other.unwrap_or("stop"),
        };
        let usage = Usage {
            prompt_tokens: v["usage"]["input_tokens"].as_u64().unwrap_or(0),
            completion_tokens: v["usage"]["output_tokens"].as_u64().unwrap_or(0),
            total_tokens: v["usage"]["input_tokens"].as_u64().unwrap_or(0)
                + v["usage"]["output_tokens"].as_u64().unwrap_or(0),
        };
        ChatCompletionResponse {
            id,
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
                finish_reason: Some(stop_reason.to_string()),
            }],
            usage,
        }
    }
}

impl Deployment for AnthropicProvider {
    fn id(&self) -> String {
        self.deployment_id.clone()
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn provider(&self) -> &str {
        "anthropic"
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
impl ChatProvider for AnthropicProvider {
    async fn chat(&self, req: &ChatRequest) -> Result<ChatCompletionResponse> {
        let mut body = self.to_anthropic(req)?;
        body["stream"] = json!(false);
        let client = crate::shared_client().clone();
        let resp = client
            .post(format!("{}/messages", self.api_base))
            .headers(self.headers())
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
        Ok(self.from_anthropic(&v))
    }

    fn stream(&self, req: &ChatRequest) -> Pin<Box<dyn futures::Stream<Item = Result<StreamEvent>> + Send>> {
        let url = format!("{}/messages", self.api_base);
        let headers = self.headers();
        let body = match self.to_anthropic(req) {
            Ok(mut b) => {
                b["stream"] = json!(true);
                b
            }
            Err(e) => return Box::pin(futures::stream::once(async move { Err(e) })),
        };
        let model = self.model.clone();
        let id = gen_id("chatcmpl-anthropic");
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
            let mut tool_index: Option<u32> = None;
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
                    "message_start" => {
                        usage.prompt_tokens = v["message"]["usage"]["input_tokens"].as_u64().unwrap_or(0);
                        started = true;
                        Some(StreamEvent::Chunk(chunk!(
                            DeltaMessage { role: Some(Role::Assistant), content: None, tool_calls: None },
                            None
                        )))
                    }
                    "content_block_start" => {
                        if v["content_block"]["type"] == "tool_use" {
                            tool_index = Some(v["index"].as_u64().unwrap_or(0) as u32);
                            Some(StreamEvent::Chunk(chunk!(
                                DeltaMessage {
                                    role: None,
                                    content: None,
                                    tool_calls: Some(vec![litellm_core::ToolCall {
                                        tool_type: "function".into(),
                                        id: v["content_block"]["id"].as_str().unwrap_or_default().to_string(),
                                        function: litellm_core::FunctionCall {
                                            name: v["content_block"]["name"].as_str().unwrap_or_default().to_string(),
                                            arguments: String::new(),
                                        },
                                    }]),
                                },
                                None
                            )))
                        } else {
                            None
                        }
                    }
                    "content_block_delta" => {
                        if let Some(text) = v["delta"]["text"].as_str() {
                            Some(StreamEvent::Chunk(chunk!(
                                DeltaMessage { role: None, content: Some(text.to_string()), tool_calls: None },
                                None
                            )))
                        } else if let Some(args) = v["delta"]["partial_json"].as_str() {
                            let _ = tool_index;
                            Some(StreamEvent::Chunk(chunk!(
                                DeltaMessage {
                                    role: None,
                                    content: None,
                                    tool_calls: Some(vec![litellm_core::ToolCall {
                                        tool_type: "function".into(),
                                        id: String::new(),
                                        function: litellm_core::FunctionCall {
                                            name: String::new(),
                                            arguments: args.to_string(),
                                        },
                                    }]),
                                },
                                None
                            )))
                        } else {
                            None
                        }
                    }
                    "message_delta" => {
                        usage.completion_tokens = v["usage"]["output_tokens"].as_u64().unwrap_or(0);
                        usage.total_tokens = usage.prompt_tokens + usage.completion_tokens;
                        let stop = match v["delta"]["stop_reason"].as_str() {
                            Some("end_turn") => "stop",
                            Some("max_tokens") => "length",
                            Some("tool_use") => "tool_calls",
                            _ => "stop",
                        };
                        Some(StreamEvent::Chunk(chunk!(
                            DeltaMessage { role: None, content: None, tool_calls: None },
                            Some(stop.to_string())
                        )))
                    }
                    "message_stop" => Some(StreamEvent::Done(usage.clone())),
                    _ => None,
                };
                if let Some(ev) = ev {
                    if tx.send(Ok(ev)).await.is_err() {
                        return;
                    }
                }
            }
            if !started {
                let _ = tx.send(Err(LiteLLMError::Other("anthropic stream ended without message_start".into()))).await;
            }
        });
        Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx))
    }

    async fn embeddings(&self, _req: &EmbeddingRequest) -> Result<EmbeddingResponse> {
        Err(LiteLLMError::BadRequest("anthropic does not support embeddings".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::AnthropicProvider;
    use litellm_core::{ChatRequest, FunctionCall, Message, Role, Tool, ToolCall};

    fn provider() -> AnthropicProvider {
        AnthropicProvider::with_base("claude-test", "http://127.0.0.1:9/v1", "k")
    }

    fn req(messages: Vec<Message>) -> ChatRequest {
        let mut r = ChatRequest::new("claude-test", messages);
        r.max_tokens = Some(100);
        r.temperature = Some(0.7);
        r
    }

    #[test]
    fn translates_system_user_assistant() {
        let r = req(vec![
            Message::system("be terse"),
            Message::user("hi"),
            Message::assistant("hello"),
        ]);
        let v = provider().to_anthropic(&r).unwrap();
        assert_eq!(v["system"][0]["text"], "be terse");
        assert_eq!(v["messages"].as_array().unwrap().len(), 2);
        assert_eq!(v["messages"][0]["role"], "user");
        assert_eq!(v["messages"][1]["role"], "assistant");
        assert_eq!(v["max_tokens"], 100);
        assert_eq!(v["temperature"], 0.7);
    }

    #[test]
    fn defaults_max_tokens() {
        let r = ChatRequest::new("claude-test", vec![Message::user("hi")]);
        let v = provider().to_anthropic(&r).unwrap();
        assert_eq!(v["max_tokens"], 4096);
    }

    #[test]
    fn translates_tool_calls_and_tool_results() {
        let mut assistant = Message::assistant("calling");
        assistant.tool_calls = Some(vec![ToolCall {
            tool_type: "function".into(),
            id: "tu1".into(),
            function: FunctionCall { name: "get_weather".into(), arguments: "{\"city\":\"SF\"}".into() },
        }]);
        let mut tool = Message::user("");
        tool.role = Role::Tool;
        tool.tool_call_id = Some("tu1".into());
        let r = req(vec![Message::user("weather?"), assistant, tool]);
        let v = provider().to_anthropic(&r).unwrap();
        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(msgs[1]["content"][0]["type"], "text");
        assert_eq!(msgs[1]["content"][1]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][1]["input"]["city"], "SF");
        assert_eq!(msgs[2]["content"][0]["type"], "tool_result");
        assert_eq!(msgs[2]["content"][0]["tool_use_id"], "tu1");
    }

    #[test]
    fn translates_tool_definitions() {
        let mut r = req(vec![Message::user("weather?")]);
        r.tools = Some(vec![Tool {
            tool_type: "function".into(),
            function: litellm_core::Function {
                name: "get_weather".into(),
                description: Some("Get weather".into()),
                parameters: Some(serde_json::json!({"type": "object", "properties": {}})),
            },
        }]);
        let v = provider().to_anthropic(&r).unwrap();
        assert_eq!(v["tools"][0]["name"], "get_weather");
        assert_eq!(v["tools"][0]["input_schema"]["type"], "object");
    }

    #[test]
    fn from_anthropic_maps_text_tools_usage_stop() {
        let v = serde_json::json!({
            "id": "msg_1",
            "content": [
                {"type": "text", "text": "sure"},
                {"type": "tool_use", "id": "tu2", "name": "f", "input": {"a": 1}},
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 11, "output_tokens": 7},
        });
        let out = provider().from_anthropic(&v);
        let msg = &out.choices[0].message;
        assert_eq!(msg.content.as_ref().unwrap().text(), "sure");
        let tc = msg.tool_calls.as_ref().unwrap();
        assert_eq!(tc[0].function.name, "f");
        assert_eq!(tc[0].function.arguments, "{\"a\":1}");
        assert_eq!(out.choices[0].finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(out.usage.prompt_tokens, 11);
        assert_eq!(out.usage.completion_tokens, 7);
        assert_eq!(out.usage.total_tokens, 18);
        assert_eq!(out.id, "msg_1");
    }

    #[test]
    fn from_anthropic_maps_length_stop() {
        let v = serde_json::json!({
            "id": "msg_2",
            "content": [{"type": "text", "text": "x"}],
            "stop_reason": "max_tokens",
            "usage": {"input_tokens": 1, "output_tokens": 2},
        });
        let out = provider().from_anthropic(&v);
        assert_eq!(out.choices[0].finish_reason.as_deref(), Some("length"));
        assert_eq!(out.object, "chat.completion");
    }
}

#[cfg(test)]
mod completion_tests {
    use super::*;
    use crate::anthropic::AnthropicProvider;

    #[tokio::test]
    async fn legacy_completions_not_supported() {
        let p = AnthropicProvider::with_base("claude-test", "http://127.0.0.1:9/v1", "k");
        let err = p
            .completion(serde_json::json!({"model": "claude-test", "prompt": "hi"}))
            .await
            .unwrap_err();
        assert!(matches!(err, LiteLLMError::BadRequest(_)), "got: {err}");
    }
}
