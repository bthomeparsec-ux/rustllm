use rand::Rng;
use std::collections::HashMap;
use std::sync::Mutex;

/// Virtual key: litellm-style generated key with budgets and model
/// restrictions, held in an in-memory store (Prisma DB in the Python
/// proxy; swappable via this module).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VirtualKey {
    pub key: String,
    pub key_alias: String,
    pub max_budget: Option<f64>,
    pub max_parallel_requests: Option<u32>,
    pub rpm_limit: Option<u32>,
    pub models: Option<Vec<String>>,
    pub blocked: bool,
    pub expires_at: Option<u64>,
}

#[derive(Debug, Default)]
pub struct KeyStore {
    master_key: Option<String>,
    keys: Mutex<HashMap<String, VirtualKey>>,
}

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("invalid api key")]
    Unauthorized,
    #[error("key blocked")]
    Blocked,
    #[error("key expired")]
    Expired,
    #[error("max budget exceeded: spent {spent:.4}, budget {budget:.2}")]
    BudgetExceeded { spent: f64, budget: f64 },
    #[error("model {0} not allowed for this key")]
    ModelNotAllowed(String),
    #[error("rpm limit exceeded: {0} rpm")]
    RpmExceeded(u32),
}

impl KeyStore {
    pub fn new(master_key: Option<String>) -> Self {
        Self { master_key, keys: Mutex::new(HashMap::new()) }
    }

    pub fn master_key(&self) -> Option<&String> {
        self.master_key.as_ref()
    }

    pub fn is_master(&self, key: &str) -> bool {
        self.master_key.as_deref() == Some(key)
    }

    pub fn generate(
        &self,
        key_alias: impl Into<String>,
        max_budget: Option<f64>,
        models: Option<Vec<String>>,
        rpm_limit: Option<u32>,
    ) -> VirtualKey {
        let key = format!("sk-{}", random_hex(24));
        let vk = VirtualKey {
            key: key.clone(),
            key_alias: key_alias.into(),
            max_budget,
            max_parallel_requests: None,
            rpm_limit,
            models,
            blocked: false,
            expires_at: None,
        };
        self.keys.lock().unwrap().insert(key, vk.clone());
        vk
    }

    pub fn get(&self, key: &str) -> Option<VirtualKey> {
        self.keys.lock().unwrap().get(key).cloned()
    }

    pub fn block(&self, key: &str) {
        if let Some(vk) = self.keys.lock().unwrap().get_mut(key) {
            vk.blocked = true;
        }
    }

    pub fn all_keys(&self) -> Vec<VirtualKey> {
        self.keys.lock().unwrap().values().cloned().collect()
    }

    pub fn restore(&self, keys: Vec<VirtualKey>) {
        let mut map = self.keys.lock().unwrap();
        for vk in keys {
            map.insert(vk.key.clone(), vk);
        }
    }

    /// Validate a bearer token for a request to `model`.
    pub fn authenticate(&self, key: Option<&str>, model: &str) -> Result<(), KeyError> {
        let key = key.ok_or(KeyError::Unauthorized)?;
        if self.is_master(key) {
            return Ok(());
        }
        let vk = self.get(key).ok_or(KeyError::Unauthorized)?;
        if vk.blocked {
            return Err(KeyError::Blocked);
        }
        if let Some(exp) = vk.expires_at {
            if litellm_core::now_secs() > exp {
                return Err(KeyError::Expired);
            }
        }
        if let Some(models) = &vk.models {
            if !models.is_empty() && !models.iter().any(|m| m == model || model.starts_with(m)) {
                return Err(KeyError::ModelNotAllowed(model.to_string()));
            }
        }
        Ok(())
    }

    pub fn check_budget(&self, key: Option<&str>, spent: f64) -> Result<(), KeyError> {
        if self.is_master(key.unwrap_or("")) {
            return Ok(());
        }
        if let Some(vk) = key.and_then(|k| self.get(k)) {
            if let Some(budget) = vk.max_budget {
                if spent > budget {
                    return Err(KeyError::BudgetExceeded { spent, budget });
                }
            }
        }
        Ok(())
    }
}

/// In-memory spend/rpm tracker per key.
#[derive(Debug, Default)]
pub struct SpendTracker {
    inner: Mutex<HashMap<String, KeySpend>>,
}

#[derive(Debug, Clone, Default)]
pub struct KeySpend {
    pub total_spend: f64,
    pub total_requests: u64,
    pub total_tokens: u64,
    pub rpm_window_start: Option<std::time::Instant>,
    pub rpm_count: u32,
}

impl SpendTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, key: &str, cost: f64, tokens: u64) -> KeySpend {
        let mut map = self.inner.lock().unwrap();
        let entry = map.entry(key.to_string()).or_default();
        entry.total_spend += cost;
        entry.total_requests += 1;
        entry.total_tokens += tokens;
        entry.clone()
    }

    pub fn check_rpm(&self, key: &str, limit: u32) -> bool {
        let mut map = self.inner.lock().unwrap();
        let entry = map.entry(key.to_string()).or_default();
        let now = std::time::Instant::now();
        match entry.rpm_window_start {
            Some(t) if now.duration_since(t).as_secs() < 60 => {
                if entry.rpm_count >= limit {
                    return false;
                }
                entry.rpm_count += 1;
                true
            }
            _ => {
                entry.rpm_window_start = Some(now);
                entry.rpm_count = 1;
                true
            }
        }
    }

    pub fn spend_of(&self, key: &str) -> KeySpend {
        self.inner.lock().unwrap().get(key).cloned().unwrap_or_default()
    }

    /// Serializable spend snapshot (RPM windows are intentionally not
    /// persisted: they are rolling 60s counters and reset on load).
    pub fn snapshot(&self) -> HashMap<String, PersistedSpend> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    PersistedSpend {
                        total_spend: v.total_spend,
                        total_requests: v.total_requests,
                        total_tokens: v.total_tokens,
                    },
                )
            })
            .collect()
    }

    pub fn restore(&self, spend: HashMap<String, PersistedSpend>) {
        let mut map = self.inner.lock().unwrap();
        for (k, v) in spend {
            let entry = map.entry(k).or_default();
            entry.total_spend = v.total_spend;
            entry.total_requests = v.total_requests;
            entry.total_tokens = v.total_tokens;
        }
    }

    pub fn global_spend(&self) -> (f64, u64, u64) {
        self.inner
            .lock()
            .unwrap()
            .values()
            .fold((0.0, 0, 0), |(s, r, t), k| (s + k.total_spend, r + k.total_requests, t + k.total_tokens))
    }
}

/// Serializable subset of KeySpend for persistence.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct PersistedSpend {
    pub total_spend: f64,
    pub total_requests: u64,
    pub total_tokens: u64,
}

fn random_hex(n: usize) -> String {
    let mut rng = rand::rng();
    (0..n)
        .map(|_| format!("{:x}", rng.random_range(0..16)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_key_auth() {
        let store = KeyStore::new(Some("sk-master".into()));
        assert!(store.authenticate(Some("sk-master"), "gpt-4o").is_ok());
        assert!(matches!(
            store.authenticate(Some("sk-wrong"), "gpt-4o"),
            Err(KeyError::Unauthorized)
        ));
        assert!(matches!(store.authenticate(None, "gpt-4o"), Err(KeyError::Unauthorized)));
    }

    #[test]
    fn virtual_key_model_allowlist() {
        let store = KeyStore::new(Some("sk-master".into()));
        let vk = store.generate("team-a", Some(1.0), Some(vec!["gpt-4o".into()]), None);
        assert!(store.authenticate(Some(&vk.key), "gpt-4o").is_ok());
        assert!(matches!(
            store.authenticate(Some(&vk.key), "claude-x"),
            Err(KeyError::ModelNotAllowed(_))
        ));
    }

    #[test]
    fn budget_enforced() {
        let store = KeyStore::new(Some("sk-master".into()));
        let vk = store.generate("team-b", Some(0.5), None, None);
        assert!(store.check_budget(Some(&vk.key), 0.25).is_ok());
        assert!(matches!(
            store.check_budget(Some(&vk.key), 0.75),
            Err(KeyError::BudgetExceeded { .. })
        ));
    }

    #[test]
    fn spend_tracking_and_rpm() {
        let tracker = SpendTracker::new();
        tracker.record("sk-1", 0.1, 100);
        tracker.record("sk-1", 0.2, 200);
        let s = tracker.spend_of("sk-1");
        assert!((s.total_spend - 0.3).abs() < 1e-9);
        assert_eq!(s.total_tokens, 300);
        assert!(tracker.check_rpm("sk-1", 2));
        assert!(tracker.check_rpm("sk-1", 2));
        assert!(!tracker.check_rpm("sk-1", 2));
        let (g, r, t) = tracker.global_spend();
        assert!((g - 0.3).abs() < 1e-9);
        assert_eq!(r, 2);
        assert_eq!(t, 300);
    }
}
