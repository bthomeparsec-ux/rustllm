export class ApiError extends Error {
  constructor(public status: number, public path: string) {
    super(`${path} -> ${status}`);
  }
}

export class Api {
  constructor(private key: () => string) {}

  private headers(extra?: Record<string, string>): Record<string, string> {
    return {
      "Authorization": `Bearer ${this.key()}`,
      "Content-Type": "application/json",
      ...extra,
    };
  }

  private async fetch<T>(path: string, opts?: RequestInit): Promise<T> {
    const r = await fetch(path, { ...opts, headers: this.headers() });
    if (!r.ok) throw new ApiError(r.status, path);
    const ct = r.headers.get("content-type") || "";
    return (ct.includes("json") ? r.json() : r.text()) as Promise<T>;
  }

  globalSpend() { return this.fetch("/global/spend"); }
  keys() { return this.fetch<{ keys: unknown[] }>("/key/info"); }
  models() { return this.fetch<{ data: { id: string }[] }>("/v1/models"); }
  modelInfo() { return this.fetch("/model/info"); }
  logs() { return this.fetch("/spend/logs"); }
  health() { return fetch("/health/readiness").then(r => ({ status: r.status })); }

  generateKey(body: Record<string, unknown>) {
    return this.fetch("/key/generate", { method: "POST", body: JSON.stringify(body) });
  }

  blockKey(key: string) {
    return this.fetch("/key/block", { method: "POST", body: JSON.stringify({ key }) });
  }

  updateKey(body: Record<string, unknown>) {
    return this.fetch("/key/update", { method: "POST", body: JSON.stringify(body) });
  }

  async chat(model: string, message: string, onChunk: (text: string) => void): Promise<void> {
    const r = await fetch("/v1/chat/completions", {
      method: "POST",
      headers: this.headers(),
      body: JSON.stringify({
        model,
        stream: true,
        messages: [{ role: "user", content: message }],
      }),
    });
    if (r.status === 401) throw new ApiError(401, "/v1/chat/completions");
    if (!r.ok || !r.body) throw new ApiError(r.status, "/v1/chat/completions");
    const reader = r.body.getReader();
    const dec = new TextDecoder();
    let buf = "";
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      buf += dec.decode(value, { stream: true });
      const lines = buf.split("\n");
      buf = lines.pop() ?? "";
      for (const line of lines) {
        const data = line.startsWith("data: ") ? line.slice(6) : "";
        if (!data || data === "[DONE]") continue;
        try {
          const j = JSON.parse(data);
          const delta = j.choices?.[0]?.delta?.content;
          if (typeof delta === "string") onChunk(delta);
        } catch { /* partial line or error event */ }
      }
    }
  }
}
