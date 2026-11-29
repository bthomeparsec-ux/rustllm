# Admin dashboard (UI)

rustllm ships a zero-dependency admin dashboard at **`GET /ui`** (root `/`
redirects there). The shell is a single HTML file embedded in the binary via
`include_str!` (`crates/litellm-proxy/src/ui.html`) — no static file serving,
no CDN, no build step, no extra crates.

## Access

Open `http://<proxy-host>:<port>/ui` and sign in with the **master key**
(`general_settings.master_key`). The key is kept in `sessionStorage` in the
browser only and is sent as `Authorization: Bearer <key>` on every API call.
Virtual keys cannot open the dashboard — all data endpoints it uses
(`/global/spend`, `/key/info`, `/model/info`, `/spend/logs`, `/key/generate`,
`/key/block`, `/key/update`) require the master key.

## Features

| Panel | Data source |
|---|---|
| Overview cards (spend, requests, tokens, models, keys) | `GET /global/spend`, `/v1/models`, `/key/info` |
| Health indicator | `GET /health/readiness` (auto-refreshes every 10s) |
| Virtual keys table — spend, budget, RPM, model scope, block/unblock | `GET /key/info`, `POST /key/block`, `POST /key/update` |
| Generate key form (alias, budget, RPM, model scope) | `POST /key/generate` |
| Models table with provider + upstream deployment | `GET /v1/models` + `/model/info` |
| Recent requests log (status, latency, cost, tokens, sse/json) | `GET /spend/logs` |

## Security model

- The served HTML shell contains **no secrets and no data**; every value is
  fetched client-side through the authenticated admin APIs.
- All rendering uses an HTML-escaping helper; API values are never injected
  as markup.
- Unauthenticated users get the empty shell; every API call without a valid
  master key returns 401.
- A regression test asserts the shell embeds no key material, and the e2e
  suite covers the 200/`text-html` shell response and the `/` → `/ui`
  redirect.

## Notes

- The dashboard is intentionally a single file (~13 KB) — it loads
  instantly, works offline (same-origin), and adds zero runtime dependencies
  to the proxy.
- For programmatic monitoring prefer `/metrics` (Prometheus, requires a
  valid key) over scraping the dashboard.
