use thiserror::Error;

#[derive(Debug, Error)]
pub enum LiteLLMError {
    #[error("authentication error: {0}")]
    AuthError(String),
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("rate limit hit: {0}")]
    RateLimit(String),
    #[error("upstream error ({status}): {body}")]
    Upstream { status: u16, body: String },
    #[error("timeout after {0}ms")]
    Timeout(u64),
    #[error("budget exceeded: spent {spent} > budget {budget}")]
    BudgetExceeded { spent: f64, budget: f64 },
    #[error("no available deployment for model {0}")]
    NoDeployment(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, LiteLLMError>;

impl LiteLLMError {
    pub fn http_status(&self) -> u16 {
        match self {
            LiteLLMError::AuthError(_) | LiteLLMError::BudgetExceeded { .. } => 401,
            LiteLLMError::BadRequest(_) => 400,
            LiteLLMError::NotFound(_) | LiteLLMError::NoDeployment(_) => 404,
            LiteLLMError::RateLimit(_) => 429,
            LiteLLMError::Timeout(_) => 408,
            LiteLLMError::Upstream { status, .. } => *status,
            _ => 500,
        }
    }

    pub fn error_type(&self) -> &'static str {
        match self {
            LiteLLMError::AuthError(_) => "auth_error",
            LiteLLMError::BadRequest(_) => "bad_request",
            LiteLLMError::NotFound(_) => "not_found_error",
            LiteLLMError::RateLimit(_) => "rate_limit_error",
            LiteLLMError::Timeout(_) => "timeout_error",
            LiteLLMError::BudgetExceeded { .. } => "budget_exceeded_error",
            LiteLLMError::NoDeployment(_) => "no_deployment_error",
            LiteLLMError::Config(_) => "config_error",
            _ => "internal_server_error",
        }
    }
}

#[derive(Debug, serde::Serialize)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

#[derive(Debug, serde::Serialize)]
pub struct ErrorDetail {
    pub message: String,
    #[serde(rename = "type")]
    pub error_type: String,
    pub code: String,
}

impl From<&LiteLLMError> for ErrorBody {
    fn from(e: &LiteLLMError) -> Self {
        ErrorBody {
            error: ErrorDetail {
                message: e.to_string(),
                error_type: e.error_type().into(),
                code: format!("{}", e.http_status()),
            },
        }
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn gen_id(prefix: &str) -> String {
    format!(
        "{}-{}",
        prefix,
        uuid::Uuid::new_v4().simple().to_string()[..24].to_string()
    )
}

#[cfg(test)]
mod mapping_tests {
    use super::*;

    #[test]
    fn status_and_type_mapping() {
        let cases: &[(LiteLLMError, u16, &str)] = &[
            (LiteLLMError::AuthError("x".into()), 401, "auth_error"),
            (LiteLLMError::BadRequest("x".into()), 400, "bad_request"),
            (LiteLLMError::NotFound("x".into()), 404, "not_found_error"),
            (LiteLLMError::RateLimit("x".into()), 429, "rate_limit_error"),
            (LiteLLMError::Timeout(100), 408, "timeout_error"),
            (LiteLLMError::Upstream { status: 502, body: "x".into() }, 502, "internal_server_error"),
            (LiteLLMError::BudgetExceeded { spent: 1.0, budget: 0.5 }, 401, "budget_exceeded_error"),
            (LiteLLMError::NoDeployment("m".into()), 404, "no_deployment_error"),
            (LiteLLMError::Config("x".into()), 500, "config_error"),
            (LiteLLMError::Other("x".into()), 500, "internal_server_error"),
        ];
        for (err, status, ty) in cases {
            assert_eq!(err.http_status(), *status, "{err}");
            assert_eq!(err.error_type(), *ty, "{err}");
        }
    }

    #[test]
    fn budget_exceeded_maps_401_like_litellm_auth_flow() {
        // litellm returns 401 for budget-exceeded keys; documented parity
        let e = LiteLLMError::BudgetExceeded { spent: 9.0, budget: 1.0 };
        assert_eq!(e.http_status(), 401);
    }

    #[test]
    fn error_body_shape_matches_openai() {
        let e = LiteLLMError::RateLimit("too fast".into());
        let body = ErrorBody::from(&e);
        let v = serde_json::to_value(&body).unwrap();
        assert_eq!(v["error"]["message"], "rate limit hit: too fast");
        assert_eq!(v["error"]["type"], "rate_limit_error");
        assert_eq!(v["error"]["code"], "429");
        // nested keys only under error
        assert!(v.get("message").is_none());
    }

    #[test]
    fn io_and_json_errors_are_500() {
        let e: LiteLLMError = std::io::Error::new(std::io::ErrorKind::Other, "boom").into();
        assert_eq!(e.http_status(), 500);
        let e: LiteLLMError = serde_json::from_str::<String>("bad").unwrap_err().into();
        assert_eq!(e.http_status(), 500);
    }

    #[test]
    fn id_helpers() {
        let id = gen_id("chatcmpl");
        assert!(id.starts_with("chatcmpl-"));
        assert_eq!(id.split('-').nth(1).unwrap().len(), 24);
        let a = now_secs();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert!(now_secs() > a, "now_secs must advance");
    }
}
