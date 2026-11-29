# Router

The router owns model resolution, failover, and budget-grade cost accounting.

## Deployments

A **deployment** = one configured `model_list` entry: a provider adapter bound to concrete credentials and an endpoint. A **model_name** maps to 1..n deployments; multiple deployments under one name are load-balanced by `router_settings.routing_strategy`:

- `simple-shuffle` (default): weighted random pick per attempt — each deployment gets a share of traffic proportional to its `weight` extra (default 1).
- `latency-based`: deployments ordered by EWMA latency (`0.7·old + 0.3·sample` ms, updated on every successful chat). Untried deployments sort first, so every deployment is probed at least once before ranking takes over.

## Candidate chain

For a request to model `M`, the router builds an ordered chain:

1. All healthy deployments of `M` (shuffled).
2. For each fallback model in `router_settings.fallbacks[M]` (in order): its healthy deployments (shuffled).

"Healthy" = not in cooldown.

## Retries & timeouts

- `rustllm_settings.num_retries`: extra attempts per deployment. Each attempt is a fresh request; the chain advances to the next deployment after exhausting retries or on a non-retryable upstream error.
- `rustllm_settings.request_timeout_ms`: per-attempt wall clock timeout (`tokio::time::timeout`). A timeout counts as a failure, then the next attempt/deployment runs.

## Cooldowns

Each deployment has a consecutive-failure counter. After `router_settings.allowed_fails` failures it enters cooldown for `cooldown_time_seconds` and is excluded from candidate chains until the cooldown expires. Any success resets the counter.

A request that finds **no** candidate (all cooling down) gets `429 rate_limit_error`; an unknown model gets `404 no_deployment_error`.

## Streaming fallback

Streaming uses a spawned task feeding an mpsc channel. If a deployment errors **before yielding any event**, the next candidate starts and the client never sees the failure. Once one byte of content has been forwarded, fallback is disabled (the client already received data) and the error is forwarded as an SSE error frame.

## Cost accounting

```
cost = catalog[model].input_cost_per_token  * usage.prompt_tokens
     + catalog[model].output_cost_per_token * usage.completion_tokens
```

The catalog is the embedded litellm `model_prices_and_context_window.json`; model names are normalized (`provider/` prefix stripped, `anthropic.`-style prefixes stripped). Unknown models cost 0 (never block traffic on a pricing gap — same policy as litellm).
