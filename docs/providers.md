# Providers

## OpenAI & OpenAI-compatible (`openai/` tag, or no tag)

- Endpoint: `{api_base}/chat/completions`, `{api_base}/embeddings`; default base `https://api.openai.com/v1` (or `OPENAI_BASE_URL`).
- Auth: `Authorization: Bearer <key>`.
- Streaming: SSE with `stream_options: {"include_usage": true}`; the final usage-only chunk (empty `choices`) is surfaced as the `StreamEvent::Done` usage payload.

Because OpenAI format is the canonical format, **any** OpenAI-compatible server works by pointing `api_base` at it: vLLM, Ollama, LM Studio, Groq, Together, DeepSeek, Mistral, Fireworks, etc.

## Azure OpenAI

Constructed via the `azure` variant in the adapter (URL shape `{resource}/openai/deployments/{deployment}/chat/completions?api-version=...`). Roadmap: expose it through model-string tags (`azure/gpt-4o@...`).

## Anthropic (`anthropic/` or `claude/` tag)

- Endpoint: `{api_base}/messages` with `x-api-key` + `anthropic-version: 2023-06-01`; default base `https://api.anthropic.com/v1`.
- Request translation:
  - OpenAI `system` messages → Anthropic top-level `system` blocks
  - assistant `tool_calls` → `tool_use` content blocks (arguments re-parsed as JSON)
  - `tool` role → `user` messages with `tool_result` blocks
  - `max_tokens` is required by Anthropic — defaults to 4096 when absent
  - `tools[].function` → `tools[]{name, description, input_schema}`
- Response translation: `content[]` text blocks → `message.content`; `tool_use` blocks → `tool_calls` (arguments serialized to a JSON string); `stop_reason` mapped `end_turn→stop`, `max_tokens→length`, `tool_use→tool_calls`.
- Streaming: `message_start` (role delta + input tokens), `content_block_delta` (`text_delta` → content deltas, `partial_json` → tool-argument deltas), `content_block_start` with `tool_use` → tool_call delta, `message_delta` (finish reason + output tokens), `message_stop` → final usage event.

## AWS Bedrock (`bedrock/` tag) — Converse API

- Endpoint: `https://bedrock-runtime.{region}.amazonaws.com/model/{modelId}/converse` (+ `/converse-stream`), signed with **SigV4** implemented from scratch and verified against the official AWS SigV4 test suite vectors (get-vanilla, post-vanilla, get-vanilla-query-order-key-case, get-utf8).
- Credentials from `rustllm_params` extras or env: `aws_region`/`AWS_REGION`, `aws_access_key_id`/`AWS_ACCESS_KEY_ID`, `aws_secret_access_key`/`AWS_SECRET_ACCESS_KEY`, optional `aws_session_token`/`AWS_SESSION_TOKEN`.
- Request translation: system → `system[]`, user text/parts → text blocks, assistant `tool_calls` → `toolUse` blocks, `tool` role → `toolResult` blocks, tools → `toolConfig.toolSpec` (JSON schema), params → `inferenceConfig.{maxTokens, temperature, topP}`.
- Response translation: text + `toolUse` blocks → content/tool_calls; `stopReason` `end_turn→stop`, `max_tokens→length`, `tool_use→tool_calls`; `usage.{inputTokens, outputTokens}`.
- Streaming: `/converse-stream` uses the AWS **event-stream** binary framing (incremental decoder, length-prefixed frames); events `messageStart`, `contentBlockDelta` (text and toolUse input deltas), `messageStop`, `metadata` (usage) are normalized to OpenAI chunks.

```yaml
model_list:
  - model_name: bedrock-claude
    rustllm_params:
      model: bedrock/anthropic.claude-3-sonnet-20240229-v1:0
      aws_region: us-east-1
      aws_access_key_id: ${AWS_ACCESS_KEY_ID}
      aws_secret_access_key: ${AWS_SECRET_ACCESS_KEY}
```

## Gemini (`gemini/` tag)

- Endpoint: `{api_base}/models/{model}:generateContent?key=...` and `:streamGenerateContent?alt=sse&key=...`; default base `https://generativelanguage.googleapis.com/v1beta`.
- Request translation: `system` messages → `systemInstruction.parts`; `user`→`user`, `assistant`→`model` roles; `temperature/top_p/max_tokens/stop` → `generationConfig.{temperature, topP, maxOutputTokens, stopSequences}`.
- Response translation: `candidates[0].content.parts[].text` → `message.content`; `usageMetadata` → `Usage`.
- Streaming: each SSE JSON chunk is a partial `generateContent` response; text deltas are forwarded and usage accumulated into the final `Done` event.

## Extending with a new provider

1. Implement `Deployment` (id/model/provider tags, cost hints) and `ChatProvider` (`chat`, `stream`, `embeddings`) in `rustllm-providers`.
2. Add the tag + default base URL to `from_model_string()` in `lib.rs`.
3. Add wire-translation unit tests (see `tests/` sections in each adapter) and a loopback e2e test if the provider streams.
