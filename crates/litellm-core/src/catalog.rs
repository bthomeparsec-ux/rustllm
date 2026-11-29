use once_cell::sync::Lazy;
use serde::Deserialize;
use std::collections::HashMap;

/// Subset of litellm's model_prices_and_context_window.json that the router
/// and budget tracking need. The full file (5MB) is embedded and parsed once.
pub static MODEL_PRICING: Lazy<HashMap<String, ModelPricing>> = Lazy::new(|| {
    let raw = include_str!("../../../config/model_prices_and_context_window.json");
    let map: HashMap<String, serde_json::Value> =
        serde_json::from_str(raw).unwrap_or_default();
    let mut out = HashMap::new();
    for (k, v) in map {
        if k == "initial_model_cost" || !v.is_object() {
            continue;
        }
        if let Ok(p) = serde_json::from_value::<ModelPricing>(v) {
            out.insert(k, p);
        }
    }
    out
});

#[derive(Debug, Clone, Deserialize)]
pub struct ModelPricing {
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub max_input_tokens: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub input_cost_per_token: Option<f64>,
    #[serde(default)]
    pub output_cost_per_token: Option<f64>,
    #[serde(default)]
    pub litellm_provider: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub supports_function_calling: Option<bool>,
    #[serde(default)]
    pub supports_vision: Option<bool>,
}

impl ModelPricing {
    pub fn lookup(model: &str) -> Option<&'static ModelPricing> {
        let norm = normalize_model(model);
        MODEL_PRICING.get(norm).or_else(|| {
            MODEL_PRICING
                .keys()
                .find(|k| k.contains(norm))
                .map(|k| &MODEL_PRICING[k])
        })
    }
}

pub fn normalize_model(model: &str) -> &str {
    let model = model
        .trim()
        .trim_start_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(model);
    model
        .strip_prefix("anthropic.")
        .or_else(|| model.strip_prefix("openai."))
        .or_else(|| model.strip_prefix("gemini."))
        .or_else(|| model.strip_prefix("meta."))
        .or_else(|| model.strip_prefix("mistral."))
        .unwrap_or(model)
}

pub fn cost(model: &str, prompt_tokens: u64, completion_tokens: u64) -> f64 {
    match ModelPricing::lookup(model) {
        Some(p) => {
            let c_in = p.input_cost_per_token.unwrap_or(0.0);
            let c_out = p.output_cost_per_token.unwrap_or(0.0);
            prompt_tokens as f64 * c_in + completion_tokens as f64 * c_out
        }
        None => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_common_models() {
        let gpt = ModelPricing::lookup("gpt-4o").expect("gpt-4o in catalog");
        assert!(gpt.input_cost_per_token.unwrap_or(0.0) > 0.0);
        let claude = ModelPricing::lookup("anthropic/claude-sonnet-4-5")
            .expect("claude in catalog");
        assert!(claude.output_cost_per_token.unwrap_or(0.0) > 0.0);
    }

    #[test]
    fn cost_is_nonzero_for_known_model() {
        assert!(cost("gpt-4o", 1000, 1000) > 0.0);
    }
}

#[cfg(test)]
mod normalization_tests {
    use super::*;

    #[test]
    fn strips_provider_prefixes() {
        assert_eq!(normalize_model("anthropic/claude-sonnet-4-5"), "claude-sonnet-4-5");
        assert_eq!(normalize_model("openai/gpt-4o"), "gpt-4o");
        assert_eq!(normalize_model("gemini/gemini-2.0-flash"), "gemini-2.0-flash");
        assert_eq!(normalize_model("bedrock/anthropic.claude-3:0"), "claude-3:0");
        assert_eq!(normalize_model("gpt-4o"), "gpt-4o");
        assert_eq!(normalize_model("/leading-slash"), "leading-slash");
        assert_eq!(normalize_model(" trailing "), "trailing");
    }

    #[test]
    fn dotted_prefixes_stripped() {
        assert_eq!(normalize_model("anthropic.claude-sonnet-4-5"), "claude-sonnet-4-5");
        assert_eq!(normalize_model("openai.gpt-4o"), "gpt-4o");
        // bedrock-style ids keep the vendor prefix intact after slash strip
        assert_eq!(normalize_model("anthropic.claude-3-sonnet"), "claude-3-sonnet");
    }

    #[test]
    fn nested_slashes_use_last_segment() {
        assert_eq!(normalize_model("openai/foo/bar"), "bar");
    }

    #[test]
    fn lookup_falls_back_to_contains_match() {
        // exact miss, but a catalog key contains the normalized name
        assert!(ModelPricing::lookup("claude-sonnet-4-5-20250929").is_some());
    }

    #[test]
    fn unknown_model_costs_zero() {
        assert_eq!(cost("definitely-not-a-real-model-xyz", 1000, 1000), 0.0);
    }

    #[test]
    fn cost_matches_catalog_rates() {
        // gpt-4o: 2.5e-6 in / 1e-5 out
        let c = cost("gpt-4o", 1000, 1000);
        assert!((c - 0.0125).abs() < 1e-6, "cost {c}");
    }
}
