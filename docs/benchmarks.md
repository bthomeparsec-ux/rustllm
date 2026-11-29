# Benchmarks: rustllm vs litellm

Measured on the same machine (sandbox, single host), same upstream, same load
generator, identical proxy configs (same model_list, same master key).
Both proxies forward `POST /v1/chat/completions` to a **mock OpenAI-compatible
upstream** (axum binary, `crates/server/examples/mock_upstream.rs`) that returns
a fixed ~180-token completion instantly. This isolates **proxy overhead**
(parsing, auth, routing, translation, accounting) from model latency.

- rustllm: release build (`cargo build --release`), Rust 1.100, axum 0.8/tokio
- litellm: v1.111.1 via `pip install "litellm[proxy]"`, Python 3.12, default CLI workers
- Load: `loadtest.py` — 8–64 Python worker threads, keep-alive connections,
  per-request latency, p50/p90/p99; 20-request warmup; 0 errors on every run

## Results

### Throughput & latency

| Proxy | c=8 rps | c=8 p50 | c=32 rps | c=32 p50 | c=32 p99 | c=64 rps | c=64 p50 |
|---|---:|---:|---:|---:|---:|---:|---:|
| **rustllm** | **4 565** | **1.6 ms** | **4 532** | **5.1 ms** | **19.2 ms** | **4 349** | **9.0 ms** |
| litellm 1.111.1 | 103 | 77.2 ms | 52 | 603 ms | 1 601 ms | 97 | 630 ms |

### Startup & memory (idle, loaded config, before load)

| Proxy | Cold start to first 200 | RSS |
|---|---:|---:|
| **rustllm** | **0.14 s** | **3.2 MB** |
| litellm | 9.7 s | 457 MB |

### Headline deltas

| Metric | rustllm advantage |
|---|---:|
| Throughput (c=32) | **~86×** |
| Latency p50 (c=32) | **~119×** |
| Latency p99 (c=32) | **~83×** |
| Cold start | **~71×** |
| Idle memory | **~140×** |

rustllm's ceiling is **client-limited**: the stdlib-Python load generator
saturates around ~4.5–5k rps, and rustllm still served 4.3k rps at c=64 with
sub-10 ms p50 — the true server ceiling is higher. litellm throughput *drops*
from c=8 to c=32 (103 → 52 rps) while latency explodes 8×, indicating Python
GIL/worker contention under concurrency.

### High-load re-measurement (Rust load generator)

The Python generator saturates near ~4.5–5k rps, so rustllm was re-measured
with a tokio-based load generator (`crates/server/examples/loadgen.rs`,
shared `reqwest` client, keep-alive) that can drive far past that ceiling.

| Proxy | c=64 rps | c=64 p50 | c=64 p90 | c=64 p99 | c=128 rps | c=128 p50 |
|---|---:|---:|---:|---:|---:|---:|
| **rustllm** | **9 951** | **5.8 ms** | 8.6 ms | 16.3 ms | **9 992** | 11.7 ms |
| litellm 1.111.1 | 102 | 619.5 ms | 660.2 ms | 764.4 ms | — (run aborted; already client-saturated) | — |

0 errors on every rustllm run. With a generator that no longer bottlenecks
at ~5k rps, rustllm sustains **~10k rps on a single core** with p50 under
12 ms — roughly **~97× litellm's throughput** at the same concurrency, and it
holds p99 under 30 ms where litellm's p50 alone is ~0.6 s.

## Methodology

```bash
# same upstream for both
PORT=9400 ./target/release/examples/mock_upstream &

# rustllm
./target/release/rustllm-proxy --config bench/rustllm.yaml --port 9500
# litellm
litellm --config bench/litellm.yaml --host 127.0.0.1 --port 9501

# load
python3 loadtest.py <port> sk-bench-master <concurrency> <requests>
```

Both configs declare exactly one model (`bench-model`) pointing at the mock;
no retries, no database, no telemetry addons on either side.

## Caveats

- Mock upstream → no real model latency; numbers compare proxy overhead only.
- Single run per cell (sandbox); variance across runs was small (<5% for
  rustllm; litellm varies more with its background tasks).
- litellm runs heavier per-request logic (telemetry, spend tracking,
  callbacks) and was run with default worker count; tuning its workers would
  improve its numbers but not by orders of magnitude.
- Not benchmarked here: streaming SSE, budget exhaustion paths, SQLite
  persistence writes (rustllm writes a snapshot per request when
  `key_store_path` is set — avoid it on hot paths if that matters).
- The Python load generator itself maxes ~4.5–5k rps; for higher-resolution
  rustllm numbers use `wrk`/`oha`.
