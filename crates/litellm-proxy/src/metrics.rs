use std::collections::HashMap;
use std::sync::Mutex;

/// Prometheus-style counters, rendered as text exposition format.
#[derive(Debug)]
pub struct MetricsStore {
    counters: Mutex<HashMap<String, u64>>,
    gauges: Mutex<HashMap<String, f64>>,
}

impl MetricsStore {
    pub fn new() -> Self {
        Self {
            counters: Mutex::new(HashMap::new()),
            gauges: Mutex::new(HashMap::new()),
        }
    }

    pub fn inc_counter(&self, name: &str, labels: &[(&str, &str)]) {
        *self
            .counters
            .lock()
            .unwrap()
            .entry(format_key(name, labels))
            .or_insert(0) += 1;
    }

    pub fn add_counter(&self, name: &str, labels: &[(&str, &str)], value: u64) {
        *self
            .counters
            .lock()
            .unwrap()
            .entry(format_key(name, labels))
            .or_insert(0) += value;
    }

    pub fn set_gauge(&self, name: &str, labels: &[(&str, &str)], value: f64) {
        self.gauges
            .lock()
            .unwrap()
            .insert(format_key(name, labels), value);
    }

    pub fn get_counter(&self, name: &str, labels: &[(&str, &str)]) -> u64 {
        self.counters
            .lock()
            .unwrap()
            .get(&format_key(name, labels))
            .copied()
            .unwrap_or(0)
    }

    /// Prometheus text exposition format, sorted for stable output.
    pub fn render(&self) -> String {
        let counters = self.counters.lock().unwrap();
        let gauges = self.gauges.lock().unwrap();
        let mut out = String::new();
        let mut keys: Vec<&String> = counters.keys().collect();
        keys.sort();
        for k in keys {
            let v = counters[k];
            out.push_str(&format!("{} {}\n", metric_line(k), v));
        }
        let mut gkeys: Vec<&String> = gauges.keys().collect();
        gkeys.sort();
        for k in gkeys {
            let v = gauges[k];
            out.push_str(&format!("{} {}\n", metric_line(k), v));
        }
        out
    }
}

impl Default for MetricsStore {
    fn default() -> Self {
        Self::new()
    }
}

fn format_key(name: &str, labels: &[(&str, &str)]) -> String {
    if labels.is_empty() {
        name.to_string()
    } else {
        let l: Vec<String> = labels
            .iter()
            .map(|(k, v)| format!("{k}=\"{v}\""))
            .collect();
        format!("{name}{{{}}}", l.join(","))
    }
}

/// "name{k=\"v\",...} value" -> keep name + label section, escaping done by caller
fn metric_line(key: &str) -> String {
    key.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_accumulate_per_label_set() {
        let m = MetricsStore::new();
        m.inc_counter("rustllm_requests_total", &[("status", "200"), ("model", "gpt-4o")]);
        m.inc_counter("rustllm_requests_total", &[("status", "200"), ("model", "gpt-4o")]);
        m.inc_counter("rustllm_requests_total", &[("status", "500"), ("model", "gpt-4o")]);
        assert_eq!(m.get_counter("rustllm_requests_total", &[("status", "200"), ("model", "gpt-4o")]), 2);
        assert_eq!(m.get_counter("rustllm_requests_total", &[("status", "500"), ("model", "gpt-4o")]), 1);
        assert_eq!(m.get_counter("rustllm_requests_total", &[("status", "404"), ("model", "gpt-4o")]), 0);
    }

    #[test]
    fn add_counter_sums() {
        let m = MetricsStore::new();
        m.add_counter("rustllm_tokens_total", &[("direction", "prompt")], 10);
        m.add_counter("rustllm_tokens_total", &[("direction", "prompt")], 15);
        assert_eq!(m.get_counter("rustllm_tokens_total", &[("direction", "prompt")]), 25);
    }

    #[test]
    fn gauges_overwrite() {
        let m = MetricsStore::new();
        m.set_gauge("rustllm_active_requests", &[], 3.0);
        m.set_gauge("rustllm_active_requests", &[], 2.0);
        let rendered = m.render();
        assert!(rendered.contains("rustllm_active_requests 2"));
        assert!(!rendered.contains("rustllm_active_requests 3"));
    }

    #[test]
    fn render_prometheus_format() {
        let m = MetricsStore::new();
        m.inc_counter("rustllm_requests_total", &[("status", "200")]);
        m.add_counter("rustllm_spend_dollars_total", &[], 1.5_f64 as u64);
        let r = m.render();
        assert!(r.contains("rustllm_requests_total{status=\"200\"} 1"));
        assert!(r.contains("rustllm_spend_dollars_total 1"), "render: {r}");
    }

    #[test]
    fn unlabelled_counter() {
        let m = MetricsStore::new();
        m.inc_counter("rustllm_uptime_checks", &[]);
        assert_eq!(m.get_counter("rustllm_uptime_checks", &[]), 1);
        assert!(m.render().contains("rustllm_uptime_checks 1"));
    }
}
