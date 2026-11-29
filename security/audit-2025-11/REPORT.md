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
| `rustllm.masterkey.timing.unsafe.compare` | informational | confirmed → fixed |
| `rustllm.unauth.models.metrics.disclosure` | low | confirmed → fixed |

Machine-readable records: [`findings.json`](findings.json) (passes
`validate-findings.cjs`).

## Fixes applied

1. **Unauthenticated `/v1/models` and `/metrics`** — both now require a valid
   master or virtual key (`KeyStore::authenticate_any`); model-scoped keys see
   only their allowed models. Regression tests in
   `crates/litellm-proxy/tests/e2e.rs`.
2. **World-readable key store** — JSON and SQLite persistence backends now
   create files with mode `0600` (Unix). Regression test asserts the mode.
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
