# Roadmap — Part-by-Part Plan

Each part ships as a separate commit range with its own tests (see [testing.md](testing.md) for the coverage map). The workspace builds and the full suite stays green after every part.

## Part 1 — Core foundation (`rustllm-core`) ✅
OpenAI wire types, error taxonomy (litellm error shapes), embedded pricing catalog, `ChatProvider`/`Deployment` traits.
**Tests:** catalog lookup & pricing, normalization, cost.

## Part 2 — Provider adapters (`rustllm-providers`) ✅
SSE parser, OpenAI/Azure adapter, Anthropic full translation, Gemini translation, model-string factory.
**Tests:** SSE framing (split chunks), request/response translation round-trips for all three providers, factory parsing.

## Part 3 — Router (`rustllm-router`) ✅
config.yaml subset, deployments, candidate chain, fallbacks, retries, timeouts, cooldowns, streaming fallback, embeddings routing.
**Tests:** config parsing, fallback switching with mock providers, retry counts, cooldown + all-cooling 429, timeout.

## Part 4 — Proxy (`rustllm-proxy`) ✅
Axum app, master/virtual keys, model allowlists, budgets, RPM, spend tracking, key management endpoints, SSE response bridging.
**Tests:** KeyStore/SpendTracker unit tests, request parsing, master-only endpoints.

## Part 5 — Server & e2e (`server`) ✅
Binary + CLI (config/port/host + env fallbacks), loopback default bind.
**Tests:** 5 e2e tests against an in-process mock OpenAI upstream.

## Part 6+ — Backlog (not yet ported)

| Area | Notes |
|---|---|
| Persistent key store | Postgres/SQLite backend behind `KeyStore`/`SpendTracker`; `database_url` is already parsed |
| More providers | Bedrock (SigV4), Azure model-string tag, Cohere, Mistral, Vertex AI |
| Router strategies | latency-based, usage-based routing, weight tags |
| Caching layer | Redis response cache + semantic cache hooks |
| Budgets per team/org | teams, orgs, max_parallel_requests enforcement |
| Observability | OpenTelemetry spans, Langfuse hooks, `/spend/logs` |
| Admin endpoints | `/model/info`, `/model/new`, config reload |
| Legacy endpoints | batches, fine-tuning (`/v1/completions` shipped in Part 11) |
| Guardrails | request/response hooks, secret blocking |
