use crate::config::ProxyConfig;
use litellm_core::{
    ChatCompletionResponse, ChatProvider, ChatRequest, LiteLLMError, Result, StreamEvent, Usage,
};
use futures::StreamExt;
use rand::Rng;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct DeployState {
    fails: u32,
    cooldown_until: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoutingStrategy {
    #[default]
    SimpleShuffle,
    LatencyBased,
}

impl RoutingStrategy {
    pub fn parse(s: Option<&str>) -> Self {
        match s.map(|v| v.to_ascii_lowercase()).as_deref() {
            Some("latency-based") | Some("latency_based") => RoutingStrategy::LatencyBased,
            _ => RoutingStrategy::SimpleShuffle,
        }
    }
}

pub struct Router {
    deployments: Mutex<HashMap<String, Vec<Arc<dyn ChatProvider>>>>,
    /// deployment_id -> routing weight (default 1)
    weights: Mutex<HashMap<String, u32>>,
    /// deployment_id -> EWMA latency in ms (updated on successful chat)
    latency: Mutex<HashMap<String, f64>>,
    strategy: RoutingStrategy,
    fallbacks: HashMap<String, Vec<String>>,
    pub settings: crate::config::LitellmSettings,
    cooldown_secs: u64,
    allowed_fails: u32,
    state: Mutex<HashMap<String, DeployState>>,
}

/// Weighted sampling without replacement: repeatedly pick an index with
/// probability proportional to its weight, then zero it out.
fn weighted_order(weights: &[u32]) -> Vec<usize> {
    let mut remaining: Vec<u32> = weights.to_vec();
    let mut order = Vec::with_capacity(weights.len());
    let total: u32 = remaining.iter().sum();
    if total == 0 || weights.len() <= 1 {
        return (0..weights.len()).collect();
    }
    let mut left = total;
    for _ in 0..weights.len() {
        if left == 0 {
            break;
        }
        let mut pick = rand::rng().random_range(0..left);
        let mut chosen = 0;
        for (i, w) in remaining.iter().enumerate() {
            if *w == 0 {
                continue;
            }
            if pick < *w {
                chosen = i;
                break;
            }
            pick -= *w;
        }
        order.push(chosen);
        left = left.saturating_sub(remaining[chosen]);
        remaining[chosen] = 0;
    }
    for (i, w) in remaining.iter().enumerate() {
        if *w == 0 && !order.contains(&i) {
            order.push(i);
        }
    }
    order
}

impl Router {
    pub fn from_config(cfg: &ProxyConfig) -> Self {
        let mut deployments: HashMap<String, Vec<Arc<dyn ChatProvider>>> = HashMap::new();
        let mut weights: HashMap<String, u32> = HashMap::new();
        for m in &cfg.model_list {
            let key = m.litellm_params.resolve_key();
            let provider = crate::construct_provider(
                &m.litellm_params.model,
                m.litellm_params.api_base.as_deref(),
                &key,
                &m.litellm_params.extra,
            );
            if let Some(w) = m.litellm_params.extra.get("weight").and_then(|v| v.as_u64()) {
                weights.insert(provider.id(), w as u32);
            }
            deployments
                .entry(m.model_name.clone())
                .or_default()
                .push(provider);
        }
        Self {
            deployments: Mutex::new(deployments),
            weights: Mutex::new(weights),
            latency: Mutex::new(HashMap::new()),
            strategy: RoutingStrategy::parse(cfg.router_settings.routing_strategy.as_deref()),
            fallbacks: cfg.fallback_map(),
            settings: cfg.litellm_settings.clone(),
            cooldown_secs: cfg.router_settings.cooldown_time_seconds.unwrap_or(60),
            allowed_fails: cfg.router_settings.allowed_fails.unwrap_or(3),
            state: Mutex::new(HashMap::new()),
        }
    }

    pub fn strategy(&self) -> RoutingStrategy {
        self.strategy
    }

    pub fn model_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.deployments.lock().unwrap().keys().cloned().collect();
        names.sort();
        names
    }

    pub fn has_model(&self, model: &str) -> bool {
        self.deployments.lock().unwrap().contains_key(model)
    }

    pub fn deployment_count(&self, model: &str) -> usize {
        self.deployments
            .lock()
            .unwrap()
            .get(model)
            .map(|v| v.len())
            .unwrap_or(0)
    }

    /// Runtime model management (admin endpoints).
    pub fn add_deployment(
        &self,
        model_name: &str,
        provider: Arc<dyn ChatProvider>,
        weight: Option<u32>,
    ) {
        self.deployments
            .lock()
            .unwrap()
            .entry(model_name.to_string())
            .or_default()
            .push(provider.clone());
        if let Some(w) = weight {
            self.weights.lock().unwrap().insert(provider.id(), w);
        }
    }

    /// Removes all deployments for a model_name. Returns how many were removed.
    pub fn remove_model(&self, model_name: &str) -> usize {
        let removed = self
            .deployments
            .lock()
            .unwrap()
            .remove(model_name)
            .map(|v| v.len())
            .unwrap_or(0);
        removed
    }

    /// Ordered deployment ids for a model (admin reporting).
    pub fn deployment_info(&self, model: &str) -> Vec<(String, String, String, Option<u32>)> {
        let deps = self.deployments.lock().unwrap();
        let weights = self.weights.lock().unwrap();
        deps.get(model)
            .map(|v| {
                v.iter()
                    .map(|d| {
                        (
                            d.id(),
                            d.model().to_string(),
                            d.provider().to_string(),
                            weights.get(&d.id()).copied(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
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

    fn record_success(&self, id: &str, elapsed_ms: f64) {
        if let Some(s) = self.state.lock().unwrap().get_mut(id) {
            s.fails = 0;
        }
        let mut lat = self.latency.lock().unwrap();
        let ewma = lat.entry(id.to_string()).or_insert(elapsed_ms);
        *ewma = 0.7 * *ewma + 0.3 * elapsed_ms;
    }

    fn order_by_strategy(&self, cands: Vec<Arc<dyn ChatProvider>>) -> Vec<Arc<dyn ChatProvider>> {
        match self.strategy {
            RoutingStrategy::LatencyBased => {
                let latency = self.latency.lock().unwrap();
                // Untried deployments sort first (0.0) so every deployment
                // gets at least one probe before EWMA ranking takes over.
                let mut indexed: Vec<(usize, f64, Arc<dyn ChatProvider>)> = cands
                    .into_iter()
                    .enumerate()
                    .map(|(i, d)| {
                        let l = latency.get(&d.id()).copied().unwrap_or(0.0);
                        (i, l, d)
                    })
                    .collect();
                indexed.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
                indexed.into_iter().map(|(_, _, d)| d).collect()
            }
            RoutingStrategy::SimpleShuffle => {
                let weights = self.weights.lock().unwrap();
                let ws: Vec<u32> = cands
                    .iter()
                    .map(|d| weights.get(&d.id()).copied().unwrap_or(1).max(0))
                    .collect();
                let order = weighted_order(&ws);
                order.into_iter().map(|i| cands[i].clone()).collect()
            }
        }
    }

    fn candidate_chain(&self, model: &str) -> Vec<(String, Arc<dyn ChatProvider>)> {
        let now = Instant::now();
        let mut chain = Vec::new();
        let mut names = vec![model.to_string()];
        if let Some(fbs) = self.fallbacks.get(model) {
            names.extend(fbs.iter().cloned());
        }
        let deps = self.deployments.lock().unwrap();
        for name in names {
            let mut cands = deps.get(&name).cloned().unwrap_or_default();
            cands.retain(|d| self.is_available(&d.id(), now));
            let ordered = self.order_by_strategy(cands);
            for d in ordered {
                chain.push((name.clone(), d));
            }
        }
        chain
    }

    pub async fn chat(&self, req: &ChatRequest) -> Result<ChatCompletionResponse> {
        let chain = self.candidate_chain(&req.model);
        if chain.is_empty() {
            if self.deployment_count(&req.model) == 0 {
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
                let started = Instant::now();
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
                        self.record_success(&dep.id(), started.elapsed().as_secs_f64() * 1000.0);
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
            .lock()
            .unwrap()
            .get(&req.model)
            .and_then(|v| v.first())
            .cloned()
            .ok_or_else(|| LiteLLMError::NotFound(format!(
                "model `{}` not found for embeddings",
                req.model
            )))?;
        dep.embeddings(req).await
    }

    /// The first configured model_name (admin/passthrough default).
    pub fn default_model(&self) -> Option<String> {
        self.deployments
            .lock()
            .unwrap()
            .keys()
            .min()
            .cloned()
    }

    /// Provider-native passthrough (batches/files/fine-tuning) via the
    /// deployment for `model` (or the default model when None).
    pub async fn passthrough(
        &self,
        model: Option<&str>,
        path: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let dep = {
            let deps = self.deployments.lock().unwrap();
            let name = match model {
                Some(m) => m.to_string(),
                None => match deps.keys().min().cloned() {
                    Some(m) => m,
                    None => return Err(LiteLLMError::NotFound("no models configured".into())),
                },
            };
            deps.get(&name)
                .and_then(|v| v.first())
                .cloned()
                .ok_or_else(|| LiteLLMError::NotFound(format!("model `{name}` not found")))?
        };
        dep.passthrough(path, body).await
    }

    /// Legacy /v1/completions passthrough via the first deployment.
    pub async fn completion(&self, model: &str, body: serde_json::Value) -> Result<serde_json::Value> {
        let dep = self
            .deployments
            .lock()
            .unwrap()
            .get(model)
            .and_then(|v| v.first())
            .cloned()
            .ok_or_else(|| LiteLLMError::NotFound(format!(
                "model `{model}` not found for completions"
            )))?;
        let mut body = body;
        if let Some(obj) = body.as_object_mut() {
            obj.insert("model".into(), serde_json::json!(dep.model()));
        }
        dep.completion(body).await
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
        super::router_with_full(deployments, fallbacks, num_retries, allowed_fails, timeout_ms, super::RoutingStrategy::SimpleShuffle)
    }
}

#[cfg(test)]
pub(crate) fn router_with_full(
    deployments: Vec<(String, Arc<mock::MockProvider>)>,
    fallbacks: Vec<(String, Vec<String>)>,
    num_retries: u32,
    allowed_fails: u32,
    timeout_ms: Option<u64>,
    strategy: RoutingStrategy,
) -> Router {
    use std::collections::HashMap;
    let mut map: HashMap<String, Vec<Arc<dyn ChatProvider>>> = HashMap::new();
    for (name, mock) in deployments {
        map.entry(name).or_default().push(mock as Arc<dyn ChatProvider>);
    }
    Router {
        deployments: Mutex::new(map),
        weights: Mutex::new(HashMap::new()),
        latency: Mutex::new(HashMap::new()),
        strategy,
        fallbacks: fallbacks.into_iter().collect(),
        settings: crate::config::LitellmSettings { drop_params: false, num_retries: Some(num_retries), request_timeout_ms: timeout_ms, banned_words: Vec::new() , ..Default::default() },
        cooldown_secs: 0,
        allowed_fails,
        state: Mutex::new(HashMap::new()),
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
        assert!(router.chat(&req).await.is_err());
        assert!(router.chat(&req).await.is_err());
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
            2,
            None,
        );
        let req = ChatRequest::new("m", vec![Message::user("hi")]);
        assert!(router.chat(&req).await.is_ok());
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
        let err = stream.next().await.expect("must terminate with an error").unwrap_err();
        assert!(matches!(err, LiteLLMError::NoDeployment(_)));
        assert_eq!(dead.calls(), 0, "stream path does not call chat()");
    }

    #[test]
    fn weighted_order_respects_weights() {
        // 9:1 split over many draws should approximate the weight ratio,
        // and must always be a permutation of all indices.
        let mut counts = [0usize; 2];
        for _ in 0..2000 {
            let order = weighted_order(&[9, 1]);
            assert_eq!(order.len(), 2);
            assert!(order.contains(&0) && order.contains(&1));
            counts[order[0]] += 1;
        }
        // The heavier item leads in roughly 90% of draws (tolerance for noise).
        assert!(counts[0] > 1500, "counts: {counts:?}");
        assert!(counts[0] < 2000, "counts: {counts:?}");
    }

    #[test]
    fn weighted_order_handles_zero_weights() {
        let order = weighted_order(&[0, 5]);
        assert_eq!(order.len(), 2);
        assert!(order.contains(&0) && order.contains(&1));
        assert_eq!(order[0], 1, "only the weighted candidate can lead");
        let order = weighted_order(&[0, 0]);
        assert_eq!(order.len(), 2);
    }

    #[tokio::test]
    async fn latency_based_prefers_lowest_ewma() {
        let slow = Arc::new(MockProvider {
            id: "slow-dep".into(),
            model: "slow".into(),
            fail_times: 0,
            delay_ms: 60,
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let fast = Arc::new(MockProvider {
            id: "fast-dep".into(),
            model: "fast".into(),
            fail_times: 0,
            delay_ms: 0,
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let router = router_with_full(
            vec![("m".into(), slow.clone()), ("m".into(), fast.clone())],
            vec![],
            0,
            100,
            None,
            RoutingStrategy::LatencyBased,
        );
        let req = ChatRequest::new("m", vec![Message::user("hi")]);
        // Warm both deployments' latency stats.
        for _ in 0..3 {
            let resp = router.chat(&req).await.expect("must succeed");
            assert_eq!(resp.model, "m");
        }
        // Now the fast deployment must be tried first every time: the slow
        // one would only be reached if fast errored (it never does).
        let before_slow = slow.calls.load(std::sync::atomic::Ordering::SeqCst);
        let before_fast = fast.calls.load(std::sync::atomic::Ordering::SeqCst);
        for _ in 0..10 {
            assert!(router.chat(&req).await.is_ok());
        }
        assert_eq!(
            fast.calls.load(std::sync::atomic::Ordering::SeqCst) - before_fast,
            10,
            "latency-based routing should always pick the fast deployment"
        );
        assert_eq!(
            slow.calls.load(std::sync::atomic::Ordering::SeqCst),
            before_slow,
            "slow deployment should not be reached while fast is healthy"
        );
    }

    #[tokio::test]
    async fn runtime_add_and_remove_deployment() {
        let router = router_with(vec![], vec![], 0, 3, None);
        assert!(!router.has_model("live"));
        let dep = MockProvider::arc("live", 0);
        router.add_deployment("live", dep.clone() as Arc<dyn litellm_core::ChatProvider>, Some(2));
        assert!(router.has_model("live"));
        assert_eq!(router.deployment_count("live"), 1);
        let info = router.deployment_info("live");
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].3, Some(2));
        let req = ChatRequest::new("live", vec![Message::user("hi")]);
        assert!(router.chat(&req).await.is_ok());
        assert_eq!(router.remove_model("live"), 1);
        assert!(!router.has_model("live"));
        assert_eq!(router.remove_model("live"), 0);
    }

    #[test]
    fn parses_routing_strategy() {
        assert_eq!(RoutingStrategy::parse(None), RoutingStrategy::SimpleShuffle);
        assert_eq!(RoutingStrategy::parse(Some("simple-shuffle")), RoutingStrategy::SimpleShuffle);
        assert_eq!(RoutingStrategy::parse(Some("latency-based")), RoutingStrategy::LatencyBased);
        assert_eq!(RoutingStrategy::parse(Some("LATENCY_BASED")), RoutingStrategy::LatencyBased);
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;
    use crate::config::ProxyConfig;
    use litellm_core::Message;

    #[tokio::test]
    async fn config_weights_flow_into_router() {
        let cfg = ProxyConfig::from_yaml_str(
            r#"
model_list:
  - model_name: m
    litellm_params:
      model: openai/m
      api_key: test
      api_base: http://127.0.0.1:9/v1
      weight: 5
"#,
        )
        .unwrap();
        let router = Router::from_config(&cfg);
        let info = router.deployment_info("m");
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].3, Some(5));
        assert!(matches!(router.chat(&ChatRequest::new("m", vec![Message::user("hi")])).await, Err(_)));
    }

    #[test]
    fn config_latency_strategy() {
        let cfg = ProxyConfig::from_yaml_str(
            r#"
model_list:
  - model_name: m
    litellm_params:
      model: openai/m
      api_key: test
router_settings:
  routing_strategy: latency-based
"#,
        )
        .unwrap();
        let router = Router::from_config(&cfg);
        assert_eq!(router.strategy(), RoutingStrategy::LatencyBased);
    }
}
