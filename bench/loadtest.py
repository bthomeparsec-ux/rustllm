#!/usr/bin/env python3
"""Load generator for the rustllm-vs-litellm benchmark.

Pure stdlib: one HTTP connection per worker thread via http.client.
Measures per-request latency, reports req/s + percentiles.
"""
import http.client
import json
import statistics
import sys
import threading
import time

HOST = "127.0.0.1"
PORT = int(sys.argv[1])
KEY = sys.argv[2]
CONCURRENCY = int(sys.argv[3]) if len(sys.argv) > 3 else 32
TOTAL = int(sys.argv[4]) if len(sys.argv) > 4 else 2000

BODY = json.dumps({
    "model": "bench-model",
    "messages": [{"role": "user", "content": "hello benchmark"}],
}).encode()
HEADERS = {
    "Authorization": f"Bearer {KEY}",
    "Content-Type": "application/json",
}

latencies = []
errors = []
lock = threading.Lock()

def worker(n_requests):
    conn = http.client.HTTPConnection(HOST, PORT, timeout=60)
    local = []
    for _ in range(n_requests):
        t0 = time.perf_counter()
        try:
            conn.request("POST", "/v1/chat/completions", body=BODY, headers=HEADERS)
            resp = conn.getresponse()
            data = resp.read()
            dt = time.perf_counter() - t0
            if resp.status == 200:
                local.append(dt)
            else:
                with lock:
                    errors.append((resp.status, data[:120]))
        except Exception as e:
            dt = time.perf_counter() - t0
            with lock:
                errors.append(("exc", str(e)[:120]))
        # small pacing so we measure steady state, not thundering herd
    conn.close()
    with lock:
        latencies.extend(local)

def main():
    per = TOTAL // CONCURRENCY
    # warmup
    conn = http.client.HTTPConnection(HOST, PORT, timeout=30)
    for _ in range(20):
        conn.request("POST", "/v1/chat/completions", body=BODY, headers=HEADERS)
        r = conn.getresponse(); r.read()
        if r.status != 200:
            print("warmup failed:", r.status); sys.exit(1)
    conn.close()

    threads = [threading.Thread(target=worker, args=(per,)) for _ in range(CONCURRENCY)]
    t0 = time.perf_counter()
    for t in threads: t.start()
    for t in threads: t.join()
    elapsed = time.perf_counter() - t0

    lat = sorted(latencies)
    n = len(lat)
    def pct(p):
        if n == 0: return 0
        return lat[min(n - 1, int(n * p))]
    print(json.dumps({
        "concurrency": CONCURRENCY,
        "requests_sent": CONCURRENCY * per,
        "ok": n,
        "errors": len(errors),
        "elapsed_s": round(elapsed, 3),
        "rps": round(n / elapsed, 1),
        "p50_ms": round(pct(0.50) * 1000, 2),
        "p90_ms": round(pct(0.90) * 1000, 2),
        "p99_ms": round(pct(0.99) * 1000, 2),
        "mean_ms": round(statistics.mean(lat) * 1000, 2) if lat else 0,
        "sample_errors": errors[:3],
    }))

if __name__ == "__main__":
    main()
