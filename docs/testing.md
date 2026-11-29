# Testing Strategy

## Layout

| Level | Where | What it proves |
|---|---|---|
| Unit | `#[cfg(test)]` modules inside each crate | pure logic: catalog lookup, model-string parsing, config parsing, wire-format translation, SSE framing, key/budget/RPM rules |
| Integration | `crates/litellm-proxy/tests/e2e.rs` | the real axum app (real router, real providers) against an in-process mock OpenAI upstream over loopback TCP |
| Smoke | manual | the compiled binary serving `/health/*`, `/v1/models`, auth and fallback behavior |

All tests are **offline**: provider calls hit a mock axum server bound to `127.0.0.1:0`. No API keys, no external network.

## Per-part coverage map

### Part 1 — `litellm-core`
- catalog contains and prices common models; normalization (`anthropic/claude-x` → `claude-x`)
- cost calculation is non-zero for known models, zero for unknown
- (added in Part 2) `MessageContent` untagged serde round-trip: string content, text parts, image parts; `Usage::add`

### Part 2 — `litellm-providers`
- SSE parser: single event, split-across-chunks events, `[DONE]`, missing trailing blank line
- OpenAI adapter: request body serialization (temperature/top_p/max_tokens/tools/extra passthrough), Azure URL construction
- Anthropic adapter: `to_anthropic` (system extraction, tool_calls → tool_use, tool role → tool_result, defaults) and `from_anthropic` (text + tool_use → OpenAI shape, stop_reason mapping, usage mapping)
- Gemini adapter: `to_gemini` (role mapping, systemInstruction, generationConfig) and `from_gemini` (parts concat, usageMetadata)
- model-string factory: tags → provider type, embedded `@base`

### Part 3 — `litellm-router`
- config parsing: full yaml, fallback map extraction, key resolution order (`api_key` > `api_key_env` > env fallbacks)
- candidate chain: unknown model → `NoDeployment`; listing/has_model
- (Part 3, mock providers) fallback actually switches deployments on failure; retries honor `num_retries`; cooldown excludes a deployment after `allowed_fails` and returns `RateLimit` when all are cooling; timeout produces `Timeout`

### Part 4 — `litellm-proxy`
- KeyStore: master auth, invalid key 401-path, model allowlist, expiry, block, budget exceeded
- SpendTracker: spend/tokens/requests accumulation, global aggregation, RPM window (limit reached → deny, window rollover → allow)
- request parsing: happy path, missing model, unknown-field passthrough, `max_completion_tokens` alias

### Part 5 — server & e2e
- e2e non-streaming chat through mock upstream (status, body shape, model name is the public alias, usage)
- e2e SSE streaming: chunk frames, assistant role, both text deltas, `[DONE]`
- e2e auth: no key/wrong key → 401 `auth_error`
- e2e virtual keys: allowlist 403, allowed model 200, budget exhaustion 429, key management is master-only
- e2e models/health/readiness/404 fallback

## Running

```bash
cargo test                  # everything
cargo test -p litellm-router    # one crate
cargo test --test e2e          # integration suite
RUST_LOG=debug cargo test -- --nocapture   # verbose
```

## Conventions

- Deterministic assertions only (no timing-sensitive asserts; RPM windows tested by direct window manipulation).
- Mock upstreams are scoped per-test (`127.0.0.1:0`), so tests run in parallel safely.
- Every new feature lands with tests in the same commit; CI gates on `cargo test` + zero warnings.
