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
