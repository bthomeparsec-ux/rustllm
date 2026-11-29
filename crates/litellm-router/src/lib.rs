pub mod config;
pub mod router;

pub use config::{LitellmParams, LitellmSettings, ModelDeploymentConfig, ProxyConfig, RouterSettings};
pub use router::{Router, RoutingStrategy};

use std::collections::HashMap;
use std::sync::Arc;

/// Build a provider adapter from a litellm_params entry, honoring provider
/// specific extras (Azure deployment name / api version, weights are
/// consumed by the Router itself).
pub fn construct_provider(
    model: &str,
    api_base: Option<&str>,
    api_key: &str,
    extra: &HashMap<String, serde_json::Value>,
) -> Arc<dyn litellm_core::ChatProvider> {
    let (tag, _rest) = match model.split_once('/') {
        Some((p, r)) => (p, r),
        None => ("openai", model),
    };
    if tag == "azure" {
        let deployment = extra
            .get("azure_deployment_name")
            .and_then(|v| v.as_str())
            .unwrap_or(model.rsplit('/').next().unwrap_or(model));
        let version = extra
            .get("api_version")
            .and_then(|v| v.as_str())
            .unwrap_or("2024-02-01");
        let base = api_base
            .map(|b| b.to_string())
            .or_else(|| extra.get("api_base").and_then(|v| v.as_str()).map(|b| b.to_string()))
            .unwrap_or_default();
        let model_name = model.rsplit('/').next().unwrap_or(model);
        return Arc::new(litellm_providers::OpenAiProvider::azure(
            model_name, base, api_key, deployment, version,
        ));
    }
    litellm_providers::from_model_string(model, api_base, api_key)
}

#[cfg(test)]
mod provider_construction_tests {
    use super::*;
    use std::collections::HashMap;

    fn extra(pairs: &[(&str, serde_json::Value)]) -> HashMap<String, serde_json::Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn azure_uses_deployment_and_version_extras() {
        let p = construct_provider(
            "azure/gpt-4o",
            Some("https://myres.openai.azure.com"),
            "key",
            &extra(&[
                ("azure_deployment_name", serde_json::json!("my-deploy")),
                ("api_version", serde_json::json!("2024-06-01")),
            ]),
        );
        assert_eq!(p.provider(), "azure");
        assert_eq!(p.model(), "gpt-4o");
    }

    #[test]
    fn azure_defaults_deployment_to_model_name() {
        let p = construct_provider(
            "azure/gpt-4o",
            None,
            "key",
            &extra(&[("api_base", serde_json::json!("https://r.openai.azure.com"))]),
        );
        assert_eq!(p.provider(), "azure");
    }

    #[test]
    fn non_azure_tags_go_through_factory() {
        let p = construct_provider("mistral/mistral-large", None, "key", &HashMap::new());
        assert_eq!(p.provider(), "openai");
        let p = construct_provider("anthropic/claude-sonnet-4-5", None, "key", &HashMap::new());
        assert_eq!(p.provider(), "anthropic");
        let p = construct_provider("gemini/gemini-2.0-flash", None, "key", &HashMap::new());
        assert_eq!(p.provider(), "gemini");
    }
}
