//! High-throughput load generator (tokio + shared reqwest client) used to
//! find the proxy's true ceiling; the stdlib-Python generator saturates
//! around ~4.5-5k rps and underestimates it.

use std::sync::Arc;
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let port: u16 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(9500);
    let key = args.get(2).cloned().unwrap_or_else(|| "sk-master".into());
    let concurrency: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(64);
    let total: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(20000);
    let url = format!("http://127.0.0.1:{port}/v1/chat/completions");

    let client = reqwest::Client::builder()
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(concurrency as usize + 8)
        .tcp_nodelay(true)
        .build()
        .unwrap();
    let body = r#"{"model":"bench-model","messages":[{"role":"user","content":"hello benchmark"}]}"#;

    // warmup
    for _ in 0..50 {
        let r = client
            .post(&url)
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        if r.status().as_u16() != 200 {
            panic!("warmup failed: {}", r.status());
        }
    }

    let per = total / concurrency;
    let latencies: std::sync::Arc<std::sync::Mutex<Vec<Duration>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::with_capacity(total)));
    let ok = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let errs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let t0 = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..concurrency {
        let client = client.clone();
        let url = url.clone();
        let key = key.clone();
        let latencies = latencies.clone();
        let ok = ok.clone();
        let errs = errs.clone();
        handles.push(tokio::spawn(async move {
            for _ in 0..per {
                let t = Instant::now();
                match client
                    .post(&url)
                    .header("authorization", format!("Bearer {key}"))
                    .header("content-type", "application/json")
                    .body(body)
                    .send()
                    .await
                {
                    Ok(r) if r.status().as_u16() == 200 => {
                        let _ = r.bytes().await;
                        ok.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        latencies.lock().unwrap().push(t.elapsed());
                    }
                    Ok(r) => {
                        errs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let status = r.status();
                        let _ = r.bytes().await;
                        if errs.load(std::sync::atomic::Ordering::Relaxed) == 1 {
                            eprintln!("error sample: {status}");
                        }
                    }
                    Err(e) => {
                        errs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        eprintln!("req error: {e}");
                    }
                }
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let mut lat = Arc::try_unwrap(latencies).unwrap_or_else(|_| unreachable!()).into_inner().unwrap();
    lat.sort();
    let n = lat.len();
    let pct = |p: f64| -> f64 {
        if n == 0 { return 0.0; }
        lat[(n as f64 * p) as usize % n].as_secs_f64() * 1000.0
    };
    println!(
        "{}",
        serde_json::json!({
            "concurrency": concurrency,
            "ok": ok.load(std::sync::atomic::Ordering::Relaxed),
            "errors": errs.load(std::sync::atomic::Ordering::Relaxed),
            "elapsed_s": (elapsed * 1000.0).round() / 1000.0,
            "rps": (n as f64 / elapsed * 10.0).round() / 10.0,
            "p50_ms": (pct(0.50) * 100.0).round() / 100.0,
            "p90_ms": (pct(0.90) * 100.0).round() / 100.0,
            "p99_ms": (pct(0.99) * 100.0).round() / 100.0,
        })
    );
}
