//! In-memory response cache for identical non-streaming chat requests
//! (litellm's `cache: true`). Keyed by a hash of model + messages +
//! temperature/top_p/max_tokens; entries expire after the configured TTL.

use rustllm_core::ChatRequest;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Cache {
    enabled: bool,
    ttl: Duration,
    inner: Mutex<HashMap<u64, (Instant, Value)>>,
}

impl Cache {
    pub fn new(enabled: bool, ttl_seconds: Option<u64>) -> Self {
        Self {
            enabled,
            ttl: Duration::from_secs(ttl_seconds.unwrap_or(600)),
            inner: Mutex::new(HashMap::new()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn request_hash(req: &ChatRequest) -> u64 {
        let mut hasher = std::hash::DefaultHasher::new();
        use std::hash::{Hash, Hasher};
        req.model.hash(&mut hasher);
        for m in &req.messages {
            format!("{:?}", m.role).hash(&mut hasher);
            m.content.as_ref().map(|c| c.text()).hash(&mut hasher);
            m.name.hash(&mut hasher);
        }
        req.temperature.map(f64::to_bits).hash(&mut hasher);
        req.top_p.map(f64::to_bits).hash(&mut hasher);
        req.max_tokens.hash(&mut hasher);
        hasher.finish()
    }

    pub fn get(&self, req: &ChatRequest) -> Option<Value> {
        if !self.enabled {
            return None;
        }
        let k = Self::request_hash(req);
        let mut map = self.inner.lock().unwrap();
        match map.get(&k) {
            Some((at, v)) if at.elapsed() < self.ttl => Some(v.clone()),
            Some(_) => {
                map.remove(&k);
                None
            }
            None => None,
        }
    }

    pub fn put(&self, req: &ChatRequest, resp: &Value) {
        if !self.enabled {
            return;
        }
        let k = Self::request_hash(req);
        self.inner
            .lock()
            .unwrap()
            .insert(k, (Instant::now(), resp.clone()));
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    pub fn clear(&self) {
        self.inner.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustllm_core::{Message, Role};

    fn req(model: &str, text: &str) -> ChatRequest {
        let mut r = ChatRequest::new(model.to_string(), vec![Message { role: Role::User, content: None, name: None, tool_calls: None, tool_call_id: None }]);
        r.messages[0].content = Some(rustllm_core::MessageContent::Text(text.to_string()));
        r
    }

    #[test]
    fn disabled_cache_is_noop() {
        let c = Cache::new(false, None);
        let r = req("m", "hi");
        assert!(c.get(&r).is_none());
        c.put(&r, &serde_json::json!({"a": 1}));
        assert!(c.get(&r).is_none());
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn hit_miss_and_ttl_expiry() {
        let c = Cache::new(true, Some(0));
        let r = req("m", "hi");
        assert!(c.get(&r).is_none(), "miss first");
        c.put(&r, &serde_json::json!({"a": 1}));
        // ttl=0 means instant expiry
        assert!(c.get(&r).is_none(), "expired entry must be dropped");
        assert_eq!(c.len(), 0);

        let c = Cache::new(true, Some(60));
        c.put(&r, &serde_json::json!({"a": 1}));
        assert_eq!(c.get(&r).unwrap()["a"], 1, "hit within ttl");
        let other = req("m", "different");
        assert!(c.get(&other).is_none(), "different body misses");
        let other_model = req("other", "hi");
        assert!(c.get(&other_model).is_none(), "different model misses");
    }

    #[test]
    fn temperature_part_of_key() {
        let c = Cache::new(true, None);
        let mut a = req("m", "hi");
        a.temperature = Some(0.5);
        let mut b = req("m", "hi");
        b.temperature = Some(0.9);
        assert_ne!(Cache::request_hash(&a), Cache::request_hash(&b));
        c.put(&a, &serde_json::json!({"t": 0.5}));
        assert!(c.get(&b).is_none(), "same body, different temperature misses");
    }

    #[test]
    fn parse_budget_duration_shapes_keys_independently() {
        // cache keyed per-request; two live caches never collide
        let c1 = Cache::new(true, None);
        let c2 = Cache::new(true, None);
        let r = req("m", "hi");
        c1.put(&r, &serde_json::json!({"from": 1}));
        c2.put(&r, &serde_json::json!({"from": 2}));
        assert_eq!(c1.get(&r).unwrap()["from"], 1);
        assert_eq!(c2.get(&r).unwrap()["from"], 2);
    }
}
