# Configuration

`rustllm` reads a litellm-style `config.yaml`. All sections are optional; an empty file boots a proxy with no models (readiness reports `unhealthy`).

## `model_list`

Each entry creates one **deployment**. Several deployments may share a `model_name` (load balancing).

```yaml
model_list:
  - model_name: gpt-4o            # public name clients send
    litellm_params:
      model: openai/gpt-4o        # provider/model sent upstream
      api_key_env: OPENAI_API_KEY # resolve key from this env var
      max_model_tokens: 16384     # informational
```

### `litellm_params`

| Field | Type | Description |
|---|---|---|
| `model` | string (required) | litellm model string: `openai/gpt-4o`, `anthropic/claude-sonnet-4-5`, `gemini/gemini-2.0-flash`, or `openai/llama3@http://host:11434/v1` |
| `api_base` | string | override the provider endpoint (any OpenAI-compatible URL) |
| `api_key` | string | inline key (avoid in production) |
| `api_key_env` | string | env var name holding the key |
| *(other)* | any | forwarded to the provider as extra body fields |

Key resolution order: `api_key` → `api_key_env` → first non-empty of `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `AZURE_API_KEY`.

### Model string grammar

```
[provider-tag/]model-name[@api-base]
```

- no tag → `openai` semantics
- `anthropic`/`claude`, `gemini`, `openai`/`azure`/anything-OpenAI-compatible
- `@base` embeds an api_base inline (e.g. `openai/llama3@http://localhost:11434/v1`)

## `litellm_settings`

```yaml
litellm_settings:
  num_retries: 2              # attempts per deployment (0 = single try)
  request_timeout_ms: 60000   # per-attempt timeout
  drop_params: true           # accepted, informational
```

## `router_settings`

```yaml
router_settings:
  fallbacks:                   # try these model_names when the primary fails
    - gpt-4o: [claude-sonnet, local-ollama]
  allowed_fails: 3             # consecutive fails before cooldown
  cooldown_time_seconds: 60   # deployment cooldown after allowed_fails
  routing_strategy: simple-shuffle  # accepted; behavior is random pick
```

## `general_settings`

```yaml
general_settings:
  master_key: sk-master-...   # full-access admin key
  database_url: ""             # accepted, not yet used (in-memory key store)
```

## Environment overrides

| Variable | Overrides |
|---|---|
| `LITELLM_MASTER_KEY` | `general_settings.master_key` when unset in YAML |
| `OPENAI_BASE_URL` | default OpenAI api_base |
