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
