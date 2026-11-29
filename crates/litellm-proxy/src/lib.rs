pub mod cache;
pub mod callbacks;
pub mod guardrails;
pub mod keys;
pub mod logs;
pub mod metrics;
pub mod persist;
pub mod routes;
pub mod ui;

pub use keys::{KeyError, KeyPatch, KeyStore, KeySpend, SpendTracker, VirtualKey};
pub use logs::{LogStore, RequestLog};
pub use metrics::MetricsStore;
pub use guardrails::check_banned_words;
pub use routes::{build_app, AppState, SharedState};

use std::sync::Arc;

/// Load the proxy from a config file path, resolving env overrides the same
/// way litellm does (LITELLM_MASTER_KEY, OPENAI_API_KEY, ...).
pub fn load_state_from_file(path: &str) -> Result<Arc<AppState>, litellm_core::LiteLLMError> {
    let raw = std::fs::read_to_string(path)?;
    load_state_from_yaml(&raw)
}

pub fn load_state_from_yaml(raw: &str) -> Result<Arc<AppState>, litellm_core::LiteLLMError> {
    let mut cfg = litellm_router::ProxyConfig::from_yaml_str(raw)
        .map_err(|e| litellm_core::LiteLLMError::Config(e.to_string()))?;
    if cfg.general_settings.master_key.is_none() {
        if let Ok(k) = std::env::var("LITELLM_MASTER_KEY") {
            if !k.is_empty() {
                cfg.general_settings.master_key = Some(k);
            }
        }
    }
    let router = litellm_router::Router::from_config(&cfg);
    let keys = keys::KeyStore::new(cfg.general_settings.master_key.clone());
    let backend = persist::backend_from_config(
        cfg.general_settings.key_store_path.as_deref(),
        cfg.general_settings.database_url.as_deref(),
    )?;
    let cache = cache::Cache::new(
        cfg.litellm_settings.cache,
        cfg.litellm_settings.cache_ttl_seconds,
    );
    let state = Arc::new(AppState {
        router,
        config: cfg,
        keys,
        spend: SpendTracker::new(),
        cache,
        logs: logs::LogStore::new(),
        metrics: metrics::MetricsStore::new(),
        backend,
    });
    persist::load_into(&state)?;
    Ok(state)
}
