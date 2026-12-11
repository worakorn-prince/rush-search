//! Engine registry and fan-out search.
//!
//! `EngineRegistry` holds the pool of engines; `fan_out_search` runs every
//! engine concurrently, bounded by a `tokio::sync::Semaphore`, and returns
//! per-engine outcomes so one failing engine never fails the whole search.

pub mod arxiv;
pub mod base;
pub mod bing;
pub mod crossref;
pub mod duckduckgo;
pub mod gdelt;
pub mod github;
pub mod mojeek;
pub mod openalex;
pub mod pubmed;
pub mod semanticscholar;
pub mod wikipedia;

pub use arxiv::ArxivEngine;
pub use base::{Engine, SearchResult, normalize_url};
pub use bing::BingEngine;
pub use crossref::CrossrefEngine;
pub use duckduckgo::DuckDuckGoEngine;
pub use gdelt::GdeltEngine;
pub use github::GitHubEngine;
pub use mojeek::MojeekEngine;
pub use openalex::OpenAlexEngine;
pub use pubmed::PubMedEngine;
pub use semanticscholar::SemanticScholarEngine;
pub use wikipedia::WikipediaEngine;

use crate::categories::SearchFilters;
use crate::config::AppConfig;
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use crate::keystore::Keystore;
use futures::stream::{FuturesUnordered, StreamExt};
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Registry of search engines used by the aggregator.
pub struct EngineRegistry {
    engines: Vec<Arc<dyn Engine>>,
    fetcher: Option<Arc<HttpFetcher>>,
    keystore: Option<Arc<Keystore>>,
}

impl Default for EngineRegistry {
    fn default() -> Self {
        Self::default_pool()
    }
}

impl EngineRegistry {
    /// Create an empty registry (for testing).
    pub fn new() -> Self {
        Self {
            engines: Vec::new(),
            fetcher: None,
            keystore: None,
        }
    }

    /// The default engine pool: DuckDuckGo, Bing, Mojeek (web), Wikipedia
    /// (reference), arXiv / Crossref / OpenAlex / PubMed / Semantic Scholar
    /// (academic), GitHub (code), and GDELT (news).
    ///
    /// Delegates to [`EngineRegistry::pool_with_config`] with the default
    /// configuration; production code should pass the loaded configuration.
    pub fn default_pool() -> Self {
        Self::pool_with_config(&AppConfig::default())
    }

    /// Build the default engine pool from `config`: one shared
    /// [`HttpFetcher::from_config`] (timeout, User-Agent, content cap and
    /// SSRF safety all from `config`) and one [`Keystore`] at
    /// `config.keystore.path` serve every engine.
    pub fn pool_with_config(config: &AppConfig) -> Self {
        let fetcher = Arc::new(HttpFetcher::from_config(config).expect("reqwest client builds"));
        let keystore = Arc::new(Keystore::new(config.keystore.path.clone()));

        let engines: Vec<Arc<dyn Engine>> = vec![
            Arc::new(DuckDuckGoEngine::new(Arc::clone(&fetcher))),
            Arc::new(BingEngine::new(Arc::clone(&fetcher))),
            Arc::new(MojeekEngine::new(Arc::clone(&fetcher))),
            Arc::new(WikipediaEngine::new(Arc::clone(&fetcher))),
            Arc::new(ArxivEngine::new(Arc::clone(&fetcher))),
            Arc::new(CrossrefEngine::new(Arc::clone(&fetcher))),
            Arc::new(OpenAlexEngine::new(Arc::clone(&fetcher))),
            Arc::new(PubMedEngine::new(Arc::clone(&fetcher))),
            Arc::new(GitHubEngine::new(
                Arc::clone(&fetcher),
                Arc::clone(&keystore),
            )),
            Arc::new(SemanticScholarEngine::new(Arc::clone(&fetcher))),
            Arc::new(GdeltEngine::new(Arc::clone(&fetcher))),
        ];

        Self {
            engines,
            fetcher: Some(fetcher),
            keystore: Some(keystore),
        }
    }

    /// The shared fetcher the pool was built with, when built via
    /// [`EngineRegistry::pool_with_config`] / [`EngineRegistry::default_pool`].
    pub fn fetcher(&self) -> Option<&Arc<HttpFetcher>> {
        self.fetcher.as_ref()
    }

    /// The shared keystore the pool was built with, when built via
    /// [`EngineRegistry::pool_with_config`] / [`EngineRegistry::default_pool`].
    pub fn keystore(&self) -> Option<&Arc<Keystore>> {
        self.keystore.as_ref()
    }

    /// Register an engine at the end of the pool.
    pub fn register(&mut self, engine: Arc<dyn Engine>) {
        self.engines.push(engine);
    }

    /// Names of all registered engines, in pool order.
    pub fn list(&self) -> Vec<&str> {
        self.engines.iter().map(|e| e.name()).collect()
    }

    /// Look up an engine by name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Engine>> {
        self.engines.iter().find(|e| e.name() == name).cloned()
    }

    /// Number of registered engines.
    pub fn len(&self) -> usize {
        self.engines.len()
    }

    /// Iterate over all registered engines.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Engine>> {
        self.engines.iter()
    }

    /// True when no engine is registered.
    pub fn is_empty(&self) -> bool {
        self.engines.is_empty()
    }

    /// Run `query` against every registered engine, at most
    /// `concurrency_limit` engines in flight at once.
    ///
    /// Returns one entry per engine (pool order is not preserved by
    /// completion time; results are keyed by engine name).
    pub async fn fan_out_search(
        &self,
        query: &str,
        max_results: usize,
        filters: Option<&SearchFilters>,
        concurrency_limit: usize,
    ) -> Vec<(String, Result<Vec<SearchResult>, AppError>)> {
        let limit = concurrency_limit.max(1);
        let semaphore = Arc::new(Semaphore::new(limit));

        let mut futures: FuturesUnordered<_> = FuturesUnordered::new();
        for engine in &self.engines {
            let engine = Arc::clone(engine);
            let semaphore = Arc::clone(&semaphore);
            futures.push(async move {
                let permit = match semaphore.acquire_owned().await {
                    Ok(p) => p,
                    Err(e) => {
                        let name = engine.name().to_string();
                        return (
                            name.clone(),
                            Err(AppError::EngineError {
                                engine: name,
                                message: format!("concurrency semaphore closed: {e}"),
                            }),
                        );
                    }
                };
                let result = engine.search(query, max_results, filters).await;
                drop(permit);
                (engine.name().to_string(), result)
            });
        }

        let mut outcomes = Vec::with_capacity(self.engines.len());
        while let Some(outcome) = futures.next().await {
            outcomes.push(outcome);
        }
        outcomes
    }
}

impl std::fmt::Debug for EngineRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineRegistry")
            .field(
                "engines",
                &self.engines.iter().map(|e| e.name()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::categories::SearchCategory;
    use futures::future::BoxFuture;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Offline fake engine used to exercise registry + fan-out behaviour.
    struct FakeEngine {
        name: String,
        result_count: usize,
        fail: bool,
        delay: Duration,
        active: Arc<AtomicUsize>,
        max_active: Arc<AtomicUsize>,
        shared_active: Option<Arc<AtomicUsize>>,
        shared_max: Option<Arc<AtomicUsize>>,
        /// Custom results to return (overrides result_count)
        results: Vec<SearchResult>,
    }

    impl FakeEngine {
        fn new(name: &str, result_count: usize) -> Self {
            Self {
                name: name.to_string(),
                result_count,
                fail: false,
                delay: Duration::ZERO,
                active: Arc::new(AtomicUsize::new(0)),
                max_active: Arc::new(AtomicUsize::new(0)),
                shared_active: None,
                shared_max: None,
                results: Vec::new(),
            }
        }

        fn failing(name: &str) -> Self {
            Self {
                fail: true,
                results: Vec::new(),
                ..Self::new(name, 0)
            }
        }

        #[allow(dead_code)]
        fn with_results(mut self, results: Vec<SearchResult>) -> Self {
            self.results = results;
            self
        }

        fn with_delay(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }

        fn with_shared_counters(
            mut self,
            shared_active: Arc<AtomicUsize>,
            shared_max: Arc<AtomicUsize>,
        ) -> Self {
            self.shared_active = Some(shared_active);
            self.shared_max = Some(shared_max);
            self
        }
    }

    impl Engine for FakeEngine {
        fn name(&self) -> &str {
            &self.name
        }

        fn categories(&self) -> Vec<SearchCategory> {
            vec![SearchCategory::Web]
        }

        fn description(&self) -> &str {
            "offline fake engine for tests"
        }

        fn build_url(
            &self,
            query: &str,
            _max_results: usize,
            _filters: Option<&SearchFilters>,
        ) -> String {
            format!("https://fake.test/?q={query}")
        }

        fn parse(&self, _html: &str) -> Result<Vec<SearchResult>, AppError> {
            Ok(Vec::new())
        }

        fn search<'a>(
            &'a self,
            _query: &'a str,
            _max_results: usize,
            _filters: Option<&'a SearchFilters>,
        ) -> BoxFuture<'a, Result<Vec<SearchResult>, AppError>> {
            Box::pin(async move {
                let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_active.fetch_max(current, Ordering::SeqCst);
                // Update shared counters if configured (for concurrency limit test)
                if let Some(shared_active) = &self.shared_active {
                    let total = shared_active.fetch_add(1, Ordering::SeqCst) + 1;
                    if let Some(shared_max) = &self.shared_max {
                        shared_max.fetch_max(total, Ordering::SeqCst);
                    }
                }
                tokio::time::sleep(self.delay).await;
                self.active.fetch_sub(1, Ordering::SeqCst);
                if let Some(shared_active) = &self.shared_active {
                    shared_active.fetch_sub(1, Ordering::SeqCst);
                }
                if self.fail {
                    Err(AppError::EngineError {
                        engine: self.name.clone(),
                        message: "fake failure".to_string(),
                    })
                } else if !self.results.is_empty() {
                    Ok(self.results.clone())
                } else {
                    Ok((0..self.result_count)
                        .map(|i| SearchResult {
                            title: format!("{} result {i}", self.name),
                            url: format!("https://fake.test/{}/{}", self.name, i),
                            snippet: String::new(),
                            engine: self.name.clone(),
                            rank: i + 1,
                            category: Some(SearchCategory::Web),
                            published: None,
                        })
                        .collect())
                }
            })
        }
    }

    fn fake_result(engine: &str, index: usize) -> SearchResult {
        SearchResult {
            title: format!("{engine} result {index}"),
            url: format!("https://fake.test/{engine}/{index}"),
            snippet: String::new(),
            engine: engine.to_string(),
            rank: index + 1,
            category: Some(SearchCategory::Web),
            published: None,
        }
    }

    #[test]
    fn test_default_pool_contains_expected_engines() {
        let registry = EngineRegistry::default_pool();
        assert!(!registry.is_empty());
        assert_eq!(registry.len(), 11);
        assert_eq!(
            registry.list(),
            vec![
                "duckduckgo",
                "bing",
                "mojeek",
                "wikipedia",
                "arxiv",
                "crossref",
                "openalex",
                "pubmed",
                "github",
                "semanticscholar",
                "gdelt"
            ]
        );
        assert!(registry.get("duckduckgo").is_some());
        assert!(registry.get("bing").is_some());
        assert!(registry.get("mojeek").is_some());
        assert!(registry.get("wikipedia").is_some());
        assert!(registry.get("arxiv").is_some());
        assert!(registry.get("crossref").is_some());
        assert!(registry.get("openalex").is_some());
        assert!(registry.get("pubmed").is_some());
        assert!(registry.get("github").is_some());
        assert!(registry.get("semanticscholar").is_some());
        assert!(registry.get("gdelt").is_some());
        assert!(registry.get("nonexistent").is_none());
    }

    #[test]
    fn test_register_list_get() {
        let mut registry = EngineRegistry::new();
        registry.register(Arc::new(FakeEngine::new("alpha", 1)));
        registry.register(Arc::new(FakeEngine::new("beta", 2)));
        assert_eq!(registry.list(), vec!["alpha", "beta"]);
        assert_eq!(registry.len(), 2);
        assert!(registry.get("alpha").is_some());
        assert_eq!(registry.get("alpha").unwrap().name(), "alpha");
        assert!(registry.get("gamma").is_none());
    }

    #[tokio::test]
    async fn test_fan_out_collects_results_and_errors() {
        let mut registry = EngineRegistry::new();
        registry.register(Arc::new(FakeEngine::new("ok1", 2)));
        registry.register(Arc::new(FakeEngine::failing("bad")));
        registry.register(Arc::new(FakeEngine::new("ok2", 1)));

        let outcomes = registry.fan_out_search("rust", 5, None, 4).await;
        assert_eq!(outcomes.len(), 3);

        let mut by_name: Vec<(String, Result<Vec<SearchResult>, AppError>)> = outcomes;
        by_name.sort_by(|a, b| a.0.cmp(&b.0));

        let (name, result) = &by_name[0];
        assert_eq!(name, "bad");
        match result {
            Err(AppError::EngineError { engine, message }) => {
                assert_eq!(engine, "bad");
                assert!(message.contains("fake failure"));
            }
            other => panic!("expected engine error, got {other:?}"),
        }

        let (name, result) = &by_name[1];
        assert_eq!(name, "ok1");
        assert_eq!(
            result.as_ref().unwrap(),
            &vec![fake_result("ok1", 0), fake_result("ok1", 1)]
        );

        let (name, result) = &by_name[2];
        assert_eq!(name, "ok2");
        assert_eq!(result.as_ref().unwrap(), &vec![fake_result("ok2", 0)]);
    }

    #[tokio::test]
    async fn test_fan_out_respects_concurrency_limit() {
        let delay = Duration::from_millis(50);
        let mut registry = EngineRegistry::new();
        // Track total concurrent engines across all engines (shared counter)
        let active_total = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        for i in 0..4 {
            let fake = FakeEngine::new(&format!("e{i}"), 1)
                .with_delay(delay)
                .with_shared_counters(Arc::clone(&active_total), Arc::clone(&max_concurrent));
            registry.register(Arc::new(fake));
        }

        let started = std::time::Instant::now();
        let outcomes = registry.fan_out_search("rust", 5, None, 2).await;
        let elapsed = started.elapsed();

        assert_eq!(outcomes.len(), 4);
        assert!(outcomes.iter().all(|(_, r)| r.is_ok()));

        // At most 2 engines should run concurrently
        let overall_max = max_concurrent.load(Ordering::SeqCst);
        assert_eq!(overall_max, 2, "at most 2 engines must run at once");

        // 4 tasks x 50ms with a limit of 2 => ~100ms; a serial run would take ~200ms.
        assert!(
            elapsed >= delay,
            "engines should actually run, elapsed {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn test_fan_out_empty_registry_returns_empty() {
        let registry = EngineRegistry::new();
        let outcomes = registry.fan_out_search("rust", 5, None, 4).await;
        assert!(outcomes.is_empty());
    }

    #[test]
    fn test_pool_with_config_propagates_network_and_safety_to_fetcher() {
        for allow_private_hosts in [false, true] {
            let mut config = AppConfig::default();
            config.network.request_timeout_seconds = 7;
            config.network.user_agent = "task047-custom-agent".to_string();
            config.safety.max_content_chars = 12_345;
            config.safety.allow_private_hosts = allow_private_hosts;
            config.paper.openalex_base_url = "http://127.0.0.1:9101".to_string();

            let registry = EngineRegistry::pool_with_config(&config);
            assert_eq!(registry.len(), 11);

            let fetcher = registry.fetcher().expect("pool fetcher");
            assert_eq!(fetcher.config().network.request_timeout_seconds, 7);
            assert_eq!(fetcher.config().network.user_agent, "task047-custom-agent");
            assert_eq!(fetcher.config().safety.max_content_chars, 12_345);
            assert_eq!(
                fetcher.config().safety.allow_private_hosts,
                allow_private_hosts
            );
            assert_eq!(
                fetcher.config().paper.openalex_base_url,
                "http://127.0.0.1:9101"
            );
        }
    }

    #[tokio::test]
    async fn test_pool_fetcher_rejects_private_host_when_config_disallows() {
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = false;
        let registry = EngineRegistry::pool_with_config(&config);
        let fetcher = registry.fetcher().expect("pool fetcher");
        let result = fetcher.fetch_text("http://127.0.0.1:9/").await;
        assert!(
            matches!(result, Err(AppError::UnsafeURLError(_))),
            "expected UnsafeURLError from config-driven fetcher, got {result:?}"
        );
    }

    #[test]
    fn test_pool_with_config_keystore_uses_config_path() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("custom-keystore.json");
        std::fs::write(&path, r#"{"task047_probe":"from-custom-path"}"#).expect("write keystore");

        let mut config = AppConfig::default();
        config.keystore.path = path;
        let registry = EngineRegistry::pool_with_config(&config);
        let keystore = registry.keystore().expect("pool keystore");
        assert_eq!(
            keystore.get("task047_probe").as_deref(),
            Some("from-custom-path")
        );
    }

    #[test]
    fn test_default_pool_fetcher_uses_default_config() {
        let registry = EngineRegistry::default_pool();
        let fetcher = registry.fetcher().expect("pool fetcher");
        let defaults = AppConfig::default();
        assert_eq!(
            fetcher.config().network.request_timeout_seconds,
            defaults.network.request_timeout_seconds
        );
        assert_eq!(
            fetcher.config().network.user_agent,
            defaults.network.user_agent
        );
    }
}
