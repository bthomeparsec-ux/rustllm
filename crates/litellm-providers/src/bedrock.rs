//! AWS Bedrock Converse API adapter with SigV4 signing and event-stream
//! streaming. Verified signing against the official AWS SigV4 test suite.

use crate::eventstream::EventStreamDecoder;
use crate::sigv4::{self, SigV4Credentials};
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

pub const BEDROCK_SERVICE: &str = "bedrock";

pub struct BedrockProvider {
    deployment_id: String,
    pub model: String,
    pub region: String,
    pub creds: SigV4Credentials,
}

impl BedrockProvider {
    pub fn new(
        model: impl Into<String>,
        region: impl Into<String>,
        access_key: impl Into<String>,
        secret_key: impl Into<String>,
        session_token: Option<String>,
    ) -> Self {
        let region: String = region.into();
        Self {
            deployment_id: gen_id("dep"),
            model: model.into(),
            region: region.clone(),
            creds: SigV4Credentials {
                access_key: access_key.into(),
                secret_key: secret_key.into(),
                session_token,
                region,
                service: BEDROCK_SERVICE.into(),
            },
        }
    }

    fn host(&self) -> String {
        format!("bedrock-runtime.{}.amazonaws.com", self.region)
    }

    fn url(&self, signed: &sigv4::SignedRequest) -> String {
        format!("https://{}{}", self.host(), signed.canonical_path)
    }

    /// Timestamp in SigV4 format (YYYYMMDDThhmmssZ) from unix seconds.
    fn amz_datetime(secs: u64) -> String {
        let days_since_epoch = secs / 86400;
        let (year, month, day) = civil_from_days(days_since_epoch as i64);
        let rem = secs % 86400;
        format!(
            "{year:04}{month:02}{day:02}T{hour:02}{min:02}{sec:02}Z",
            hour = rem / 3600,
            min = (rem % 3600) / 60,
            sec = rem % 60
        )
    }

    /// Translate an OpenAI-style request into a Bedrock Converse payload.
    pub fn to_converse(&self, req: &ChatRequest) -> Value {
        let mut system: Vec<Value> = Vec::new();
        let mut messages: Vec<Value> = Vec::new();
        for m in &req.messages {
            match m.role {
                Role::System => system.push(json!({"text": m.content.as_ref().map(|c| c.text()).unwrap_or_default()})),
                Role::User => {
                    let mut blocks: Vec<Value> = Vec::new();
                    if let Some(MessageContent::Parts(parts)) = &m.content {
                        for part in parts {
                            if let litellm_core::ContentPart::Text { text, .. } = part {
                                blocks.push(json!({"text": text}));
                            }
                            // image parts are not translated yet
                        }
                    }
                    let text = m.content.as_ref().map(|c| c.text()).unwrap_or_default();
                    if blocks.is_empty() && !text.is_empty() {
                        blocks.push(json!({"text": text}));
                    }
                    if blocks.is_empty() {
                        blocks.push(json!({"text": ""}));
                    }
                    messages.push(json!({"role": "user", "content": blocks}));
                }
                Role::Assistant => {
                    let mut blocks: Vec<Value> = Vec::new();
                    let text = m.content.as_ref().map(|c| c.text()).unwrap_or_default();
                    if !text.is_empty() {
                        blocks.push(json!({"text": text}));
                    }
                    if let Some(calls) = &m.tool_calls {
                        for call in calls {
                            blocks.push(json!({
                                "toolUse": {
                                    "toolUseId": call.id,
                                    "name": call.function.name,
                                    "input": serde_json::from_str::<Value>(&call.function.arguments)
                                        .unwrap_or(json!({})),
                                }
                            }));
                        }
                    }
                    if blocks.is_empty() {
                        blocks.push(json!({"text": ""}));
                    }
                    messages.push(json!({"role": "assistant", "content": blocks}));
                }
                Role::Tool => {
                    let call_id = m.tool_call_id.clone().unwrap_or_default();
                    let text = m.content.as_ref().map(|c| c.text()).unwrap_or_default();
                    messages.push(json!({
                        "role": "user",
                        "content": [{
                            "toolResult": {
                                "toolUseId": call_id,
                                "content": [{"text": text}],
                                "status": "success",
                            }
                        }]
                    }));
                }
            }
        }
        let mut body = Map::new();
        body.insert("messages".into(), Value::Array(messages));
        if !system.is_empty() {
            body.insert("system".into(), Value::Array(system));
        }
        let mut inference = Map::new();
        if let Some(t) = req.temperature {
            inference.insert("temperature".into(), json!(t));
        }
        if let Some(p) = req.top_p {
            inference.insert("topP".into(), json!(p));
        }
        if let Some(m) = req.max_tokens {
            inference.insert("maxTokens".into(), json!(m));
        }
        if !inference.is_empty() {
            body.insert("inferenceConfig".into(), Value::Object(inference));
        }
        if let Some(tools) = &req.tools {
            let tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "toolSpec": {
                            "name": t.function.name,
                            "description": t.function.description.clone().unwrap_or_default(),
                            "inputSchema": {
                                "json": t.function.parameters.clone().unwrap_or(json!({"type": "object"})),
                            },
                        }
                    })
                })
                .collect();
            body.insert("toolConfig".into(), json!({"tools": tools}));
        }
        for (k, v) in &req.extra {
            body.insert(k.clone(), v.clone());
        }
        Value::Object(body)
    }

    /// Convert a Converse response into the OpenAI chat completion shape.
    pub fn from_converse(&self, v: &Value) -> ChatCompletionResponse {
        let mut text = String::new();
        let mut tool_calls = Vec::new();
        if let Some(blocks) = v["output"]["message"]["content"].as_array() {
            for b in blocks {
                if let Some(t) = b["text"].as_str() {
                    text.push_str(t);
                }
                if let Some(tu) = b["toolUse"].as_object() {
                    tool_calls.push(litellm_core::ToolCall {
                        tool_type: "function".into(),
                        id: tu.get("toolUseId").and_then(|x| x.as_str()).unwrap_or_default().to_string(),
                        function: litellm_core::FunctionCall {
                            name: tu.get("name").and_then(|x| x.as_str()).unwrap_or_default().to_string(),
                            arguments: serde_json::to_string(
                                tu.get("input").unwrap_or(&json!({})),
                            )
                            .unwrap_or_default(),
                        },
                    });
                }
            }
        }
        let finish = match v["stopReason"].as_str() {
            Some("end_turn") => "stop",
            Some("max_tokens") => "length",
            Some("tool_use") => "tool_calls",
            other => other.unwrap_or("stop"),
        };
        ChatCompletionResponse {
            id: gen_id("chatcmpl-bedrock"),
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
                finish_reason: Some(finish.to_string()),
            }],
            usage: Usage {
                prompt_tokens: v["usage"]["inputTokens"].as_u64().unwrap_or(0),
                completion_tokens: v["usage"]["outputTokens"].as_u64().unwrap_or(0),
                total_tokens: v["usage"]["inputTokens"].as_u64().unwrap_or(0)
                    + v["usage"]["outputTokens"].as_u64().unwrap_or(0),
            },
        }
    }

    fn sign_post(
        &self,
        path: &str,
        payload: &[u8],
        datetime: &str,
    ) -> sigv4::SignedRequest {
        sigv4::sign(
            &self.creds,
            "POST",
            &self.host(),
            path,
            &[],
            &[("content-type", "application/json".to_string())],
            payload,
            datetime,
        )
    }
}

/// days -> (y, m, d) civil algorithm (Howard Hinnant).
fn civil_from_days(z: i64) -> (i64, u64, u64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u64, d as u64)
}

impl Deployment for BedrockProvider {
    fn id(&self) -> String {
        self.deployment_id.clone()
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn provider(&self) -> &str {
        "bedrock"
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
impl ChatProvider for BedrockProvider {
    async fn chat(&self, req: &ChatRequest) -> Result<ChatCompletionResponse> {
        let body = self.to_converse(req);
        let payload = serde_json::to_vec(&body).map_err(LiteLLMError::Json)?;
        let dt = Self::amz_datetime(now_secs());
        let path = format!("/model/{}/converse", self.model);
        let signed = self.sign_post(&path, &payload, &dt);
        let client = crate::shared_client().clone();
        let resp = client
            .post(self.url(&signed))
            .header("authorization", &signed.authorization)
            .header("x-amz-date", &signed.x_amz_date)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .body(payload)
            .send()
            .await
            .map_err(LiteLLMError::from)?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(LiteLLMError::Upstream { status: status.as_u16(), body: text });
        }
        let v: Value = resp.json().await.map_err(LiteLLMError::from)?;
        Ok(self.from_converse(&v))
    }

    fn stream(&self, req: &ChatRequest) -> Pin<Box<dyn futures::Stream<Item = Result<StreamEvent>> + Send>> {
        let mut body = self.to_converse(req);
        body["additionalModelRequestFields"] = json!({});
        let Ok(payload) = serde_json::to_vec(&body) else {
            return Box::pin(futures::stream::once(async move {
                Err(LiteLLMError::Other("serialization failed".into()))
            }));
        };
        let dt = Self::amz_datetime(now_secs());
        let path = format!("/model/{}/converse-stream", self.model);
        let signed = self.sign_post(&path, &payload, &dt);
        let url = self.url(&signed);
        let auth = signed.authorization.clone();
        let date = signed.x_amz_date.clone();
        let model = self.model.clone();
        let id = gen_id("chatcmpl-bedrock");
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamEvent>>(64);
        tokio::spawn(async move {
            let client = crate::shared_client().clone();
            let resp = match client
                .post(url)
                .header("authorization", auth)
                .header("x-amz-date", date)
                .header("content-type", "application/json")
                .header("accept", "application/vnd.amazon.eventstream")
                .body(payload)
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
            let mut decoder = EventStreamDecoder::new();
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
            let mut byte_stream = resp.bytes_stream();
            while let Some(chunk) = byte_stream.next().await {
                let bytes = match chunk {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = tx.send(Err(LiteLLMError::from(e))).await;
                        return;
                    }
                };
                decoder.feed(&bytes);
                loop {
                    match decoder.next_frame() {
                        Some(crate::eventstream::Frame::Payload(p)) => {
                            let Ok(v) = serde_json::from_slice::<Value>(&p) else { continue };
                            let ev = match v.as_object().and_then(|o| o.keys().next().cloned())
                                .unwrap_or_default()
                                .as_str()
                            {
                                "messageStart" => {
                                    started = true;
                                    Some(StreamEvent::Chunk(chunk!(
                                        DeltaMessage { role: Some(Role::Assistant), content: None, tool_calls: None },
                                        None
                                    )))
                                }
                                "contentBlockDelta" => {
                                    started = true;
                                    if let Some(text) = v["contentBlockDelta"]["delta"]["text"].as_str() {
                                        Some(StreamEvent::Chunk(chunk!(
                                            DeltaMessage { role: None, content: Some(text.to_string()), tool_calls: None },
                                            None
                                        )))
                                    } else if let Some(input) =
                                        v["contentBlockDelta"]["delta"]["toolUse"]["input"].as_str()
                                    {
                                        Some(StreamEvent::Chunk(chunk!(
                                            DeltaMessage {
                                                role: None,
                                                content: None,
                                                tool_calls: Some(vec![litellm_core::ToolCall {
                                                    tool_type: "function".into(),
                                                    id: String::new(),
                                                    function: litellm_core::FunctionCall {
                                                        name: String::new(),
                                                        arguments: input.to_string(),
                                                    },
                                                }]),
                                            },
                                            None
                                        )))
                                    } else {
                                        None
                                    }
                                }
                                "messageStop" => {
                                    let finish = match v["messageStop"]["stopReason"].as_str() {
                                        Some("end_turn") => "stop",
                                        Some("max_tokens") => "length",
                                        Some("tool_use") => "tool_calls",
                                        _ => "stop",
                                    };
                                    Some(StreamEvent::Chunk(chunk!(
                                        DeltaMessage { role: None, content: None, tool_calls: None },
                                        Some(finish.to_string())
                                    )))
                                }
                                "metadata" => {
                                    usage.prompt_tokens =
                                        v["metadata"]["usage"]["inputTokens"].as_u64().unwrap_or(0);
                                    usage.completion_tokens =
                                        v["metadata"]["usage"]["outputTokens"].as_u64().unwrap_or(0);
                                    usage.total_tokens = usage.prompt_tokens + usage.completion_tokens;
                                    None
                                }
                                _ => None,
                            };
                            if let Some(ev) = ev {
                                if tx.send(Ok(ev)).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Some(crate::eventstream::Frame::Incomplete) => break,
                        None => {
                            let _ = tx
                                .send(Err(LiteLLMError::Other("malformed event stream frame".into())))
                                .await;
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(Ok(StreamEvent::Done(usage))).await;
            if !started {
                let _ = tx
                    .send(Err(LiteLLMError::Other("bedrock stream ended without messageStart".into())))
                    .await;
            }
        });
        Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx))
    }

    async fn embeddings(&self, _req: &EmbeddingRequest) -> Result<EmbeddingResponse> {
        Err(LiteLLMError::BadRequest(
            "bedrock embeddings not yet implemented (Titan InvokeModel)".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use litellm_core::{ChatRequest, FunctionCall, Message, Tool, ToolCall};

    fn provider() -> BedrockProvider {
        BedrockProvider::new(
            "anthropic.claude-3-sonnet-20240229-v1:0",
            "us-east-1",
            "AKIDEXAMPLE",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            None,
        )
    }

    #[test]
    fn datetime_known_values() {
        assert_eq!(BedrockProvider::amz_datetime(0), "19700101T000000Z");
        assert_eq!(BedrockProvider::amz_datetime(951_782_400), "20000229T000000Z");
        assert_eq!(BedrockProvider::amz_datetime(1_739_577_600), "20250215T000000Z");
    }

    #[test]
    fn converse_translation_roles_and_params() {
        let mut r = ChatRequest::new(
            "m",
            vec![Message::system("sys"), Message::user("hi"), Message::assistant("yo")],
        );
        r.temperature = Some(0.2);
        r.top_p = Some(0.8);
        r.max_tokens = Some(77);
        let v = provider().to_converse(&r);
        assert_eq!(v["system"][0]["text"], "sys");
        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"][0]["text"], "hi");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(v["inferenceConfig"]["temperature"], 0.2);
        assert_eq!(v["inferenceConfig"]["topP"], 0.8);
        assert_eq!(v["inferenceConfig"]["maxTokens"], 77);
    }

    #[test]
    fn converse_tools_and_results() {
        let mut assistant = Message::assistant("");
        assistant.tool_calls = Some(vec![ToolCall {
            tool_type: "function".into(),
            id: "tu1".into(),
            function: FunctionCall { name: "f".into(), arguments: "{\"x\":1}".into() },
        }]);
        let mut tool = Message::user("42");
        tool.role = Role::Tool;
        tool.tool_call_id = Some("tu1".into());
        let mut r = ChatRequest::new("m", vec![Message::user("?"), assistant, tool]);
        r.tools = Some(vec![Tool {
            tool_type: "function".into(),
            function: litellm_core::Function {
                name: "f".into(),
                description: Some("d".into()),
                parameters: Some(json!({"type": "object"})),
            },
        }]);
        let v = provider().to_converse(&r);
        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(msgs[1]["content"][0]["toolUse"]["toolUseId"], "tu1");
        assert_eq!(msgs[1]["content"][0]["toolUse"]["input"]["x"], 1);
        assert_eq!(msgs[2]["content"][0]["toolResult"]["toolUseId"], "tu1");
        assert_eq!(msgs[2]["content"][0]["toolResult"]["status"], "success");
        assert_eq!(v["toolConfig"]["tools"][0]["toolSpec"]["name"], "f");
    }

    #[test]
    fn from_converse_maps_text_tools_usage_stop() {
        let v = json!({
            "output": {"message": {"role": "assistant", "content": [
                {"text": "hi"},
                {"toolUse": {"toolUseId": "tu2", "name": "f", "input": {"a": 1}}},
            ]}},
            "stopReason": "tool_use",
            "usage": {"inputTokens": 4, "outputTokens": 6},
        });
        let out = provider().from_converse(&v);
        let msg = &out.choices[0].message;
        assert_eq!(msg.content.as_ref().unwrap().text(), "hi");
        let tc = msg.tool_calls.as_ref().unwrap();
        assert_eq!(tc[0].function.name, "f");
        assert_eq!(tc[0].function.arguments, "{\"a\":1}");
        assert_eq!(out.choices[0].finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(out.usage.prompt_tokens, 4);
        assert_eq!(out.usage.completion_tokens, 6);
        assert_eq!(out.usage.total_tokens, 10);
    }

    #[test]
    fn from_converse_handles_end_turn_and_empty() {
        let v = json!({
            "output": {"message": {"content": [{"text": "ok"}]}},
            "stopReason": "end_turn",
            "usage": {"inputTokens": 1, "outputTokens": 1},
        });
        assert_eq!(provider().from_converse(&v).choices[0].finish_reason.as_deref(), Some("stop"));
        let out = provider().from_converse(&json!({}));
        assert_eq!(out.choices[0].message.content, None);
        assert_eq!(out.usage.total_tokens, 0);
    }

    #[test]
    fn url_and_path_encode_model_colon() {
        let p = provider();
        let signed = p.sign_post(
            "/model/anthropic.claude-3-sonnet-20240229-v1:0/converse",
            b"{}",
            "20150830T123600Z",
        );
        assert_eq!(
            p.url(&signed),
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-sonnet-20240229-v1%3A0/converse"
        );
        assert!(signed.authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"));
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
