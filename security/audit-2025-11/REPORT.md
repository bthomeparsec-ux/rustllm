# Security Audit — rustllm (2025-11)

Audit run with the [Cloudflare security-audit skill](https://github.com/cloudflare/security-audit-skill)
(reconnaissance → coverage-led hunting → candidate validation → structured output).
Scope: `crates/` — proxy routes, key store, persistence, router, providers.
All findings were validated against a running instance in a sandbox before fixes
were applied, and re-validated after.

## Verdict summary

| Fingerprint | Severity | Status |
|---|---|---|
| `rustllm.keystore.plaintext.worldreadable` | medium | confirmed → fixed |
| `rustllm.limits.bypass.secondary.routes` | **medium** | confirmed → fixed |
| `rustllm.masterkey.timing.unsafe.compare` | informational | confirmed → fixed |
| `rustllm.parallel.slot.leak.streaming` | **medium** | confirmed → fixed |
| `rustllm.passthrough.path.traversal` | low | confirmed → fixed |
| `rustllm.unauth.models.metrics.disclosure` | low | confirmed → fixed |

## Round 2 — deeper hunt (same day)

A second hunting pass over resource-exhaustion, authorization and
HTTP-framing classes found three more confirmed issues:

1. **Quota bypass on secondary routes** — `rpm_limit`, `max_parallel_requests`
   and `max_budget` were only enforced in `/v1/chat/completions`; a key could
   bypass all three via `/v1/completions`, `/v1/embeddings` or `/openai/*`.
   Fixed with a shared `preflight_limits()` used by every model-invoking route.
2. **Streaming parallel-slot leak** — streaming requests reserved a slot
   twice and released once, permanently 429-locking a key after N streams.
   Fixed by reserving exactly once in the shared preflight.
3. **Passthrough path traversal** — `/openai/{path}` interpolated the
   percent-decoded segment straight into the upstream URL. Fixed with a strict
   segment allowlist at both the route and provider layers.

Machine-readable records: [`findings.json`](findings.json) (passes
`validate-findings.cjs`).

## Fixes applied

1. **Unauthenticated `/v1/models` and `/metrics`** — both now require a valid
   master or virtual key (`KeyStore::authenticate_any`); model-scoped keys see
   only their allowed models. Regression tests in
   `crates/litellm-proxy/tests/e2e.rs`.
2. **World-readable key store** — JSON and SQLite persistence backends now
   create files with mode `0600` (Unix). Regression test asserts the mode.
4. **Quota bypass / slot leak / path traversal** — see Round 2 above; all
   fixed with regression tests in `crates/litellm-proxy/tests/e2e.rs`.

### Residual items after round 2

- Budget TOCTOU: `check_budget` runs pre-request and `record` post-response,
  so concurrent requests can overshoot a budget by up to the concurrency
  level (bounded overshoot; litellm has the same window).
- Substring guardrails are bypassable with unicode homoglyphs; inherent to the
  design, documented for operators.
- `/v1/models` and `/metrics` now require a key; prometheus scrapers must send
  a bearer token.

3. **Timing-unsafe master key comparison** — `is_master` now uses a
   constant-time XOR-fold comparison (`constant_time_eq`).

## Coverage notes (checked, no finding)

- Bearer extraction accepts `Authorization: Bearer` and `x-api-key`; error
  messages are uniform (no valid/invalid key oracle).
- Virtual keys are 96-bit random (`rand`), unguessable; no rate limit on auth
  attempts noted as residual hardening item, mitigated by key entropy.
- Axum's default 2 MB body limit bounds request size DoS.
- Request logs store masked keys only (`mask_key`).
- Admin routes (`/key/*`, `/model/*`, `/global/spend`, `/spend/logs`) all
  require the master key.
- Streaming SSE path releases parallel-request slots on completion.

## Residual items / recommendations

- Add auth-failure rate limiting (per-IP) for defense in depth.
- Consider hashing virtual keys at rest instead of storing plaintext.
- Master key comparison is now constant-time, but consider a
  message-authentication-code style check if the threat model includes
  local side channels.
