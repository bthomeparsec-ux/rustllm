# API Reference

All endpoints live under the proxy root. Errors follow litellm's shape:

```json
{
  "error": {
    "message": "Invalid or missing API key...",
    "type": "auth_error",
    "code": "401"
  }
}
```

| `type` | HTTP |
|---|---|
| `auth_error` | 401 |
| `bad_request` | 400 |
| `not_found_error` / `no_deployment_error` | 404 |
| `rate_limit_error` / `budget_exceeded_error` | 429 |
| `timeout_error` | 408 |
| upstream error | upstream status |

Authentication: `Authorization: Bearer <key>` or `x-api-key: <key>`.

---

## POST `/v1/chat/completions`

Body: OpenAI chat completion format. Supported fields: `model`, `messages`, `stream`, `temperature`, `top_p`, `max_tokens` (or `max_completion_tokens`), `tools`, `tool_choice`, `stop`, `user`, `response_format`. **Unknown fields are passed through to the provider.**

`messages[].content` may be a string or an array of `{type: "text"|"image_url", ...}` parts.

Responses: standard OpenAI `chat.completion` object (non-stream) or `text/event-stream` of `chat.completion.chunk` frames ending with `data: [DONE]` (stream). The `model` field always reflects the public `model_name`, not the upstream deployment model.

### Auth matrix

| Situation | Result |
|---|---|
| no key | 401 |
| master key | allowed |
| virtual key, model in allowlist | allowed |
| virtual key, model NOT in allowlist | 403 |
| `rpm_limit` exceeded | 429 |
| `max_budget` exceeded (by spend so far) | 429 |
| model not configured | 404 |

## POST `/v1/embeddings`

Body: `{"model": "...", "input": string | string[], "dimensions"?, "user"?}`. Routed to the first deployment of the model. OpenAI-compatible providers only (Anthropic/Gemini adapters reject with 400).

## GET `/v1/models` (no auth)

```json
{"object": "list", "data": [{"id": "gpt-4o", "object": "model", "owned_by": "rustllm"}]}
```

## GET `/health/liveliness` (no auth)

Returns `200 "I'm alive!"`.

## GET `/health/readiness` (no auth)

```json
{"status": "healthy", "models_configured": 4}
```
`503` with `unhealthy` when no models are configured.

---

## Key management (master key only)

### POST `/key/generate`

```json
{"key_alias": "team-a", "max_budget": 5.0, "models": ["gpt-4o"], "rpm_limit": 60}
```
Returns the created virtual key object (the only time the raw key is returned).

### GET `/key/info`

List of keys with spend aggregated per key; keys are masked (`sk-abcd1234...wxyz`).

### POST `/key/block`

```json
{"key": "sk-..."}
```
Blocks the key immediately; subsequent requests get 401.

## GET `/global/spend` (master only)

```json
{"total_spend": 0.42, "total_requests": 12, "total_tokens": 8137}
```

---

## Errors during streaming

If a provider fails mid-stream after data has been sent, an error frame `{"error": {...}}` is emitted as SSE data followed by `data: [DONE]`. If it fails before any data, the router transparently tries the next deployment/fallback model.
