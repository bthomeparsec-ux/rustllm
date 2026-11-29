/// Shared, tuned HTTP client: one connection pool for the whole process.
/// Creating a client per request (the naive pattern) pays TCP + TLS setup
/// on every call and defeats keep-alive pooling.
pub fn shared_client() -> &'static reqwest::Client {
    static CLIENT: once_cell::sync::Lazy<reqwest::Client> = once_cell::sync::Lazy::new(|| {
        reqwest::Client::builder()
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .pool_max_idle_per_host(64)
            .tcp_nodelay(true)
            .build()
            .expect("reqwest client builds")
    });
    &CLIENT
}

pub mod anthropic;
pub mod bedrock;
pub mod cohere;
pub mod eventstream;
pub mod gemini;
pub mod mock;
pub mod openai;
pub mod sigv4;
pub mod sse;
pub mod vertex;

pub use anthropic::AnthropicProvider;
pub use mock::MockProvider;
pub use bedrock::BedrockProvider;
pub use vertex::VertexProvider;
pub use cohere::CohereProvider;
pub use gemini::GeminiProvider;
pub use openai::OpenAiProvider;

pub use rustllm_core::{LiteLLMError, Result};

/// Build a provider adapter from a litellm-style model string.
/// Examples: "gpt-4o", "openai/gpt-4o", "anthropic/claude-3-5-sonnet-latest",
/// "gemini/gemini-2.0-flash", "openai/my-model@https://my.host/v1".
pub fn from_model_string(
    model: &str,
    api_base: Option<&str>,
    api_key: &str,
) -> std::sync::Arc<dyn rustllm_core::ChatProvider> {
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
        "gemini" => {
            std::sync::Arc::new(GeminiProvider::with_base(model_name, base, api_key))
        }
        "vertex" | "vertex_ai" => {
            // api_key here is the OAuth access token; base defaults handled by caller
            std::sync::Arc::new(VertexProvider::with_base(
                model_name, "", "", api_key, base,
            ))
        }
        "cohere" => std::sync::Arc::new(CohereProvider::with_base(model_name, base, api_key)),
        _ => std::sync::Arc::new(OpenAiProvider::new(model_name, base, api_key)),
    }
}

fn default_base(provider: &str) -> String {
    match provider {
        "anthropic" | "claude" => "https://api.anthropic.com/v1".into(),
        "gemini" => "https://generativelanguage.googleapis.com/v1beta".into(),
        "mistral" => "https://api.mistral.ai/v1".into(),
        "deepseek" => "https://api.deepseek.com/v1".into(),
        "groq" => "https://api.groq.com/openai/v1".into(),
        "together" => "https://api.together.xyz/v1".into(),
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

    #[test]
    fn openai_compatible_tags_use_their_default_bases() {
        // These providers are OpenAI-compatible; the tag only selects the
        // default base URL. api_base override still wins.
        assert_eq!(from_model_string("mistral/mistral-large-latest", None, "k").provider(), "openai");
        assert_eq!(from_model_string("deepseek/deepseek-chat", None, "k").provider(), "openai");
        assert_eq!(from_model_string("groq/llama-3.1-8b-instant", None, "k").provider(), "openai");
        let p = from_model_string("mistral/m@http://127.0.0.1:9/v1", None, "k");
        assert_eq!(p.model(), "m");
    }

    #[test]
    fn api_base_override_beats_tag_default() {
        let p = from_model_string("mistral/m", Some("http://127.0.0.1:9/v1"), "k");
        assert_eq!(p.provider(), "openai");
    }
}
