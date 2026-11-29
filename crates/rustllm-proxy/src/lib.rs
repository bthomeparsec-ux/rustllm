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

/// Load the proxy from a config file path, resolving env overrides
/// (RUSTLLM_MASTER_KEY or LITELLM_MASTER_KEY, OPENAI_API_KEY, ...).
pub fn load_state_from_file(path: &str) -> Result<Arc<AppState>, rustllm_core::LiteLLMError> {
    let raw = std::fs::read_to_string(path)?;
    load_state_from_yaml(&raw)
}

pub fn load_state_from_yaml(raw: &str) -> Result<Arc<AppState>, rustllm_core::LiteLLMError> {
    let mut cfg = rustllm_router::ProxyConfig::from_yaml_str(raw)
        .map_err(|e| rustllm_core::LiteLLMError::Config(e.to_string()))?;
    if cfg.general_settings.master_key.is_none() {
        let k = std::env::var("RUSTLLM_MASTER_KEY")
            .or_else(|_| std::env::var("LITELLM_MASTER_KEY"))
            .unwrap_or_default();
        if !k.is_empty() {
            cfg.general_settings.master_key = Some(k);
        }
    }
    let router = rustllm_router::Router::from_config(&cfg);
    let keys = keys::KeyStore::new(cfg.general_settings.master_key.clone());
    let backend = persist::backend_from_config(
        cfg.general_settings.key_store_path.as_deref(),
        cfg.general_settings.database_url.as_deref(),
    )?;
    let cache = cache::Cache::new(
        cfg.rustllm_settings.cache,
        cfg.rustllm_settings.cache_ttl_seconds,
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
