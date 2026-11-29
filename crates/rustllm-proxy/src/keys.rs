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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    pub max_budget: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_duration: Option<String>,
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
    /// Shared team budgets (litellm team max_budget): spend of every key in
    /// a team counts against one ceiling.
    team_budgets: Mutex<HashMap<String, f64>>,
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
    #[error("max parallel requests exceeded: {0}")]
    ParallelLimit(u32),
}

impl KeyStore {
    pub fn new(master_key: Option<String>) -> Self {
        Self {
            master_key,
            keys: Mutex::new(HashMap::new()),
            team_budgets: Mutex::new(HashMap::new()),
        }
    }

    pub fn master_key(&self) -> Option<&String> {
        self.master_key.as_ref()
    }

    pub fn is_master(&self, key: &str) -> bool {
        self.master_key
            .as_deref()
            .map(|mk| constant_time_eq(mk.as_bytes(), key.as_bytes()))
            .unwrap_or(false)
    }

    pub fn generate(
        &self,
        key_alias: impl Into<String>,
        max_budget: Option<f64>,
        models: Option<Vec<String>>,
        rpm_limit: Option<u32>,
    ) -> VirtualKey {
        self.generate_full(key_alias, max_budget, models, rpm_limit, None)
    }

    pub fn generate_full(
        &self,
        key_alias: impl Into<String>,
        max_budget: Option<f64>,
        models: Option<Vec<String>>,
        rpm_limit: Option<u32>,
        team_id: Option<String>,
    ) -> VirtualKey {
        self.generate_extended(key_alias, max_budget, None, models, rpm_limit, team_id, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn generate_extended(
        &self,
        key_alias: impl Into<String>,
        max_budget: Option<f64>,
        budget_duration: Option<String>,
        models: Option<Vec<String>>,
        rpm_limit: Option<u32>,
        team_id: Option<String>,
        expires_at: Option<u64>,
    ) -> VirtualKey {
        let key = format!("sk-{}", random_hex(24));
        let vk = VirtualKey {
            key: key.clone(),
            key_alias: key_alias.into(),
            team_id,
            max_budget,
            budget_duration,
            max_parallel_requests: None,
            rpm_limit,
            models,
            blocked: false,
            expires_at,
        };
        self.keys.lock().unwrap().insert(key, vk.clone());
        vk
    }

    /// Validate a bearer token without model scoping (for model-listing and
    /// metrics endpoints). Master keys and unscoped virtual keys pass.
    pub fn authenticate_any(&self, key: &str) -> Result<(), KeyError> {
        if self.is_master(key) {
            return Ok(());
        }
        let vk = self.get(key).ok_or(KeyError::Unauthorized)?;
        if vk.blocked {
            return Err(KeyError::Blocked);
        }
        if let Some(exp) = vk.expires_at {
            if rustllm_core::now_secs() > exp {
                return Err(KeyError::Expired);
            }
        }
        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<VirtualKey> {
        self.keys.lock().unwrap().get(key).cloned()
    }

    /// Parse a litellm budget_duration like "1d", "12h", "30m", "45s"
    /// into seconds.
    pub fn parse_budget_duration(s: &str) -> Option<u64> {
        let s = s.trim();
        let (n, unit) = s.split_at(s.len().saturating_sub(1));
        let n: u64 = n.parse().ok()?;
        match unit {
            "d" => Some(n * 86_400),
            "h" => Some(n * 3_600),
            "m" => Some(n * 60),
            "s" => Some(n),
            _ => None,
        }
    }

    /// Patch selected fields of a virtual key. Returns the updated key or
    /// None when the key does not exist.
    pub fn update(&self, key: &str, patch: &KeyPatch) -> Option<VirtualKey> {
        let mut map = self.keys.lock().unwrap();
        let vk = map.get_mut(key)?;
        if let Some(v) = patch.team_id.as_ref() {
            vk.team_id = v.clone();
        }
        if let Some(v) = patch.max_budget.as_ref() {
            vk.max_budget = *v;
        }
        if let Some(v) = patch.budget_duration.as_ref() {
            vk.budget_duration = Some(v.clone());
        }
        if let Some(v) = patch.models.as_ref() {
            vk.models = v.clone();
        }
        if let Some(v) = patch.rpm_limit {
            vk.rpm_limit = Some(v);
        }
        if let Some(v) = patch.max_parallel_requests {
            vk.max_parallel_requests = Some(v);
        }
        if let Some(v) = patch.expires_at {
            vk.expires_at = Some(v);
        }
        if let Some(v) = patch.blocked {
            vk.blocked = v;
        }
        Some(vk.clone())
    }

    pub fn block(&self, key: &str) {
        if let Some(vk) = self.keys.lock().unwrap().get_mut(key) {
            vk.blocked = true;
        }
    }

    pub fn all_keys(&self) -> Vec<VirtualKey> {
        self.keys.lock().unwrap().values().cloned().collect()
    }

    /// Keys belonging to a team (team_id match).
    pub fn set_team_budget(&self, team_id: &str, max_budget: f64) {
        self.team_budgets
            .lock()
            .unwrap()
            .insert(team_id.to_string(), max_budget);
    }

    pub fn team_budget(&self, team_id: &str) -> Option<f64> {
        self.team_budgets.lock().unwrap().get(team_id).copied()
    }

    pub fn keys_for_team(&self, team_id: &str) -> Vec<VirtualKey> {
        self.keys
            .lock()
            .unwrap()
            .values()
            .filter(|vk| vk.team_id.as_deref() == Some(team_id))
            .cloned()
            .collect()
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
            if rustllm_core::now_secs() > exp {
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

/// Partial update for a virtual key (admin /key/update).
#[derive(Debug, Default, Clone)]
pub struct KeyPatch {
    pub team_id: Option<Option<String>>,
    pub max_budget: Option<Option<f64>>,
    pub budget_duration: Option<String>,
    pub models: Option<Option<Vec<String>>>,
    pub rpm_limit: Option<u32>,
    pub max_parallel_requests: Option<u32>,
    pub expires_at: Option<u64>,
    pub blocked: Option<bool>,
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
    pub in_flight: u32,
    pub budget_window_start: Option<std::time::Instant>,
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

    /// Reserve a slot for an in-flight request. Fails when the key already
    /// holds `limit` concurrent requests.
    pub fn begin_parallel(&self, key: &str, limit: u32) -> Result<(), KeyError> {
        let mut map = self.inner.lock().unwrap();
        let entry = map.entry(key.to_string()).or_default();
        if entry.in_flight >= limit {
            return Err(KeyError::ParallelLimit(limit));
        }
        entry.in_flight += 1;
        Ok(())
    }

    pub fn finish_parallel(&self, key: &str) {
        if let Some(e) = self.inner.lock().unwrap().get_mut(key) {
            e.in_flight = e.in_flight.saturating_sub(1);
        }
    }

    pub fn in_flight(&self, key: &str) -> u32 {
        self.inner.lock().unwrap().get(key).map(|e| e.in_flight).unwrap_or(0)
    }

    /// Reset the key's spend window when its budget_duration elapsed
    /// (litellm's budget_duration feature: spend resets each window).
    pub fn reset_budget_window_if_due(&self, key: &str, duration_secs: u64) {
        let mut map = self.inner.lock().unwrap();
        let entry = map.entry(key.to_string()).or_default();
        let now = std::time::Instant::now();
        match entry.budget_window_start {
            Some(t) if now.duration_since(t).as_secs() < duration_secs => {}
            _ => {
                entry.budget_window_start = Some(now);
                entry.total_spend = 0.0;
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

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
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

#[cfg(test)]
mod update_and_parallel_tests {
    use super::*;

    #[test]
    fn update_patches_only_provided_fields() {
        let store = KeyStore::new(Some("sk-master".into()));
        let vk = store.generate("alias", Some(1.0), Some(vec!["m1".into()]), Some(5));
        let patched = store
            .update(&vk.key, &KeyPatch { max_budget: Some(Some(9.0)), ..Default::default() })
            .unwrap();
        assert_eq!(patched.max_budget, Some(9.0));
        assert_eq!(patched.models, Some(vec!["m1".into()]));
        assert_eq!(patched.rpm_limit, Some(5));
        let patched = store
            .update(&vk.key, &KeyPatch { models: Some(None), ..Default::default() })
            .unwrap();
        assert_eq!(patched.models, None);
        assert_eq!(patched.max_budget, Some(9.0));
        // untouched fields survive across patches
        let vk_now = store.get(&vk.key).unwrap();
        assert_eq!(vk_now.key_alias, "alias");
    }

    #[test]
    fn update_unknown_key_returns_none() {
        let store = KeyStore::new(Some("sk-master".into()));
        assert!(store.update("sk-nope", &KeyPatch::default()).is_none());
    }

    #[test]
    fn update_block_unblock() {
        let store = KeyStore::new(Some("sk-master".into()));
        let vk = store.generate("b", None, None, None);
        store.update(&vk.key, &KeyPatch { blocked: Some(true), ..Default::default() });
        assert!(matches!(
            store.authenticate(Some(&vk.key), "m"),
            Err(KeyError::Blocked)
        ));
        store.update(&vk.key, &KeyPatch { blocked: Some(false), ..Default::default() });
        assert!(store.authenticate(Some(&vk.key), "m").is_ok());
    }

    #[test]
    fn parallel_slots_enforced_and_released() {
        let t = SpendTracker::new();
        assert!(t.begin_parallel("k", 1).is_ok());
        assert!(matches!(t.begin_parallel("k", 1), Err(KeyError::ParallelLimit(1))));
        t.finish_parallel("k");
        assert!(t.begin_parallel("k", 1).is_ok());
        t.finish_parallel("k");
        t.finish_parallel("k"); // saturating, no underflow
        assert_eq!(t.in_flight("k"), 0);
    }

    #[test]
    fn expired_key_detected() {
        let store = KeyStore::new(Some("sk-master".into()));
        let vk = store.generate("e", None, None, None);
        store.update(&vk.key, &KeyPatch { expires_at: Some(1), ..Default::default() });
        assert!(matches!(
            store.authenticate(Some(&vk.key), "m"),
            Err(KeyError::Expired)
        ));
        let future = rustllm_core::now_secs() + 3600;
        store.update(&vk.key, &KeyPatch { expires_at: Some(future), ..Default::default() });
        assert!(store.authenticate(Some(&vk.key), "m").is_ok());
    }
}

#[cfg(test)]
mod edge_case_tests {
    use super::*;

    #[test]
    fn empty_and_malformed_keys_rejected() {
        let store = KeyStore::new(Some("sk-master".into()));
        assert!(matches!(store.authenticate(Some(""), "m"), Err(KeyError::Unauthorized)));
        assert!(matches!(store.authenticate(None, "m"), Err(KeyError::Unauthorized)));
    }

    #[test]
    fn generated_keys_are_unique_and_prefixed() {
        let store = KeyStore::new(None);
        let mut seen = std::collections::HashSet::new();
        for _ in 0..100 {
            let vk = store.generate("a", None, None, None);
            assert!(vk.key.starts_with("sk-"));
            assert!(vk.key.len() > 10);
            assert!(seen.insert(vk.key), "keys must not repeat");
        }
    }

    #[test]
    fn master_key_always_allowed_regardless_of_model() {
        let store = KeyStore::new(Some("sk-master".into()));
        for m in ["gpt-4o", "claude-x", "random"] {
            assert!(store.authenticate(Some("sk-master"), m).is_ok());
        }
    }

    #[test]
    fn empty_models_list_means_all_models() {
        let store = KeyStore::new(Some("sk-master".into()));
        let vk = store.generate("t", None, Some(vec![]), None);
        assert!(store.authenticate(Some(&vk.key), "anything").is_ok());
    }

    #[test]
    fn model_scoping_uses_prefix_match() {
        let store = KeyStore::new(Some("sk-master".into()));
        let vk = store.generate("t", None, Some(vec!["gpt".into()]), None);
        assert!(store.authenticate(Some(&vk.key), "gpt-4o").is_ok());
        assert!(store.authenticate(Some(&vk.key), "gpt").is_ok());
        assert!(matches!(
            store.authenticate(Some(&vk.key), "claude-x"),
            Err(KeyError::ModelNotAllowed(_))
        ));
    }

    #[test]
    fn budget_check_ignores_master() {
        let store = KeyStore::new(Some("sk-master".into()));
        assert!(store.check_budget(Some("sk-master"), 1e12).is_ok());
    }

    #[test]
    fn budget_check_unknown_key_passes() {
        let store = KeyStore::new(Some("sk-master".into()));
        assert!(store.check_budget(Some("sk-unknown"), 100.0).is_ok());
    }

    #[test]
    fn spend_key_isolation() {
        let t = SpendTracker::new();
        t.record("a", 1.0, 10);
        t.record("b", 2.0, 20);
        assert_eq!(t.spend_of("a").total_tokens, 10);
        assert_eq!(t.spend_of("b").total_tokens, 20);
        assert_eq!(t.spend_of("c").total_tokens, 0);
        let (g, r, tok) = t.global_spend();
        assert!((g - 3.0).abs() < 1e-9);
        assert_eq!(r, 2);
        assert_eq!(tok, 30);
    }

    #[test]
    fn block_unknown_key_is_noop() {
        let store = KeyStore::new(None);
        store.block("sk-never-existed"); // must not panic
        assert!(store.all_keys().is_empty());
    }

    #[test]
    fn snapshot_restore_is_additive_not_replacing() {
        let store = KeyStore::new(None);
        store.generate("first", None, None, None);
        let t = SpendTracker::new();
        t.record("k1", 1.0, 5);
        store.restore(vec![VirtualKey {
            budget_duration: None,
            key: "sk-second".into(),
            key_alias: "second".into(),
            team_id: None,
            max_budget: None,
            max_parallel_requests: None,
            rpm_limit: None,
            models: None,
            blocked: false,
            expires_at: None,
        }]);
        assert!(store.get("sk-second").is_some());
        // original key still present (restore adds, not replaces)
        assert!(store.all_keys().iter().any(|vk| vk.key_alias == "first"));
    }
}
