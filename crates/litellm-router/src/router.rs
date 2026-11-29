use crate::config::ProxyConfig;
use litellm_core::{
    ChatCompletionResponse, ChatProvider, ChatRequest, LiteLLMError, Result, StreamEvent, Usage,
};
use futures::StreamExt;
use rand::seq::SliceRandom;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct DeployState {
    fails: u32,
    cooldown_until: Option<Instant>,
}

pub struct Router {
    deployments: HashMap<String, Vec<Arc<dyn ChatProvider>>>,
    fallbacks: HashMap<String, Vec<String>>,
    pub settings: crate::config::LitellmSettings,
    cooldown_secs: u64,
    allowed_fails: u32,
    state: Mutex<HashMap<String, DeployState>>,
}

impl Router {
    pub fn from_config(cfg: &ProxyConfig) -> Self {
        let mut deployments: HashMap<String, Vec<Arc<dyn ChatProvider>>> = HashMap::new();
        for m in &cfg.model_list {
            let key = m.litellm_params.resolve_key();
            let provider = litellm_providers::from_model_string(
                &m.litellm_params.model,
                m.litellm_params.api_base.as_deref(),
                &key,
            );
            deployments
                .entry(m.model_name.clone())
                .or_default()
                .push(provider);
        }
        Self {
            deployments,
            fallbacks: cfg.fallback_map(),
            settings: cfg.litellm_settings.clone(),
            cooldown_secs: cfg.router_settings.cooldown_time_seconds.unwrap_or(60),
            allowed_fails: cfg.router_settings.allowed_fails.unwrap_or(3),
            state: Mutex::new(HashMap::new()),
        }
    }

    pub fn model_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.deployments.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn has_model(&self, model: &str) -> bool {
        self.deployments.contains_key(model)
    }

    fn is_available(&self, id: &str, now: Instant) -> bool {
        match self.state.lock().unwrap().get(id) {
            Some(s) => match s.cooldown_until {
                Some(until) => now < until,
                None => true,
            },
            None => true,
        }
    }

    fn record_fail(&self, id: &str) {
        let mut st = self.state.lock().unwrap();
        let entry = st
            .entry(id.to_string())
            .or_insert(DeployState { fails: 0, cooldown_until: None });
        entry.fails += 1;
        if entry.fails >= self.allowed_fails {
            entry.cooldown_until = Some(Instant::now() + Duration::from_secs(self.cooldown_secs));
            entry.fails = 0;
        }
    }

    fn record_success(&self, id: &str) {
        if let Some(s) = self.state.lock().unwrap().get_mut(id) {
            s.fails = 0;
        }
    }

    fn candidate_chain(&self, model: &str) -> Vec<(String, Arc<dyn ChatProvider>)> {
        let now = Instant::now();
        let mut chain = Vec::new();
        let mut names = vec![model.to_string()];
        if let Some(fbs) = self.fallbacks.get(model) {
            names.extend(fbs.iter().cloned());
        }
        for name in names {
            let mut cands = self.deployments.get(&name).cloned().unwrap_or_default();
            cands.shuffle(&mut rand::rng());
            cands.retain(|d| self.is_available(&d.id(), now));
            for d in cands {
                chain.push((name.clone(), d));
            }
        }
        chain
    }

    pub async fn chat(&self, req: &ChatRequest) -> Result<ChatCompletionResponse> {
        let chain = self.candidate_chain(&req.model);
        if chain.is_empty() {
            if self.deployments.get(&req.model).map_or(true, |v| v.is_empty()) {
                return Err(LiteLLMError::NoDeployment(req.model.clone()));
            }
            return Err(LiteLLMError::RateLimit("all deployments cooling down".into()));
        }
        let retries = self.settings.num_retries.unwrap_or(0) as usize;
        let mut last_err = None;
        for (model_name, dep) in &chain {
            for _attempt in 0..=retries {
                let mut r = req.clone();
                r.model = dep.model().to_string();
                let fut = dep.chat(&r);
                let res = match self.settings.request_timeout_ms {
                    Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), fut).await {
                        Ok(v) => v,
                        Err(_) => {
                            self.record_fail(&dep.id());
                            last_err = Some(LiteLLMError::Timeout(ms));
                            continue;
                        }
                    },
                    None => fut.await,
                };
                match res {
                    Ok(resp) => {
                        self.record_success(&dep.id());
                        let mut resp = resp;
                        resp.model = model_name.clone();
                        return Ok(resp);
                    }
                    Err(e) => {
                        tracing::warn!(deployment = dep.id(), error = %e, "chat attempt failed");
                        self.record_fail(&dep.id());
                        last_err = Some(e);
                        continue;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| LiteLLMError::NoDeployment(req.model.clone())))
    }

    /// Stream with automatic fallback: if a deployment errors before yielding
    /// any event, the next candidate is tried.
    pub fn stream(
        &self,
        req: &ChatRequest,
    ) -> impl futures::Stream<Item = Result<StreamEvent>> + Send + 'static {
        let chain = self.candidate_chain(&req.model);
        let req = req.clone();
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamEvent>>(64);
        tokio::spawn(async move {
            let mut any_success = false;
            for (model_name, dep) in chain {
                let mut r = req.clone();
                r.model = dep.model().to_string();
                let mut stream = Box::pin(dep.stream(&r));
                let mut first = true;
                let mut errored_early = false;
                while let Some(item) = stream.next().await {
                    match item {
                        Ok(ev) => {
                            any_success = true;
                            let out = adjust_model(ev, &model_name, first);
                            first = false;
                            if tx.send(Ok(out)).await.is_err() {
                                return;
                            }
                        }
                        Err(e) => {
                            if !any_success {
                                errored_early = true;
                                tracing::warn!(
                                    deployment = dep.id(),
                                    error = %e,
                                    "stream failed early, trying next"
                                );
                                break;
                            } else {
                                let _ = tx.send(Err(e)).await;
                                return;
                            }
                        }
                    }
                }
                if !errored_early && any_success {
                    return;
                }
            }
            if !any_success {
                let _ = tx
                    .send(Err(LiteLLMError::NoDeployment(req.model.clone())))
                    .await;
            }
        });
        tokio_stream::wrappers::ReceiverStream::new(rx)
    }

    pub async fn embeddings(
        &self,
        req: &litellm_core::EmbeddingRequest,
    ) -> Result<litellm_core::EmbeddingResponse> {
        let dep = self
            .deployments
            .get(&req.model)
            .and_then(|v| v.first())
            .cloned()
            .ok_or_else(|| LiteLLMError::NotFound(format!(
                "model `{}` not found for embeddings",
                req.model
            )))?;
        dep.embeddings(req).await
    }

    pub fn usage_cost(&self, model: &str, usage: &Usage) -> f64 {
        litellm_core::cost(model, usage.prompt_tokens, usage.completion_tokens)
    }
}

fn adjust_model(ev: StreamEvent, model: &str, first: bool) -> StreamEvent {
    match ev {
        StreamEvent::Chunk(mut c) => {
            c.model = model.to_string();
            if first {
                if let Some(choice) = c.choices.first_mut() {
                    choice.delta.role = Some(litellm_core::Role::Assistant);
                }
            }
            StreamEvent::Chunk(c)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use litellm_core::Message;

    fn test_router() -> Router {
        let cfg = ProxyConfig::from_yaml_str(
            r#"
model_list:
  - model_name: test-model
    litellm_params:
      model: openai/test-model
      api_key: test
      api_base: http://127.0.0.1:9/v1
"#,
        )
        .unwrap();
        Router::from_config(&cfg)
    }

    #[tokio::test]
    async fn missing_model_errors() {
        let r = test_router();
        let req = ChatRequest::new("does-not-exist", vec![Message::user("hi")]);
        let err = r.chat(&req).await.unwrap_err();
        assert!(matches!(err, LiteLLMError::NoDeployment(_)));
    }

    #[test]
    fn lists_models() {
        let r = test_router();
        assert!(r.model_names().contains(&"test-model".to_string()));
        assert!(r.has_model("test-model"));
        assert!(!r.has_model("nope"));
    }
}

#[cfg(test)]
pub(crate) mod mock {
    use litellm_core::{
        ChatCompletionResponse, ChatProvider, ChatRequest, Deployment, EmbeddingRequest,
        EmbeddingResponse, LiteLLMError, Result, StreamEvent, Usage,
    };
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Configurable mock deployment: fails the first `fail_times` calls,
    /// then succeeds with a canned response mentioning the model.
    pub struct MockProvider {
        pub id: String,
        pub model: String,
        pub fail_times: usize,
        pub delay_ms: u64,
        pub calls: AtomicUsize,
    }

    impl MockProvider {
        pub fn arc(model: &str, fail_times: usize) -> Arc<MockProvider> {
            Arc::new(MockProvider {
                id: format!("mock-{model}"),
                model: model.to_string(),
                fail_times,
                delay_ms: 0,
                calls: AtomicUsize::new(0),
            })
        }
        pub fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl Deployment for MockProvider {
        fn id(&self) -> String {
            self.id.clone()
        }
        fn model(&self) -> &str {
            &self.model
        }
        fn provider(&self) -> &str {
            "mock"
        }
    }

    #[async_trait::async_trait]
    impl ChatProvider for MockProvider {
        async fn chat(&self, req: &ChatRequest) -> Result<ChatCompletionResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            }
            if n < self.fail_times {
                Err(LiteLLMError::Upstream { status: 500, body: "mock failure".into() })
            } else {
                Ok(ChatCompletionResponse {
                    id: format!("resp-{}", self.model),
                    object: "chat.completion".into(),
                    created: 0,
                    model: self.model.clone(),
                    choices: vec![litellm_core::ChatCompletionChoice {
                        index: 0,
                        message: litellm_core::Message::assistant(format!("from {}", req.model)),
                        finish_reason: Some("stop".into()),
                    }],
                    usage: Usage { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 },
                })
            }
        }

        fn stream(
            &self,
            _req: &ChatRequest,
        ) -> Pin<Box<dyn futures::Stream<Item = Result<StreamEvent>> + Send>> {
            Box::pin(futures::stream::once(async move {
                Err(LiteLLMError::Upstream { status: 500, body: "mock stream failure".into() })
            }))
        }

        async fn embeddings(&self, _req: &EmbeddingRequest) -> Result<EmbeddingResponse> {
            Err(LiteLLMError::BadRequest("mock: no embeddings".into()))
        }
    }

    /// Build a Router directly from mock deployments, bypassing config parsing.
    pub fn router_with(
        deployments: Vec<(String, Arc<MockProvider>)>,
        fallbacks: Vec<(String, Vec<String>)>,
        num_retries: u32,
        allowed_fails: u32,
        timeout_ms: Option<u64>,
    ) -> super::Router {
        use std::collections::HashMap;
        let mut map: HashMap<String, Vec<Arc<dyn ChatProvider>>> = HashMap::new();
        for (name, mock) in deployments {
            map.entry(name).or_default().push(mock as Arc<dyn ChatProvider>);
        }
        super::Router {
            deployments: map,
            fallbacks: fallbacks.into_iter().collect(),
            settings: crate::config::LitellmSettings { drop_params: false, num_retries: Some(num_retries), request_timeout_ms: timeout_ms },
            cooldown_secs: 0,
            allowed_fails,
            state: std::sync::Mutex::new(HashMap::new()),
        }
    }
}

#[cfg(test)]
mod router_behavior_tests {
    use super::mock::*;
    use super::*;
    use litellm_core::Message;

    #[tokio::test]
    async fn fallback_switches_to_healthy_deployment() {
        let primary = MockProvider::arc("primary", 99); // always fails
        let secondary = MockProvider::arc("secondary", 0);
        let router = router_with(
            vec![("m".into(), primary.clone()), ("fb".into(), secondary.clone())],
            vec![("m".into(), vec!["fb".into()])],
            0,
            100,
            None,
        );
        let req = ChatRequest::new("m", vec![Message::user("hi")]);
        let resp = router.chat(&req).await.expect("should fall back");
        assert_eq!(resp.model, "fb", "response model must be the fallback model_name");
        assert!(resp.choices[0].message.content.as_ref().unwrap().text().contains("secondary"));
        assert!(primary.calls() >= 1);
        assert_eq!(secondary.calls(), 1);
    }

    #[tokio::test]
    async fn retries_within_same_deployment() {
        let flaky = MockProvider::arc("flaky", 2); // fail twice, then succeed
        let router = router_with(
            vec![("m".into(), flaky.clone())],
            vec![],
            2,
            100,
            None,
        );
        let req = ChatRequest::new("m", vec![Message::user("hi")]);
        let resp = router.chat(&req).await.expect("should succeed on 3rd try");
        assert_eq!(resp.model, "m");
        assert_eq!(flaky.calls(), 3);
    }

    #[tokio::test]
    async fn cooldown_returns_rate_limit_when_all_cooling() {
        let dead = MockProvider::arc("dead", 99);
        let router = router_with(
            vec![("m".into(), dead.clone())],
            vec![],
            0,
            2, // cooldown after 2 failures
            None,
        );
        let req = ChatRequest::new("m", vec![Message::user("hi")]);
        // request 1: fails (fail count 1)
        assert!(router.chat(&req).await.is_err());
        // request 2: fails (fail count 2 -> cooldown)
        assert!(router.chat(&req).await.is_err());
        // request 3: no healthy deployment -> RateLimit
        let err = router.chat(&req).await.unwrap_err();
        assert!(matches!(err, LiteLLMError::RateLimit(_)), "got: {err}");
    }

    #[tokio::test]
    async fn timeout_produces_timeout_error_and_fallback() {
        let slow = Arc::new(MockProvider {
            id: "slow".into(),
            model: "slow".into(),
            fail_times: 0,
            delay_ms: 100,
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let fast = MockProvider::arc("fast", 0);
        let router = router_with(
            vec![("m".into(), slow as Arc<_>), ("fb".into(), fast.clone())],
            vec![("m".into(), vec!["fb".into()])],
            0,
            100,
            Some(10),
        );
        let req = ChatRequest::new("m", vec![Message::user("hi")]);
        let resp = router.chat(&req).await.expect("fast fallback should win");
        assert_eq!(resp.model, "fb");
        assert_eq!(fast.calls(), 1);
    }

    #[tokio::test]
    async fn success_resets_fail_counter() {
        let flaky = MockProvider::arc("flaky", 1);
        let router = router_with(
            vec![("m".into(), flaky.clone())],
            vec![],
            1,
            2, // would cool down after 2 *consecutive* failures
            None,
        );
        let req = ChatRequest::new("m", vec![Message::user("hi")]);
        // 1st request: 1 fail + 1 success (counter reset to 0) -> 2 calls
        assert!(router.chat(&req).await.is_ok());
        // subsequent requests succeed immediately; the early failure never
        // accumulates to allowed_fails, so no cooldown ever triggers
        assert!(router.chat(&req).await.is_ok());
        assert!(router.chat(&req).await.is_ok());
        assert_eq!(flaky.calls(), 4);
    }

    #[tokio::test]
    async fn stream_falls_back_before_first_event() {
        let dead = MockProvider::arc("dead", 99);
        let router = router_with(
            vec![("m".into(), dead.clone()), ("fb".into(), MockProvider::arc("fb", 99))],
            vec![("m".into(), vec!["fb".into()])],
            0,
            100,
            None,
        );
        let req = ChatRequest::new("m", vec![Message::user("hi")]);
        use futures::StreamExt;
        let mut stream = router.stream(&req);
        // both deployments fail streaming before any event -> NoDeployment at the end
        let err = stream.next().await.expect("must terminate with an error").unwrap_err();
        assert!(matches!(err, LiteLLMError::NoDeployment(_)));
        assert_eq!(dead.calls(), 0, "stream path does not call chat()");
    }
}
