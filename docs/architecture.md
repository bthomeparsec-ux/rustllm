# Architecture

`rustllm` is a Rust rewrite of the core of [BerriAI/litellm](https://github.com/BerriAI/litellm): an OpenAI-compatible LLM gateway with a provider SDK, intelligent routing, and virtual-key budget management.

## Design principles

1. **OpenAI format everywhere.** The proxy speaks only the OpenAI wire format (`/v1/chat/completions`, `/v1/embeddings`). Each provider adapter translates to and from its native format (Anthropic `/v1/messages`, Gemini `generateContent`, ...). This mirrors litellm's central translation strategy.
2. **Streaming is a first-class citizen.** Every provider normalizes its stream into `chat.completion.chunk` SSE frames before they reach the client.
3. **Fail like litellm.** Error bodies use litellm's shape (`{"error": {"message", "type", "code"}}`) with matching HTTP status codes and error types (`auth_error`, `rate_limit_error`, ...).
4. **Cost from source of truth.** The full `model_prices_and_context_window.json` catalog (5MB) is embedded at compile time; cost = `input_cost_per_token * prompt_tokens + output_cost_per_token * completion_tokens`.

## Crate layout

```
crates/
├── rustllm-core       # Types (OpenAI wire format), errors, pricing catalog
├── rustllm-providers  # OpenAI/Azure, Anthropic, Gemini adapters + SSE parser
├── rustllm-router     # config.yaml parsing, deployments, fallbacks, retries, cooldowns
├── rustllm-proxy      # axum server: auth, virtual keys, budgets, spend, endpoints
└── server             # the `rustllm-proxy` binary + CLI
```

Dependency flow (strictly one-directional):

```
server ──▶ rustllm-proxy ──▶ rustllm-router ──▶ rustllm-providers ──▶ rustllm-core
```

## rustllm-core

- `types.rs` — `Message`, `Role`, `MessageContent` (string or multi-part), `ToolCall`, `ChatCompletionRequest/Response/Chunk`, `EmbeddingRequest/Response`, `Usage`, `StreamEvent`.
- `error.rs` — `LiteLLMError` with `http_status()` and `error_type()` mapping, `ErrorBody` for OpenAI-shaped error JSON, id/time helpers.
- `catalog.rs` — embedded pricing catalog + model-name normalization (`anthropic/claude-x` → `claude-x`).
- `provider.rs` — the `ChatProvider` / `Deployment` traits every adapter implements; `Deployment::cost()` computes spend.

## rustllm-providers

- `sse.rs` — a dependency-free SSE byte-stream parser (`data:` line extraction with buffering).
- `openai.rs` — OpenAI + Azure (deployment URL + `api-version`) + any OpenAI-compatible base URL (vLLM, Ollama, Groq, Together, DeepSeek, ...). Streaming adds `stream_options.include_usage`.
- `anthropic.rs` — full request translation (system blocks, tool_use ↔ tool_calls, tool_result), response translation, SSE event machine (`message_start`, `content_block_delta`, `message_delta`, `message_stop`).
- `gemini.rs` — `contents`/`systemInstruction` translation, `streamGenerateContent?alt=sse` streaming.
- `lib.rs` — `from_model_string()` factory parsing litellm model strings (`provider/model@base`).

## rustllm-router

- `config.rs` — the config.yaml subset: `model_list`, `rustllm_settings` (`num_retries`, `request_timeout_ms`), `router_settings` (`fallbacks`, `allowed_fails`, `cooldown_time_seconds`), `general_settings` (`master_key`). `api_key_env` resolves keys from environment at load time.
- `router.rs` — candidate chain construction: primary deployments (shuffled), then fallback models; per-deployment fail counters with cooldown after `allowed_fails`; timeout enforcement via `tokio::time::timeout`; streaming fallback (a deployment erroring before yielding any event moves to the next candidate).

## rustllm-proxy

- `keys.rs` — master key + virtual keys (`max_budget`, `models` allowlist, `rpm_limit`, `blocked`, `expires_at`), `SpendTracker` (spend/tokens/requests per key + 60s RPM windows).
- `routes.rs` — axum handlers (see [api-reference.md](api-reference.md)), request parsing with unknown-field pass-through (`extra`), SSE response streaming with keep-alive.

## server

`rustllm-proxy` binary: `--config/-c`, `--port/-p`, `--host` with env fallbacks (`LITELLM_CONFIG_FILE_PATH`, `LITELLM_PORT`, `LITELLM_HOST`). Binds loopback by default.

## Request lifecycle (non-streaming)

```
client ──POST /v1/chat/completions──▶ proxy
  1. bearer key extraction (Authorization / x-api-key)
  2. KeyStore::authenticate  (master or virtual key; model allowlist; expiry)
  3. RPM check (SpendTracker, per virtual key)
  4. budget check (spend so far > max_budget → 429)
  5. parse body into ChatRequest (unknown fields preserved)
  6. Router::chat → candidate chain → retries/timeouts/fallbacks
  7. cost = catalog(deployment model, usage)
  8. SpendTracker::record(key, cost, tokens)
  └──◀── OpenAI-shaped response
```

## In-memory vs persistent state

The Python proxy persists keys/budgets in Postgres via Prisma. `rustllm` keeps them in memory behind `KeyStore`/`SpendTracker` traits so a database backend can be swapped in later without touching route handlers.
