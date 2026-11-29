pub mod anthropic;
pub mod gemini;
pub mod openai;
pub mod sse;

pub use anthropic::AnthropicProvider;
pub use gemini::GeminiProvider;
pub use openai::OpenAiProvider;

pub use litellm_core::{LiteLLMError, Result};

/// Build a provider adapter from a litellm-style model string.
/// Examples: "gpt-4o", "openai/gpt-4o", "anthropic/claude-3-5-sonnet-latest",
/// "gemini/gemini-2.0-flash", "openai/my-model@https://my.host/v1".
pub fn from_model_string(
    model: &str,
    api_base: Option<&str>,
    api_key: &str,
) -> std::sync::Arc<dyn litellm_core::ChatProvider> {
    let (provider_tag, rest) = match model.split_once('/') {
        Some((p, r)) => (p, r),
        None => ("openai", model),
    };
    let (model_name, embedded_base) = match rest.split_once('@') {
        Some((m, b)) => (m, Some(b.to_string())),
        None => (rest, None),
    };
    let base = api_base
        .map(|b| b.to_string())
        .or(embedded_base)
        .unwrap_or_else(|| default_base(provider_tag));
    match provider_tag {
        "anthropic" | "claude" => std::sync::Arc::new(AnthropicProvider::with_base(
            model_name,
            base,
            api_key,
        )),
        "gemini" | "vertex_ai" => {
            std::sync::Arc::new(GeminiProvider::with_base(model_name, base, api_key))
        }
        _ => std::sync::Arc::new(OpenAiProvider::new(model_name, base, api_key)),
    }
}

fn default_base(provider: &str) -> String {
    match provider {
        "anthropic" | "claude" => "https://api.anthropic.com/v1".into(),
        "gemini" => "https://generativelanguage.googleapis.com/v1beta".into(),
        _ => match std::env::var("OPENAI_BASE_URL") {
            Ok(b) if !b.is_empty() => b,
            _ => "https://api.openai.com/v1".into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_string_parsing() {
        let p = from_model_string("anthropic/claude-3-5-sonnet-latest", None, "k");
        assert_eq!(p.provider(), "anthropic");
        let p = from_model_string("gpt-4o", None, "k");
        assert_eq!(p.provider(), "openai");
        let p = from_model_string("openai/foo@http://localhost:8000/v1", None, "k");
        assert_eq!(p.provider(), "openai");
    }
}
