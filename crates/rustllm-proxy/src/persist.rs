use crate::keys::PersistedSpend;
use crate::routes::AppState;
use rustllm_core::{LiteLLMError, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Snapshot of the in-memory key + spend state, written on every mutation
/// so restarts do not lose virtual keys or budgets.
#[derive(Debug, Serialize, Deserialize, Default)]
pub struct PersistedState {
    pub version: u32,
    pub keys: Vec<crate::keys::VirtualKey>,
    pub spend: HashMap<String, PersistedSpend>,
}

pub const STATE_VERSION: u32 = 1;

/// Pluggable persistence backend. Two implementations ship:
/// `JsonFileBackend` (`general_settings.key_store_path`) and
/// `SqliteBackend` (`general_settings.database_url` starting with `sqlite:`).
pub trait PersistenceBackend: Send + Sync {
    fn save(&self, snapshot: &PersistedState) -> Result<()>;
    fn load(&self) -> Result<PersistedState>;
    fn describe(&self) -> String;
}

pub struct JsonFileBackend {
    path: std::path::PathBuf,
}

impl JsonFileBackend {
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl PersistenceBackend for JsonFileBackend {
    fn save(&self, snapshot: &PersistedState) -> Result<()> {
        let json = serde_json::to_string_pretty(snapshot)?;
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, json).map_err(LiteLLMError::Io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path).map_err(LiteLLMError::Io)?;
        Ok(())
    }

    fn load(&self) -> Result<PersistedState> {
        if !self.path.exists() {
            return Ok(PersistedState::default());
        }
        let raw = std::fs::read_to_string(&self.path).map_err(LiteLLMError::Io)?;
        let snapshot: PersistedState = serde_json::from_str(&raw).map_err(|e| {
            LiteLLMError::Config(format!(
                "corrupt key store at {}: {e}",
                self.path.display()
            ))
        })?;
        check_version(snapshot.version)?;
        Ok(snapshot)
    }

    fn describe(&self) -> String {
        format!("json:{}", self.path.display())
    }
}

fn check_version(version: u32) -> Result<()> {
    if version > STATE_VERSION {
        return Err(LiteLLMError::Config(format!(
            "key store version {version} newer than supported {STATE_VERSION}"
        )));
    }
    Ok(())
}

/// SQLite-backed key/spend store. Schema versioned via the meta table.
pub struct SqliteBackend {
    conn: Mutex<rusqlite::Connection>,
}

const SQLITE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT);
CREATE TABLE IF NOT EXISTS keys (
    key TEXT PRIMARY KEY,
    body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS spend (
    key TEXT PRIMARY KEY,
    body TEXT NOT NULL
);
";

impl SqliteBackend {
    pub fn open(path: &str) -> Result<Self> {
        let path = path.trim_start_matches("sqlite://").trim_start_matches("sqlite:");
        if path.is_empty() || path == ":memory:" {
            return Err(LiteLLMError::Config(
                "sqlite database_url must point to a file path".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                path,
                std::fs::Permissions::from_mode(0o600),
            );
        }
        let conn = rusqlite::Connection::open(path).map_err(sql_err)?;
        conn.execute_batch(SQLITE_SCHEMA).map_err(sql_err)?;
        conn.execute(
            "INSERT OR IGNORE INTO meta (k, v) VALUES ('schema_version', '1')",
            [],
        )
        .map_err(sql_err)?;
        Self::check_version(&conn)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn check_version(conn: &rusqlite::Connection) -> Result<()> {
        let v: String = conn
            .query_row("SELECT v FROM meta WHERE k = 'schema_version'", [], |r| {
                r.get(0)
            })
            .map_err(sql_err)?;
        let v: u32 = v
            .parse()
            .map_err(|_| LiteLLMError::Config("bad schema_version in sqlite store".into()))?;
        check_version(v)
    }
}

fn sql_err(e: rusqlite::Error) -> LiteLLMError {
    LiteLLMError::Config(format!("sqlite error: {e}"))
}

impl PersistenceBackend for SqliteBackend {
    fn save(&self, snapshot: &PersistedState) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("BEGIN", []).map_err(sql_err)?;
        let result = (|| -> Result<()> {
            conn.execute("DELETE FROM keys", []).map_err(sql_err)?;
            for vk in &snapshot.keys {
                let body = serde_json::to_string(vk)?;
                conn.execute(
                    "INSERT INTO keys (key, body) VALUES (?1, ?2)",
                    rusqlite::params![vk.key, body],
                )
                .map_err(sql_err)?;
            }
            conn.execute("DELETE FROM spend", []).map_err(sql_err)?;
            for (k, v) in &snapshot.spend {
                let body = serde_json::to_string(v)?;
                conn.execute(
                    "INSERT INTO spend (key, body) VALUES (?1, ?2)",
                    rusqlite::params![k, body],
                )
                .map_err(sql_err)?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                conn.execute("COMMIT", []).map_err(sql_err)?;
                Ok(())
            }
            Err(e) => {
                let _ = conn.execute("ROLLBACK", []);
                Err(e)
            }
        }
    }

    fn load(&self) -> Result<PersistedState> {
        let conn = self.conn.lock().unwrap();
        Self::check_version(&conn)?;
        let mut keys: Vec<crate::keys::VirtualKey> = Vec::new();
        {
            let mut stmt = conn.prepare("SELECT body FROM keys").map_err(sql_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sql_err)?;
            for row in rows {
                let body: String = row.map_err(sql_err)?;
                keys.push(
                    serde_json::from_str(&body)
                        .map_err(|e| LiteLLMError::Config(format!("corrupt key row: {e}")))?,
                );
            }
        }
        let mut spend = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT key, body FROM spend").map_err(sql_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(sql_err)?;
            for row in rows {
                let (k, body) = row.map_err(sql_err)?;
                let v: PersistedSpend = serde_json::from_str(&body)
                    .map_err(|e| LiteLLMError::Config(format!("corrupt spend row: {e}")))?;
                spend.insert(k, v);
            }
        }
        Ok(PersistedState {
            version: STATE_VERSION,
            keys,
            spend,
        })
    }

    fn describe(&self) -> String {
        "sqlite".to_string()
    }
}

pub fn save(state: &AppState) -> Result<()> {
    let snapshot = PersistedState {
        version: STATE_VERSION,
        keys: state.keys.all_keys(),
        spend: state.spend.snapshot(),
    };
    match &state.backend {
        Some(b) => b.save(&snapshot),
        None => Ok(()),
    }
}

pub fn load_into(state: &AppState) -> Result<()> {
    let Some(backend) = &state.backend else {
        return Ok(());
    };
    let snapshot = backend.load()?;
    state.keys.restore(snapshot.keys);
    state.spend.restore(snapshot.spend);
    Ok(())
}

/// Persist after every mutation when a backend is configured. Errors are
/// logged, never fatal: losing a snapshot write must not fail the request.
pub fn persist_if_configured(state: &AppState) {
    if state.backend.is_some() {
        if let Err(e) = save(state) {
            tracing::error!("failed to persist key store: {e}");
        }
    }
}

pub fn backend_from_config(
    key_store_path: Option<&str>,
    database_url: Option<&str>,
) -> Result<Option<Arc<dyn PersistenceBackend>>> {
    if let Some(url) = database_url {
        let url = url.trim();
        if url.starts_with("sqlite:") {
            return Ok(Some(Arc::new(SqliteBackend::open(url)?)));
        }
        // Non-sqlite database urls are accepted but ignored (in-memory state).
        tracing::warn!("database_url scheme not supported yet: {url}");
    }
    if let Some(path) = key_store_path {
        return Ok(Some(Arc::new(JsonFileBackend::new(path))));
    }
    Ok(None)
}

#[allow(dead_code)]
fn _unused(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{KeyStore, SpendTracker};
    use crate::routes::AppState;
    use rustllm_router::ProxyConfig;
    use std::sync::Arc;

    fn tmp(name: &str, ext: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("rustllm-persist-{}-{name}.{ext}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn state_with(backend: Option<Arc<dyn PersistenceBackend>>) -> Arc<AppState> {
        Arc::new(AppState {
            cache: crate::cache::Cache::new(false, None),
            router: rustllm_router::Router::from_config(&ProxyConfig::default()),
            config: ProxyConfig::default(),
            keys: KeyStore::new(Some("sk-master".into())),
            spend: SpendTracker::new(),
            logs: crate::logs::LogStore::new(),
            metrics: crate::metrics::MetricsStore::new(),
            backend,
        })
    }

    fn roundtrip(backend: Arc<dyn PersistenceBackend>) {
        let state = state_with(Some(backend));
        let vk = state.keys.generate("team", Some(5.0), Some(vec!["gpt-4o".into()]), Some(30));
        state.spend.record(&vk.key, 1.25, 999);
        save(&state).unwrap();

        let fresh = state_with(None);
        fresh.keys.restore(vec![]);
        let backend2 = state.backend.clone().unwrap();
        let snapshot = backend2.load().unwrap();
        fresh.keys.restore(snapshot.keys);
        fresh.spend.restore(snapshot.spend);
        assert!(fresh.keys.authenticate(Some(&vk.key), "gpt-4o").is_ok());
        assert_eq!(fresh.keys.get(&vk.key).unwrap().max_budget, Some(5.0));
        assert_eq!(fresh.keys.get(&vk.key).unwrap().rpm_limit, Some(30));
        let s = fresh.spend.spend_of(&vk.key);
        assert!((s.total_spend - 1.25).abs() < 1e-9);
        assert_eq!(s.total_tokens, 999);
        assert_eq!(s.total_requests, 1);
    }

    #[test]
    fn json_file_roundtrip() {
        roundtrip(Arc::new(JsonFileBackend::new(tmp("roundtrip", "json"))));
    }

    #[test]
    fn sqlite_roundtrip() {
        let path = tmp("sqlite", "db");
        roundtrip(Arc::new(SqliteBackend::open(&path.display().to_string()).unwrap()));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn sqlite_overwrite_not_duplicate() {
        let path = tmp("sqlite2", "db");
        let backend = SqliteBackend::open(&path.display().to_string()).unwrap();
        let state = state_with(Some(Arc::new(backend)));
        state.keys.generate("a", None, None, None);
        save(&state).unwrap();
        state.keys.generate("b", None, None, None);
        save(&state).unwrap();
        let backend2 = SqliteBackend::open(&path.display().to_string()).unwrap();
        let snap = backend2.load().unwrap();
        assert_eq!(snap.keys.len(), 2, "keys: {:?}", snap.keys.iter().map(|k| k.key_alias.clone()).collect::<Vec<_>>());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn json_load_missing_file_defaults() {
        let b = JsonFileBackend::new(tmp("missing", "json"));
        let snap = b.load().unwrap();
        assert_eq!(snap.version, 0);
        assert!(snap.keys.is_empty());
    }

    #[test]
    fn json_corrupt_file_config_error() {
        let path = tmp("corrupt", "json");
        std::fs::write(&path, "{not json").unwrap();
        let b = JsonFileBackend::new(&path);
        let err = b.load().unwrap_err();
        assert!(matches!(err, LiteLLMError::Config(_)), "got: {err}");
    }

    #[test]
    fn future_version_rejected() {
        let path = tmp("future", "json");
        std::fs::write(&path, r#"{"version":99,"keys":[],"spend":{}}"#).unwrap();
        let err = JsonFileBackend::new(&path).load().unwrap_err();
        assert!(matches!(err, LiteLLMError::Config(_)));
    }

    #[test]
    fn sqlite_rejects_memory_and_empty() {
        assert!(SqliteBackend::open(":memory:").is_err());
        assert!(SqliteBackend::open("sqlite:").is_err());
    }

    #[test]
    fn backend_selection_from_config() {
        let b = backend_from_config(None, None).unwrap();
        assert!(b.is_none());
        let b = backend_from_config(Some("/tmp/x.json"), None).unwrap();
        assert!(b.unwrap().describe().starts_with("json:"));
        let b = backend_from_config(None, Some("postgres://x")).unwrap();
        assert!(b.is_none(), "postgres accepted but ignored");
        let path = tmp("sel", "db");
        let b = backend_from_config(None, Some(&format!("sqlite:{}", path.display())))
            .unwrap()
            .unwrap();
        assert_eq!(b.describe(), "sqlite");
        // sqlite wins over json when both set
        let b = backend_from_config(Some("/tmp/x.json"), Some(&format!("sqlite:{}", path.display())))
            .unwrap()
            .unwrap();
        assert_eq!(b.describe(), "sqlite");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn persist_noop_without_backend() {
        let state = state_with(None);
        persist_if_configured(&state);
        assert!(save(&state).is_ok());
    }
}
