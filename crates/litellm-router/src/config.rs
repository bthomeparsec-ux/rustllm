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
