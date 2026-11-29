export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Record<string, string | boolean | EventListener> = {},
  ...children: (Node | string | null | undefined)[]
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (typeof v === "boolean") { if (v) node.setAttribute(k, ""); continue; }
    if (k.startsWith("on") && typeof v === "function") {
      node.addEventListener(k.slice(2), v as EventListener);
      continue;
    }
    node.setAttribute(k, v as string);
  }
  for (const c of children) {
    if (c == null) continue;
    node.append(typeof c === "string" ? document.createTextNode(c) : c);
  }
  return node;
}

export function esc(s: unknown): string {
  return String(s ?? "").replace(/[&<>"']/g,
    c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c] as string));
}

export function $(id: string): HTMLElement {
  const n = document.getElementById(id);
  if (!n) throw new Error(`missing #${id}`);
  return n;
}

export function fmtMoney(v: number | null | undefined, digits = 4): string {
  if (v == null) return "∞";
  return "$" + Number(v).toFixed(digits);
}

export function fmtNum(v: number | null | undefined): string {
  if (v == null) return "–";
  return Number(v).toLocaleString();
}

export function fmtTime(ts: number): string {
  return new Date(ts * 1000).toLocaleTimeString();
}

export function statusPill(status: number): string {
  const cls = status < 300 ? "ok" : status < 500 ? "warn" : "err";
  return `<span class="pill ${cls}">${status}</span>`;
}

export function skeleton(rows = 4, cols = 6): string {
  let out = "";
  for (let r = 0; r < rows; r++) {
    out += "<tr>";
    for (let c = 0; c < cols; c++) out += '<td><div class="skel"></div></td>';
    out += "</tr>";
  }
  return out;
}

export function emptyRow(cols: number, msg: string): string {
  return `<tr><td colspan="${cols}" class="empty">${msg}</td></tr>`;
}
