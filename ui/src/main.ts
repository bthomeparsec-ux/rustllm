import { Api, ApiError } from "./api";
import { el, $, esc, fmtMoney, fmtNum, fmtTime, skeleton, emptyRow } from "./dom";
import { barChart, type Point } from "./charts";
import type { GlobalSpend, KeyInfo, ModelInfo, RequestLog, View } from "./types";

const KEY_STORAGE = "rustllm_key";
const api = new Api(() => sessionStorage.getItem(KEY_STORAGE) ?? "");

let authed = false;
let currentView: View = "overview";
let timer: ReturnType<typeof setInterval> | null = null;
let logsCache: RequestLog[] = [];

const NAV: { id: View; label: string; icon: string }[] = [
  { id: "overview", label: "Overview", icon: "◧" },
  { id: "keys", label: "Virtual keys", icon: "⚿" },
  { id: "models", label: "Models", icon: "⬡" },
  { id: "logs", label: "Request logs", icon: "≡" },
  { id: "playground", label: "Chat playground", icon: "✦" },
];

function toast(msg: string, kind: "ok" | "err" = "ok"): void {
  const t = el("div", { class: `toast ${kind}` }, msg);
  document.body.append(t);
  requestAnimationFrame(() => t.classList.add("show"));
  setTimeout(() => { t.classList.remove("show"); setTimeout(() => t.remove(), 300); }, 3200);
}

function banner(msg: string | null): void {
  const b = $("banner");
  if (!msg) { b.style.display = "none"; return; }
  b.textContent = msg;
  b.style.display = "block";
}

function requireAuth(): boolean {
  if (authed) return true;
  banner("Sign in with the master key to load data.");
  return false;
}

async function guard<T>(fn: () => Promise<T>): Promise<T | null> {
  try {
    return await fn();
  } catch (e) {
    if (e instanceof ApiError && e.status === 401) {
      authed = false;
      sessionStorage.removeItem(KEY_STORAGE);
      banner("Unauthorized — enter the master key. Virtual keys cannot open the dashboard.");
    } else {
      banner(e instanceof Error ? e.message : String(e));
    }
    return null;
  }
}

// ---------------------------------------------------------------- overview

function groupRequestsByMinute(logs: RequestLog[]): Point[] {
  const buckets = new Map<number, number>();
  for (const l of logs) {
    const m = Math.floor(l.timestamp / 60) * 60;
    buckets.set(m, (buckets.get(m) ?? 0) + 1);
  }
  return [...buckets.entries()]
    .sort((a, b) => a[0] - b[0])
    .slice(-12)
    .map(([ts, n]) => ({ label: new Date(ts * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }), value: n }));
}

async function viewOverview(): Promise<void> {
  if (!requireAuth()) return;
  const [spend, keys, logs] = await Promise.all([
    guard(() => api.globalSpend()) as Promise<GlobalSpend | null>,
    guard(() => api.keys()) as Promise<{ keys: KeyInfo[] } | null>,
    guard(() => api.logs()) as Promise<{ logs: RequestLog[] } | null>,
  ]);
  if (!spend) return;
  logsCache = logs?.logs ?? [];

  const k = keys?.keys ?? [];
  const blocked = k.filter(x => x.blocked).length;
  $("cards").innerHTML = "";
  $("cards").append(
    statCard("Total spend", fmtMoney(spend.total_spend), "usd"),
    statCard("Requests", fmtNum(spend.total_requests), "req"),
    statCard("Tokens", fmtNum(spend.total_tokens), "tok"),
    statCard("Models", "", "mdl", async () => (await api.models()).data.length),
    statCard("Active keys", `${fmtNum(k.length - blocked)}`, "key", undefined, blocked ? `${blocked} blocked` : undefined),
  );
  setChart(groupRequestsByMinute(logsCache));
}

function statCard(label: string, value: string, cls: string, lazy?: () => Promise<number>, sub?: string) {
  const v = el("div", { class: "value" }, value || "…");
  const card = el("div", { class: `stat ${cls}` }, el("div", { class: "label" }, label), v);
  if (sub) card.append(el("div", { class: "sub muted" }, sub));
  if (lazy) void lazy().then(n => { v.textContent = fmtNum(n); }).catch(() => { v.textContent = "–"; });
  return card;
}

function setChart(points: Point[]): void {
  $("chart").innerHTML = barChart(points);
}

// ---------------------------------------------------------------- keys

async function viewKeys(): Promise<void> {
  if (!requireAuth()) return;
  const tb = $("keys-body");
  tb.innerHTML = skeleton(3, 10);
  const d = await guard(() => api.keys()) as { keys: KeyInfo[] } | null;
  if (!d) return;
  const keys = d.keys ?? [];
  if (!keys.length) { tb.innerHTML = emptyRow(10, "no virtual keys — create one above"); return; }
  tb.innerHTML = "";
  for (const k of keys) {
    tb.append(el("tr", {},
      el("td", { class: "mono" }, k.key),
      el("td", {}, k.alias),
      el("td", {}, k.team_id ?? "–"),
      el("td", {}, fmtMoney(k.max_budget)),
      el("td", {}, "$" + Number(k.spend).toFixed(4)),
      el("td", {}, fmtNum(k.total_requests)),
      el("td", {}, k.rpm_limit != null ? String(k.rpm_limit) : "∞"),
      el("td", {}, (k.models && k.models.length) ? k.models.join(", ") : "all"),
      el("td", {}, el("span", { class: `pill ${k.blocked ? "err" : "ok"}` }, k.blocked ? "blocked" : "active")),
      el("td", {},
        k.blocked
          ? el("button", { class: "btn small", onclick: () => doUnblock(k.key) }, "Unblock")
          : el("button", { class: "btn small danger", onclick: () => doBlock(k.key) }, "Block"),
      ),
    ));
  }
}

async function doBlock(key: string): Promise<void> {
  if (!(await guard(() => api.blockKey(key)))) return;
  toast("blocked " + key);
  void viewKeys();
}

async function doUnblock(key: string): Promise<void> {
  if (!(await guard(() => api.updateKey({ key, blocked: false })))) return;
  toast("unblocked " + key);
  void viewKeys();
}

async function doGenerate(): Promise<void> {
  const alias = ($("nk-alias") as HTMLInputElement).value.trim() || "dashboard-key";
  const budget = ($("nk-budget") as HTMLInputElement).value;
  const rpm = ($("nk-rpm") as HTMLInputElement).value;
  const models = ($("nk-models") as HTMLInputElement).value.trim();
  const body: Record<string, unknown> = { key_alias: alias };
  if (budget) body.max_budget = Number(budget);
  if (rpm) body.rpm_limit = Number(rpm);
  if (models) body.models = models.split(",").map(s => s.trim()).filter(Boolean);
  const vk = await guard(() => api.generateKey(body)) as { key: string } | null;
  if (!vk) return;
  toast("created " + vk.key);
  for (const id of ["nk-alias", "nk-budget", "nk-rpm", "nk-models"]) ($(id) as HTMLInputElement).value = "";
  void viewKeys();
}

// ---------------------------------------------------------------- models

async function viewModels(): Promise<void> {
  if (!requireAuth()) return;
  const tb = $("models-body");
  tb.innerHTML = skeleton(3, 3);
  const [names, info] = await Promise.all([
    guard(() => api.models()) as Promise<{ data: { id: string }[] } | null>,
    guard(() => api.modelInfo()) as Promise<{ models: ModelInfo[] } | null>,
  ]);
  if (!names) return;
  const details = new Map<string, ModelInfo>((info?.models ?? []).map(m => [m.model_name, m]));
  tb.innerHTML = "";
  if (!names.data.length) { tb.innerHTML = emptyRow(3, "no models configured"); return; }
  for (const m of names.data) {
    const d = details.get(m.id);
    const dep = d?.deployments?.[0];
    tb.append(el("tr", {},
      el("td", { class: "mono" }, m.id),
      el("td", {}, el("span", { class: "pill ok" }, dep?.provider ?? "openai-compatible")),
      el("td", { class: "mono" }, dep?.model ?? "–"),
      el("td", {}, dep ? `w${dep.weight}` : ""),
    ));
  }
}

// ---------------------------------------------------------------- logs

async function viewLogs(): Promise<void> {
  if (!requireAuth()) return;
  const tb = $("logs-body");
  tb.innerHTML = skeleton(6, 9);
  const d = await guard(() => api.logs()) as { logs: RequestLog[] } | null;
  if (!d) return;
  const logs = d.logs ?? [];
  logsCache = logs;
  tb.innerHTML = "";
  if (!logs.length) { tb.innerHTML = emptyRow(9, "no requests yet"); return; }
  for (const l of logs) {
    tb.append(el("tr", {},
      el("td", { class: "muted" }, fmtTime(l.timestamp)),
      el("td", { class: "mono small" }, l.request_id),
      el("td", { class: "mono small" }, l.key),
      el("td", { class: "mono" }, l.model),
      el("td", {}, `${l.prompt_tokens}/${l.completion_tokens}`),
      el("td", {}, "$" + Number(l.cost).toFixed(5)),
      el("td", {}, el("span", { class: `pill ${l.status < 300 ? "ok" : l.status < 500 ? "warn" : "err"}` }, String(l.status))),
      el("td", {}, l.duration_ms + "ms"),
      el("td", {}, l.stream ? "sse" : "json"),
    ));
  }
}

// ---------------------------------------------------------------- playground

async function viewPlayground(): Promise<void> {
  if (!requireAuth()) return;
  const sel = $("pg-model") as HTMLSelectElement;
  sel.innerHTML = '<option value="">loading…</option>';
  const names = await guard(() => api.models()) as { data: { id: string }[] } | null;
  if (!names) return;
  sel.innerHTML = "";
  for (const m of names.data) sel.append(el("option", { value: m.id }, m.id));
}

async function doSend(): Promise<void> {
  const model = ($("pg-model") as HTMLSelectElement).value;
  const input = $("pg-input") as HTMLInputElement;
  const msg = input.value.trim();
  if (!model || !msg) return;
  input.value = "";
  const out = $("pg-output");
  out.append(el("div", { class: "pg-user" }, esc(msg)));
  const reply = el("div", { class: "pg-assistant" }, "");
  out.append(reply);
  out.scrollTop = out.scrollHeight;
  try {
    await api.chat(model, msg, (chunk) => {
      reply.textContent += chunk;
      out.scrollTop = out.scrollHeight;
    });
  } catch (e) {
    reply.textContent += e instanceof ApiError && e.status === 401
      ? " (unauthorized)" : " [error: " + (e instanceof Error ? e.message : "?") + "]";
  }
}

// ---------------------------------------------------------------- shell

function renderNav(): void {
  const nav = $("nav");
  nav.innerHTML = "";
  for (const n of NAV) {
    nav.append(el("button", {
      class: `nav-item ${n.id === currentView ? "active" : ""}`,
      onclick: () => { currentView = n.id; renderNav(); showView(); },
    }, el("span", { class: "icon" }, n.icon), n.label));
  }
}

function showView(): void {
  for (const v of NAV) {
    const s = $(`view-${v.id}`);
    if (s) s.style.display = v.id === currentView ? "" : "none";
  }
  banner(null);
  ({
    overview: viewOverview,
    keys: viewKeys,
    models: viewModels,
    logs: viewLogs,
    playground: viewPlayground,
  })[currentView]();
}

function signIn(): void {
  const input = $("key-input") as HTMLInputElement;
  const key = input.value.trim();
  if (!key) { banner("Enter the master key."); return; }
  sessionStorage.setItem(KEY_STORAGE, key);
  authed = true;
  $("authbar").classList.add("authed");
  showView();
}

function signOut(): void {
  sessionStorage.removeItem(KEY_STORAGE);
  authed = false;
  ($("key-input") as HTMLInputElement).value = "";
  $("authbar").classList.remove("authed");
  banner("Signed out.");
}

async function loadHealth(): Promise<void> {
  const dot = $("health");
  try {
    const r = await fetch("/health/readiness");
    dot.innerHTML = `<span class="dot ${r.ok ? "up" : "down"}"></span>${r.ok ? "ready" : "degraded"}`;
  } catch {
    dot.innerHTML = '<span class="dot down"></span>unreachable';
  }
}

function startAutoRefresh(): void {
  if (timer) clearInterval(timer);
  timer = setInterval(() => {
    void loadHealth();
    if (authed && currentView !== "playground") showView();
  }, 10000);
}

function boot(): void {
  renderNav();
  $("save-key").addEventListener("click", signIn);
  $("key-input").addEventListener("keydown", e => { if ((e as KeyboardEvent).key === "Enter") signIn(); });
  $("sign-out").addEventListener("click", signOut);
  $("refresh").addEventListener("click", () => showView());
  $("gen-key").addEventListener("click", doGenerate);
  $("pg-send").addEventListener("click", doSend);
  $("pg-input").addEventListener("keydown", e => { if ((e as KeyboardEvent).key === "Enter") doSend(); });

  void loadHealth();
  startAutoRefresh();

  const saved = sessionStorage.getItem(KEY_STORAGE);
  if (saved) {
    authed = true;
    ($("key-input") as HTMLInputElement).value = saved;
    $("authbar").classList.add("authed");
  }
  showView();
}

boot();
