use serde::Deserialize;
use std::collections::HashMap;

/// Mirrors the litellm proxy config.yaml subset that this router supports.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProxyConfig {
    #[serde(default)]
    pub model_list: Vec<ModelDeploymentConfig>,
    #[serde(default)]
    pub litellm_settings: LitellmSettings,
    #[serde(default)]
    pub router_settings: RouterSettings,
    #[serde(default)]
    pub general_settings: GeneralSettings,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelDeploymentConfig {
    pub model_name: String,
    pub litellm_params: LitellmParams,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LitellmParams {
    pub model: String,
    #[serde(default)]
    pub api_base: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Environment variable name holding the key, resolved at load time.
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default, alias = "max_tokens")]
    pub max_model_tokens: Option<u64>,
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

impl LitellmParams {
    pub fn resolve_key(&self) -> String {
        if let Some(k) = &self.api_key {
            return k.clone();
        }
        if let Some(env) = &self.api_key_env {
            return std::env::var(env).unwrap_or_default();
        }
        // Common env fallbacks, same order litellm uses.
        for env in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY", "AZURE_API_KEY"] {
            if let Ok(v) = std::env::var(env) {
                if !v.is_empty() {
                    return v;
                }
            }
        }
        String::new()
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct LitellmSettings {
    #[serde(default)]
    pub drop_params: bool,
    #[serde(default)]
    pub num_retries: Option<u32>,
    #[serde(default)]
    pub request_timeout_ms: Option<u64>,
    /// Guardrail: requests whose message text contains any of these
    /// substrings (case-insensitive) are rejected with 400.
    #[serde(default)]
    pub banned_words: Vec<String>,
    /// Response cache for identical non-streaming chat requests.
    #[serde(default)]
    pub cache: bool,
    #[serde(default)]
    pub cache_ttl_seconds: Option<u64>,
    /// Callback webhook URLs; each completed request is POSTed to every
    /// URL (fire-and-forget).
    #[serde(default)]
    pub callbacks: Vec<String>,
    /// Global spend ceiling across all keys (USD).
    #[serde(default)]
    pub global_max_budget: Option<f64>,
    /// Global requests-per-minute ceiling across all keys.
    #[serde(default)]
    pub global_max_requests_per_minute: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct RouterSettings {
    #[serde(default)]
    pub fallbacks: Vec<HashMap<String, Vec<String>>>,
    #[serde(default)]
    pub routing_strategy: Option<String>,
    #[serde(default)]
    pub allowed_fails: Option<u32>,
    #[serde(default)]
    pub cooldown_time_seconds: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GeneralSettings {
    #[serde(default)]
    pub master_key: Option<String>,
    #[serde(default)]
    pub database_url: Option<String>,
    /// Path to a JSON file where virtual keys + spend persist across restarts.
    #[serde(default)]
    pub key_store_path: Option<String>,
}

impl ProxyConfig {
    pub fn from_yaml_str(s: &str) -> Result<Self, serde_yaml::Error> {
        serde_yaml::from_str(s)
    }

    /// Fallback model lists per model_name, e.g. {"gpt-4o": ["claude-3-5"]}.
    pub fn fallback_map(&self) -> HashMap<String, Vec<String>> {
        let mut out = HashMap::new();
        for entry in &self.router_settings.fallbacks {
            for (k, v) in entry {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sample_config() {
        let cfg = ProxyConfig::from_yaml_str(
            r#"
model_list:
  - model_name: gpt-4o
    litellm_params:
      model: openai/gpt-4o
      api_key_env: OPENAI_API_KEY
router_settings:
  fallbacks:
    - gpt-4o: [anthropic/claude-3-5-sonnet-latest]
general_settings:
  master_key: sk-master
"#,
        )
        .unwrap();
        assert_eq!(cfg.model_list.len(), 1);
        assert_eq!(cfg.general_settings.master_key.as_deref(), Some("sk-master"));
        let fb = cfg.fallback_map();
        assert_eq!(fb.get("gpt-4o").unwrap().len(), 1);
    }
}

#[cfg(test)]
mod edge_case_tests {
    use super::*;

    #[test]
    fn empty_config_is_default() {
        let cfg = ProxyConfig::from_yaml_str("").unwrap();
        assert!(cfg.model_list.is_empty());
        assert_eq!(cfg.fallback_map(), HashMap::new());
        assert!(cfg.general_settings.master_key.is_none());
    }

    #[test]
    fn unknown_fields_ignored() {
        let cfg = ProxyConfig::from_yaml_str(
            "totally_unknown_section: {a: 1}\nmodel_list: []\n",
        )
        .unwrap();
        assert!(cfg.model_list.is_empty());
    }

    #[test]
    fn malformed_yaml_errors() {
        assert!(ProxyConfig::from_yaml_str("model_list: [broken").is_err());
        assert!(ProxyConfig::from_yaml_str(":\n- a: [").is_err());
    }

    #[test]
    fn missing_litellm_model_field_errors() {
        let r = ProxyConfig::from_yaml_str(
            "model_list:\n  - model_name: m\n    litellm_params:\n      api_key: k\n",
        );
        assert!(r.is_err(), "model is required");
    }

    #[test]
    fn key_resolution_priority() {
        let mk = |api_key: Option<&str>, env: Option<&str>| LitellmParams {
            model: "m".into(),
            api_base: None,
            api_key: api_key.map(|s| s.to_string()),
            api_key_env: env.map(|s| s.to_string()),
            max_model_tokens: None,
            extra: HashMap::new(),
        };
        // inline api_key beats api_key_env (env unset -> fallback chain empty
        // here because none of the well-known vars are guaranteed)
        let p = mk(Some("inline"), Some("NO_SUCH_ENV_VAR_XYZ"));
        assert_eq!(p.resolve_key(), "inline");
        // empty inline falls through to env chain
        let p = mk(None, Some("NO_SUCH_ENV_VAR_XYZ"));
        assert_eq!(p.resolve_key(), std::env::var("ANTHROPIC_API_KEY").unwrap_or_default());
    }

    #[test]
    fn fallback_map_multi_models() {
        let cfg = ProxyConfig::from_yaml_str(
            r#"
router_settings:
  fallbacks:
    - a: [b]
    - b: [c, d]
    - c: [a]
"#,
        )
        .unwrap();
        let fb = cfg.fallback_map();
        assert_eq!(fb.get("a").unwrap(), &vec!["b".to_string()]);
        assert_eq!(fb.get("b").unwrap(), &vec!["c".to_string(), "d".to_string()]);
        assert_eq!(fb.get("c").unwrap(), &vec!["a".to_string()]);
        assert!(fb.get("d").is_none());
    }

    #[test]
    fn banned_words_parse() {
        let cfg = ProxyConfig::from_yaml_str(
            "litellm_settings:\n  banned_words: [alpha, \"beta gamma\"]\n",
        )
        .unwrap();
        assert_eq!(cfg.litellm_settings.banned_words, vec!["alpha".to_string(), "beta gamma".to_string()]);
        let cfg = ProxyConfig::from_yaml_str("litellm_settings: {}\n").unwrap();
        assert!(cfg.litellm_settings.banned_words.is_empty());
    }

    #[test]
    fn extras_captured_in_litellm_params() {
        let cfg = ProxyConfig::from_yaml_str(
            r#"
model_list:
  - model_name: m
    litellm_params:
      model: azure/gpt-4o
      azure_deployment_name: dep1
      api_version: "2024-06-01"
      weight: 5
"#,
        )
        .unwrap();
        let lp = &cfg.model_list[0].litellm_params;
        assert_eq!(lp.extra.get("azure_deployment_name").unwrap(), "dep1");
        assert_eq!(lp.extra.get("api_version").unwrap(), "2024-06-01");
        assert_eq!(lp.extra.get("weight").unwrap(), &serde_json::json!(5));
    }
}
