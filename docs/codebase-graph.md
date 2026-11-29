# Codebase Graph & Coverage

Snapshot of the current state of `rustllm` — architecture, per-crate composition, feature coverage vs litellm, and what is still missing. All diagrams are [Mermaid](https://mermaid.js.org) and render on GitHub.

## Size & test composition

| Crate | LOC | What it holds |
|---|---:|---|
| `rustllm-core` | 593 | wire types, error taxonomy, pricing catalog, traits |
| `rustllm-providers` | 1 881 | OpenAI/Azure, Anthropic, Gemini, Cohere, SSE parser |
| `rustllm-router` | 1 045 | config.yaml, deployments, strategies, fallback, cooldowns |
| `rustllm-proxy` | 2 094 | 17 endpoints, keys/teams/budgets, logs, metrics, guardrails, 2 persistence backends |
| `server` | 83 | binary, CLI, graceful shutdown |
| **Total** | **5 696** | **106 tests (16 e2e), 0 warnings, CI green** |

## Architecture

```mermaid
flowchart LR
    C[Client] -->|OpenAI format| P[rustllm-proxy<br/>axum]

    subgraph P [rustllm-proxy :2094 LOC]
        AUTH[Auth: master / virtual keys<br/>teams · budgets · RPM · parallel · expiry]
        GUARD[Guardrails<br/>banned_words]
        KEYS[KeyStore + SpendTracker]
        LOGS[Spend logs<br/>ring buffer 1000]
        METRICS[Prometheus /metrics]
        PERSIST[PersistenceBackend<br/>JSON file | SQLite]
    end

    P --> R[rustllm-router]
    subgraph R [rustllm-router :1045 LOC]
        CFG[config.yaml parser]
        CHAIN[Candidate chain<br/>weighted / latency-based EWMA]
        FALL[Fallbacks · retries · timeouts]
        COOL[Cooldowns<br/>allowed_fails]
    end

    R --> PR[rustllm-providers]
    subgraph PR [rustllm-providers :1881 LOC]
        OA[OpenAI / Azure / any-compatible]
        AN[Anthropic v1/messages]
        GE[Gemini generateContent]
        CO[Cohere v2/chat]
        SSE[SSE parser]
    end

    PR --> CORE[rustllm-core]
    subgraph CORE [rustllm-core :593 LOC]
        T[Wire types]
        E[Error taxonomy]
        CAT[Pricing catalog<br/>5MB litellm JSON embedded]
    end

    PERSIST -.->|snapshot| DB[(keys.json / .db)]
    METRICS -.-> SCR[Prometheus scraper]
```

## Request lifecycle

```mermaid
flowchart TD
    A[POST /v1/chat/completions] --> B{Bearer key valid?}
    B -- no --> E401[401 auth_error]
    B -- yes --> C{Model allowlist ok?}
    C -- no --> E403[403]
    C -- yes --> D{RPM / parallel limit ok?}
    D -- no --> E429[429]
    D -- yes --> E{Budget exceeded?}
    E -- yes --> E429b[429 budget_exceeded]
    E -- no --> F{banned_words hit?}
    F -- yes --> E400[400 guardrail]
    F -- no --> G{Model configured?}
    G -- no --> E404[404 no_deployment]
    G -- yes --> H[Router: candidates - retries - fallback]
    H --> I[Provider adapter translate]
    I --> J[Upstream API]
    J --> K[Translate back to OpenAI format]
    K --> L[Cost from pricing catalog]
    L --> M[Record: spend + logs + metrics + persist]
    M --> N[200 response / SSE stream]
```

## Endpoint map (17 routes)

```mermaid
flowchart LR
    subgraph inference [Inference - any key]
        A1[POST /v1/chat/completions]
        A2[POST /v1/embeddings]
        A3[POST /v1/completions legacy]
    end
    subgraph public [Public - no auth]
        B1[GET /v1/models]
        B2[GET /health/liveliness]
        B3[GET /health/readiness]
        B4[GET /metrics]
    end
    subgraph keys [Key mgmt - master]
        C1[POST /key/generate]
        C2[GET /key/info]
        C3[POST /key/update]
        C4[POST /key/block]
    end
    subgraph admin [Admin - master]
        D1[GET /model/info]
        D2[POST /model/new]
        D3[POST /model/delete]
        D4[GET /global/spend]
        D5[GET /spend/logs]
        D6[GET /team/spend]
    end
```

## Feature coverage vs litellm

```mermaid
pie showData
    title Feature coverage vs litellm core scope
    "Implemented" : 68
    "Missing - big" : 12
    "Missing - small" : 20
```

| Area | Status | Notes |
|---|---|---|
| OpenAI wire format + types | ✅ | messages, tools, parts, streaming chunks |
| Pricing / cost accounting | ✅ | full catalog embedded |
| Router: fallbacks, retries, cooldown, timeout | ✅ | + weighted & latency-based strategies |
| Virtual keys: budgets, RPM, parallel, expiry, teams | ✅ | |
| Persistence (JSON + SQLite) | ✅ | pluggable trait |
| Observability: spend logs + Prometheus | ✅ | |
| Guardrails (request-side) | ✅ | banned_words |
| Providers: OpenAI-compat, Azure, Anthropic, Gemini, Cohere | ✅ 5 | vs litellm's 168 |
| Legacy /v1/completions | ✅ | |
| Admin model management | ✅ | runtime add/remove |
| **Missing — Postgres backend** | ❌ | trait ready, needs sqlx/Postgres impl |
| **Missing — Bedrock (SigV4)** | ❌ | AWS request signing |
| **Missing — Vertex AI** | ❌ | GCP OAuth tokens |
| **Missing — Redis caching** | ❌ | response + semantic cache |
| **Missing — OpenTelemetry / Langfuse** | ❌ | tracing spans export |
| **Missing — Batches / Files / Fine-tuning** | ❌ | passthrough endpoints |
| **Missing — Orgs above teams** | ❌ | hierarchy + tpm limits |
| **Missing — Response-side guardrails** | ❌ | regex rules, secret masking |
| **Missing — Cohere embeddings** | ❌ | v1 embeddings API |
| **Missing — Config hot-reload** | ❌ | /config/reload endpoint |

## Provider coverage

```mermaid
xychart-beta
    title "Provider adapters (rustllm vs litellm)"
    x-axis ["Implemented", "OpenAI-compat via base_url", "Missing (Bedrock, Vertex, ...others)"]
    y-axis "Providers" 0 --> 170
    bar [5, 100, 63]
```

5 native adapters (OpenAI, Azure, Anthropic, Gemini, Cohere) + ~100 more reachable as OpenAI-compatible endpoints via `api_base` (Mistral, DeepSeek, Groq, Together, vLLM, Ollama, ...) — vs 168 native adapters in litellm. The long tail is litellm's largest surface area; most of it is endpoint mapping that does not apply to a Rust rewrite's core value.

## Test pyramid

```mermaid
flowchart BT
    E2E16[16 e2e tests<br/>real axum app + mock upstream loopback] --> UNIT90[90 unit tests<br/>wire translation, router logic,<br/>keys, metrics, persist]
    UNIT90 --> CI[CI: build zero-warning + full suite<br/>~85s, green]
```
