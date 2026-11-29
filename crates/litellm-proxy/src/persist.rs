use crate::keys::PersistedSpend;
use crate::routes::AppState;
use litellm_core::{LiteLLMError, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Snapshot of the in-memory key + spend state, written atomically
/// (tmp file + rename) so restarts do not lose virtual keys or budgets.
#[derive(Debug, Serialize, Deserialize, Default)]
pub struct PersistedState {
    pub version: u32,
    pub keys: Vec<crate::keys::VirtualKey>,
    pub spend: HashMap<String, PersistedSpend>,
}

pub const STATE_VERSION: u32 = 1;

pub fn save(state: &AppState, path: &Path) -> Result<()> {
    let snapshot = PersistedState {
        version: STATE_VERSION,
        keys: state.keys.all_keys(),
        spend: state.spend.snapshot(),
    };
    let json = serde_json::to_string_pretty(&snapshot)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, json).map_err(LiteLLMError::Io)?;
    std::fs::rename(&tmp, path).map_err(LiteLLMError::Io)?;
    Ok(())
}

pub fn load_into(state: &AppState, path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(path).map_err(LiteLLMError::Io)?;
    let snapshot: PersistedState =
        serde_json::from_str(&raw).map_err(|e| LiteLLMError::Config(format!(
            "corrupt key store at {}: {e}",
            path.display()
        )))?;
    if snapshot.version > STATE_VERSION {
        return Err(LiteLLMError::Config(format!(
            "key store version {} newer than supported {}",
            snapshot.version, STATE_VERSION
        )));
    }
    state.keys.restore(snapshot.keys);
    state.spend.restore(snapshot.spend);
    Ok(())
}

/// Persist after every mutation when a path is configured. Errors are logged,
/// never fatal: losing a snapshot write must not fail the request.
pub fn persist_if_configured(state: &AppState) {
    if let Some(path) = &state.persist_path {
        if let Err(e) = save(state, path) {
            tracing::error!("failed to persist key store: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{KeyStore, SpendTracker};
    use crate::routes::AppState;
    use litellm_router::ProxyConfig;
    use std::sync::Arc;

    fn tmp_path(name: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("rustllm-persist-{}-{name}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn state_with(path: Option<std::path::PathBuf>) -> Arc<AppState> {
        Arc::new(AppState {
            router: litellm_router::Router::from_config(&ProxyConfig::default()),
            config: ProxyConfig::default(),
            keys: KeyStore::new(Some("sk-master".into())),
            spend: SpendTracker::new(),
            logs: crate::logs::LogStore::new(),
            metrics: crate::metrics::MetricsStore::new(),
            persist_path: path,
        })
    }

    #[test]
    fn save_then_load_restores_keys_and_spend() {
        let path = tmp_path("roundtrip");
        let state = state_with(Some(path.clone()));
        let vk = state.keys.generate("team", Some(5.0), Some(vec!["gpt-4o".into()]), Some(30));
        state.spend.record(&vk.key, 1.25, 999);
        save(&state, &path).unwrap();

        let fresh = state_with(None);
        load_into(&fresh, &path).unwrap();
        assert!(fresh.keys.authenticate(Some(&vk.key), "gpt-4o").is_ok());
        assert_eq!(fresh.keys.get(&vk.key).unwrap().key_alias, "team");
        assert_eq!(fresh.keys.get(&vk.key).unwrap().max_budget, Some(5.0));
        assert_eq!(fresh.keys.get(&vk.key).unwrap().rpm_limit, Some(30));
        let s = fresh.spend.spend_of(&vk.key);
        assert!((s.total_spend - 1.25).abs() < 1e-9);
        assert_eq!(s.total_tokens, 999);
        assert_eq!(s.total_requests, 1);
    }

    #[test]
    fn load_missing_file_is_ok() {
        let path = tmp_path("missing");
        let state = state_with(None);
        assert!(load_into(&state, &path).is_ok());
    }

    #[test]
    fn corrupt_file_returns_config_error() {
        let path = tmp_path("corrupt");
        std::fs::write(&path, "{not json").unwrap();
        let state = state_with(None);
        let err = load_into(&state, &path).unwrap_err();
        assert!(matches!(err, LiteLLMError::Config(_)), "got: {err}");
    }

    #[test]
    fn future_version_rejected() {
        let path = tmp_path("future");
        std::fs::write(&path, r#"{"version":99,"keys":[],"spend":{}}"#).unwrap();
        let state = state_with(None);
        let err = load_into(&state, &path).unwrap_err();
        assert!(matches!(err, LiteLLMError::Config(_)), "got: {err}");
    }

    #[test]
    fn persist_if_configured_noop_without_path() {
        let state = state_with(None);
        persist_if_configured(&state);
    }

    #[test]
    fn save_is_atomic_rename_no_tmp_left() {
        let path = tmp_path("atomic");
        let state = state_with(Some(path.clone()));
        state.keys.generate("t", None, None, None);
        save(&state, &path).unwrap();
        assert!(path.exists());
        assert!(!path.with_extension("tmp").exists());
        // overwrite works
        state.keys.generate("t2", None, None, None);
        save(&state, &path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("t2"));
    }
}
