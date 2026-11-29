# Admin dashboard (UI)

rustllm ships an admin dashboard at **`GET /ui`** (root `/` redirects there).

## Stack

Like LiteLLM's dashboard, the frontend is written in **TypeScript** — but it
compiles to a single JS + CSS bundle (esbuild, `ui/` directory) that is
embedded into the Rust binary via `include_str!`. Zero runtime dependencies,
no CDN, no static file server, single binary.

```
ui/                          # TypeScript source (npm project)
  src/main.ts                # app shell, views, state
  src/api.ts                 # typed API client + SSE streaming chat
  src/types.ts               # response types
  src/dom.ts                 # DOM/render helpers (all HTML-escaped)
  src/charts.ts              # dependency-free SVG charts
  src/styles.css             # design system
  build.mjs                  # esbuild -> ../crates/litellm-proxy/src/ui-assets/
crates/litellm-proxy/src/ui-assets/   # committed build output (app.js, app.css)
crates/litellm-proxy/src/ui.rs        # serves shell + bundle at /ui
```

Rebuild the frontend with `npm install && npm run build` inside `ui/` (type
checks with `tsc --noEmit`, then bundles with esbuild). The built assets are
committed so the Rust build never requires Node.

## Access

Open `http://<proxy-host>:<port>/ui` and sign in with the **master key**
(`general_settings.master_key`). The key is kept in `sessionStorage` in the
browser only and is sent as `Authorization: Bearer <key>` on every API call.
Virtual keys cannot open the dashboard — every data endpoint it uses
requires the master key.

## Views

| View | Features |
|---|---|
| **Overview** | Spend/requests/tokens/models/keys cards, requests-per-minute bar chart, health indicator, auto-refresh every 10s |
| **Virtual keys** | Table with budget/spend/RPM/model scope, generate form, one-click block/unblock |
| **Models** | Model names with provider deployments and weights |
| **Request logs** | Latest 100 requests: status pills, latency, cost, sse/json |
| **Chat playground** | Live **streaming** chat through the proxy against any configured model |

## Security model

- The served shell and bundle contain **no secrets and no data**; everything
  is fetched through the authenticated admin APIs.
- All dynamic rendering goes through an HTML-escaping helper; API values are
  never injected as markup.
- Unauthenticated users get an empty shell; every API call without a valid
  master key returns 401.
- Tests: unit test (no key material in shell or bundle), e2e suite (shell
  serve, JS/CSS content types, API wiring in the bundle, `/` → `/ui`
  redirect).
