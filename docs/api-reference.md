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

## POST `/v1/messages` (Anthropic-native)

Claude SDK compatible endpoint; the Anthropic messages format is translated
to the internal chat format and back.

```json
POST /v1/messages
{
  "model": "claude-sonnet",
  "max_tokens": 1024,
  "system": "be terse",
  "messages": [{"role": "user", "content": [{"type": "text", "text": "hello"}]}]
}
```

Response uses Anthropic shapes (`type: "message"`, `content[]`,
`stop_reason`, `usage.input_tokens`/`output_tokens`). Requires a valid key
with the model allowed; subject to RPM/parallel/budget limits.

## POST `/v1/images/generations`

OpenAI image API, forwarded to the model's provider deployment:

```json
POST /v1/images/generations
{"model": "dall-e-3", "prompt": "a cat", "size": "1024x1024"}
```

## POST `/team/budget`

Set the shared budget for a team (master key only). Spend of every virtual
key in the team counts against this single ceiling, on top of per-key
budgets:

```json
POST /team/budget
{"team_id": "team-a", "max_budget": 50.0}
```

## POST `/v1/completions` (legacy)

OpenAI text-completion passthrough (`prompt` instead of `messages`).
Routed via the model's first deployment; the `model` field is rewritten to
the upstream deployment model. Supported by OpenAI-compatible providers;
Anthropic/Gemini return `400`. Usage in the response is costed and
recorded (spend + metrics).

## GET `/metrics`

Prometheus text exposition format:

```
rustllm_requests_total{status="200",model="gpt-4o"} 12
rustllm_tokens_total{direction="prompt",model="gpt-4o"} 1234
rustllm_tokens_total{direction="completion",model="gpt-4o"} 567
rustllm_spend_dollars_total 1250
```

`rustllm_spend_dollars_total` counts micro-dollars (cost × 10⁶) to keep
the counter integral. Failed requests carry their error status label.

## POST `/v1/messages` (Anthropic-native)

Claude SDK compatible endpoint; the Anthropic messages format is translated
to the internal chat format and back.

```json
POST /v1/messages
{
  "model": "claude-sonnet",
  "max_tokens": 1024,
  "system": "be terse",
  "messages": [{"role": "user", "content": [{"type": "text", "text": "hello"}]}]
}
```

Response uses Anthropic shapes (`type: "message"`, `content[]`,
`stop_reason`, `usage.input_tokens`/`output_tokens`). Requires a valid key
with the model allowed; subject to RPM/parallel/budget limits.

## POST `/v1/images/generations`

OpenAI image API, forwarded to the model's provider deployment:

```json
POST /v1/images/generations
{"model": "dall-e-3", "prompt": "a cat", "size": "1024x1024"}
```

## POST `/team/budget`

Set the shared budget for a team (master key only). Spend of every virtual
key in the team counts against this single ceiling, on top of per-key
budgets:

```json
POST /team/budget
{"team_id": "team-a", "max_budget": 50.0}
```

## POST `/v1/completions` (legacy)

OpenAI text-completion passthrough (`prompt` instead of `messages`).
Routed via the model's first deployment; the `model` field is rewritten to
the upstream deployment model. Supported by OpenAI-compatible providers;
Anthropic/Gemini return `400`. Usage in the response is costed and
recorded (spend + metrics).

## GET `/metrics`

Prometheus text exposition format:

```
rustllm_requests_total{status="200",model="gpt-4o"} 12
rustllm_tokens_total{direction="prompt",model="gpt-4o"} 1234
rustllm_tokens_total{direction="completion",model="gpt-4o"} 567
rustllm_spend_dollars_total 1250
```

`rustllm_spend_dollars_total` counts micro-dollars (cost × 10⁶) to keep
the counter integral. Failed requests carry their error status label.

## GET `/v1/models`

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

### POST `/key/update`

```json
{"key": "sk-...", "max_budget": 10.0, "models": ["gpt-4o"], "rpm_limit": 60,
 "max_parallel_requests": 5, "expires_at": 1735689600, "blocked": false,
 "team_id": "red"}
```
All fields optional; only provided fields are patched. `404` for unknown keys.

### GET `/key/info`

List of keys with spend aggregated per key; keys are masked (`sk-abcd1234...wxyz`).

### POST `/key/block`

```json
{"key": "sk-..."}
```
Blocks the key immediately; subsequent requests get 401.

## POST `/key/generate` extras

`expires_at` (unix seconds) and `max_parallel_requests` are accepted in
addition to `key_alias`, `max_budget`, `models`, `rpm_limit`.

## Model management (master only)

### GET `/model/info`

All models with their deployments (id, upstream model, provider, weight).

### POST `/model/new`

```json
{"model_name": "gpt-4o-eu", "rustllm_params": {"model": "openai/gpt-4o", "api_base": "https://eu.example/v1", "api_key": "sk-...", "weight": 2}}
```
The model is usable immediately. Same `rustllm_params` grammar as config.yaml
(including `azure_deployment_name`/`api_version`).

### POST `/model/delete`

```json
{"model": "gpt-4o-eu"}
```
Removes all deployments for the model. `404` if absent.

## GET `/team/spend` (master only)

Aggregates spend per `team_id` across that team's keys:

```json
{"teams": [
  {"team_id": "red", "keys": 2, "total_spend": 0.84, "total_requests": 5,
   "total_tokens": 9137, "total_budget": 2.0}
]}
```
Keys are assigned teams via `team_id` on `/key/generate` or `/key/update`.

## GET `/global/spend` (master only)

```json
{"total_spend": 0.42, "total_requests": 12, "total_tokens": 8137}
```

## GET `/spend/logs` (master only)

The last 100 requests (most recent first), from a bounded ring buffer of
1000 entries:

```json
{"count": 2, "logs": [
  {"request_id": "chatcmpl-...", "timestamp": 1730000000, "key": "sk-abc...wxyz",
   "key_alias": "team-a", "model": "gpt-4o", "prompt_tokens": 10,
   "completion_tokens": 5, "cost": 0.000125, "status": 200,
   "duration_ms": 318, "stream": false}
]}
```
Failed requests (including unknown-model 404s) are logged with their error
status and zero cost. Keys are always masked in logs.

## Guardrails

`rustllm_settings.banned_words` in config.yaml: requests whose message text
contains any listed substring (case-insensitive, all roles scanned) are
rejected with `400 bad_request` and counted in
`rustllm_guardrail_blocks_total`.

---

## Errors during streaming

If a provider fails mid-stream after data has been sent, an error frame `{"error": {...}}` is emitted as SSE data followed by `data: [DONE]`. If it fails before any data, the router transparently tries the next deployment/fallback model.
