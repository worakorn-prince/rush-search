//! Research orchestration: run a search and fetch the extracted content of the
//! top results in a single pass (search + fetch combined).
//!
//! The module never fails the whole batch because a single page could not be
//! fetched: each item carries either a page or a short error message.

use crate::aggregator::{Aggregator, AggregatorOptions};
use crate::error::AppError;
use crate::fetcher::{FetchedPage, Fetcher};
use crate::formatting::{OutputFormat, estimate_tokens};
use serde::Serialize;
use std::collections::HashMap;

/// Options controlling a research run.
#[derive(Debug, Clone)]
pub struct ResearchOptions {
    /// Maximum number of pages to fetch (also caps the search result count).
    pub max_pages: usize,
    /// Optional per-page character limit passed to the fetcher.
    pub max_chars_per_page: Option<usize>,
}

impl Default for ResearchOptions {
    fn default() -> Self {
        Self {
            max_pages: 5,
            max_chars_per_page: None,
        }
    }
}

impl ResearchOptions {
    /// Create options with the default `max_pages` (5).
    pub fn new() -> Self {
        Self::default()
    }
}

/// One research result: the search metadata plus the fetched page or an error.
#[derive(Debug, Clone)]
pub struct ResearchItem {
    pub rank: usize,
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub engine: String,
    pub page: Option<FetchedPage>,
    pub error: Option<String>,
}

/// Search, then fetch the extracted content of the top `options.max_pages`
/// results concurrently. A per-page fetch failure is recorded on that item
/// instead of aborting the whole run.
pub async fn research(
    aggregator: &Aggregator,
    fetcher: &Fetcher,
    query: &str,
    options: &ResearchOptions,
) -> Result<Vec<ResearchItem>, AppError> {
    let results = aggregator.search(query).await?;
    research_from_results(results, fetcher, options).await
}

/// Like [`research`], but the underlying search uses the given per-request
/// [`AggregatorOptions`] on the shared (long-lived) aggregator.
pub async fn research_with_search_options(
    aggregator: &Aggregator,
    fetcher: &Fetcher,
    query: &str,
    options: &ResearchOptions,
    search_options: &AggregatorOptions,
) -> Result<Vec<ResearchItem>, AppError> {
    let results = aggregator
        .search_with_options(query, search_options)
        .await?;
    research_from_results(results, fetcher, options).await
}

async fn research_from_results(
    results: Vec<crate::engines::SearchResult>,
    fetcher: &Fetcher,
    options: &ResearchOptions,
) -> Result<Vec<ResearchItem>, AppError> {
    let limited: Vec<_> = results.into_iter().take(options.max_pages).collect();
    if limited.is_empty() {
        return Ok(Vec::new());
    }

    let urls: Vec<String> = limited.iter().map(|r| r.url.clone()).collect();
    let fetched = fetcher
        .fetch_batch_with_limit(&urls, options.max_chars_per_page)
        .await;

    let items = limited
        .into_iter()
        .zip(fetched)
        .map(|(result, outcome)| match outcome {
            Ok(page) => ResearchItem {
                rank: result.rank,
                title: result.title,
                url: result.url,
                snippet: result.snippet,
                engine: result.engine,
                page: Some(page),
                error: None,
            },
            Err(err) => ResearchItem {
                rank: result.rank,
                title: result.title,
                url: result.url,
                snippet: result.snippet,
                engine: result.engine,
                page: None,
                error: Some(err.to_string()),
            },
        })
        .collect();

    Ok(items)
}

#[derive(Serialize)]
struct PageJson {
    url: String,
    content: String,
    content_type: String,
    title: Option<String>,
    metadata: HashMap<String, String>,
    hash: String,
}

#[derive(Serialize)]
struct ResearchItemJson {
    rank: usize,
    title: String,
    url: String,
    snippet: String,
    engine: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<PageJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl From<&ResearchItem> for ResearchItemJson {
    fn from(item: &ResearchItem) -> Self {
        Self {
            rank: item.rank,
            title: item.title.clone(),
            url: item.url.clone(),
            snippet: item.snippet.clone(),
            engine: item.engine.clone(),
            page: item.page.as_ref().map(|page| PageJson {
                url: page.url.clone(),
                content: page.content.clone(),
                content_type: page.content_type.clone(),
                title: page.title.clone(),
                metadata: page.metadata.clone(),
                hash: page.hash.clone(),
            }),
            error: item.error.clone(),
        }
    }
}

/// Render a research run in the requested format.
pub fn format_research(query: &str, items: &[ResearchItem], format: OutputFormat) -> String {
    match format {
        OutputFormat::Json => {
            let json: Vec<ResearchItemJson> = items.iter().map(ResearchItemJson::from).collect();
            serde_json::to_string(&json)
                .unwrap_or_else(|_| "{\"error\":\"serialization failed\"}".to_string())
        }
        OutputFormat::Markdown => {
            let mut out = format!("# Research: {query}\n\nพบ {} รายการ\n", items.len());
            for item in items {
                out.push('\n');
                out.push_str(&format!(
                    "## {}. [{}]({})\n\n",
                    item.rank, item.title, item.url
                ));
                out.push_str(&format!("engine: {}\n", item.engine));
                if !item.snippet.trim().is_empty() {
                    out.push_str(item.snippet.trim());
                    out.push('\n');
                }
                out.push('\n');
                match (&item.page, &item.error) {
                    (Some(page), _) => {
                        out.push_str(&page.content);
                        out.push_str(&format!(
                            "\n\n_content_type: {} · chars: {} · ~{} tokens_\n",
                            page.content_type,
                            page.content.chars().count(),
                            estimate_tokens(&page.content)
                        ));
                    }
                    (None, Some(error)) => {
                        out.push_str(&format!("ไม่สามารถดึงเนื้อหาได้: {error}\n"));
                    }
                    (None, None) => {
                        out.push_str("ไม่มีเนื้อหา\n");
                    }
                }
                out.push_str("\n---\n");
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregator::AggregatorOptions;
    use crate::cache::Cache;
    use crate::categories::{SearchCategory, SearchFilters};
    use crate::config::{AppConfig, HealthConfig};
    use crate::engines::{Engine, EngineRegistry, SearchResult};
    use crate::ratelimit::TokenBucket;
    use futures::future::BoxFuture;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use tempfile::TempDir;

    struct StaticEngine {
        name: String,
        results: Vec<SearchResult>,
    }

    impl StaticEngine {
        fn new(name: &str, results: Vec<SearchResult>) -> Self {
            Self {
                name: name.to_string(),
                results,
            }
        }
    }

    impl Engine for StaticEngine {
        fn name(&self) -> &str {
            &self.name
        }

        fn categories(&self) -> Vec<SearchCategory> {
            vec![SearchCategory::Web]
        }

        fn description(&self) -> &str {
            "offline static engine for research tests"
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
            Ok(self.results.clone())
        }

        fn search<'a>(
            &'a self,
            _query: &'a str,
            _max_results: usize,
            _filters: Option<&'a SearchFilters>,
        ) -> BoxFuture<'a, Result<Vec<SearchResult>, AppError>> {
            let results = self.results.clone();
            Box::pin(async move { Ok(results) })
        }
    }

    fn make_result(rank: usize, title: &str, url: &str) -> SearchResult {
        SearchResult {
            title: title.to_string(),
            url: url.to_string(),
            snippet: format!("Snippet for {title} with plenty of characters"),
            engine: "static".to_string(),
            rank,
            category: Some(SearchCategory::Web),
            published: None,
        }
    }

    fn spawn_server(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://{addr}")
    }

    const ARTICLE: &str = r#"<html>
<head><title>Research Fixture</title></head>
<body><main><article>
<h1>Research Heading</h1>
<p>Body paragraph with enough text for extraction.</p>
</article></main></body>
</html>"#;

    fn test_config(temp: &TempDir) -> AppConfig {
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = true;
        config.safety.max_content_chars = 10_000;
        config.network.max_concurrent_fetch = 4;
        config.cache.cache_dir = temp.path().to_path_buf();
        config
    }

    fn make_fetcher(config: &AppConfig) -> Fetcher {
        let cache = Arc::new(Cache::new(config).expect("cache builds"));
        Fetcher::new(config, cache).expect("fetcher builds")
    }

    fn make_aggregator(results: Vec<SearchResult>, max_results: usize) -> Aggregator {
        let mut registry = EngineRegistry::new();
        registry.register(Arc::new(StaticEngine::new("static", results)));
        let rate_limiter = Arc::new(TokenBucket::new(1000));
        let options = AggregatorOptions {
            max_results,
            ..Default::default()
        };
        let health = HealthConfig {
            engine_cooldown_seconds: 300,
            engine_failure_threshold: 3,
        };
        Aggregator::new(Arc::new(registry), rate_limiter, &health, options)
    }

    #[tokio::test]
    async fn test_research_fetches_all_pages() {
        let temp = TempDir::new().unwrap();
        let config = test_config(&temp);
        let fetcher = make_fetcher(&config);

        let base = spawn_server(ARTICLE);
        let results = vec![
            make_result(1, "Alpha article", &format!("{base}/alpha")),
            make_result(2, "Bravo report", &format!("{base}/bravo")),
        ];
        let aggregator = make_aggregator(results, 5);

        let items = research(
            &aggregator,
            &fetcher,
            "test query",
            &ResearchOptions::default(),
        )
        .await
        .unwrap();

        assert_eq!(items.len(), 2);
        for item in &items {
            assert!(item.error.is_none(), "unexpected error: {:?}", item.error);
            let page = item.page.as_ref().expect("page should be fetched");
            assert!(!page.content.is_empty());
            assert!(page.content.contains("Research Heading"));
        }
    }

    #[tokio::test]
    async fn test_research_records_error_without_failing_batch() {
        let temp = TempDir::new().unwrap();
        let config = test_config(&temp);
        let fetcher = make_fetcher(&config);

        let base = spawn_server(ARTICLE);
        let results = vec![
            make_result(1, "Alpha article", &format!("{base}/ok")),
            make_result(2, "Bravo report", "http://127.0.0.1:1/closed"),
        ];
        let aggregator = make_aggregator(results, 5);

        let items = research(
            &aggregator,
            &fetcher,
            "test query",
            &ResearchOptions::default(),
        )
        .await
        .unwrap();

        assert_eq!(items.len(), 2);
        let good = items
            .iter()
            .find(|i| i.url.contains("/ok"))
            .expect("good item present");
        assert!(good.page.is_some(), "good item should be fetched");
        assert!(good.error.is_none());

        let bad = items
            .iter()
            .find(|i| i.url.contains("/closed"))
            .expect("bad item present");
        assert!(bad.page.is_none(), "bad item should not have a page");
        assert!(bad.error.is_some(), "bad item should record an error");
    }

    #[tokio::test]
    async fn test_research_respects_max_pages() {
        let temp = TempDir::new().unwrap();
        let config = test_config(&temp);
        let fetcher = make_fetcher(&config);

        let base = spawn_server(ARTICLE);
        let results = vec![
            make_result(1, "Alpha article", &format!("{base}/0")),
            make_result(2, "Bravo report", &format!("{base}/1")),
            make_result(3, "Charlie note", &format!("{base}/2")),
        ];
        // The aggregator may return 3 results (max_results = 5); research must
        // still fetch only `max_pages` (2) of them.
        let aggregator = make_aggregator(results, 5);

        let options = ResearchOptions {
            max_pages: 2,
            max_chars_per_page: None,
        };
        let items = research(&aggregator, &fetcher, "test query", &options)
            .await
            .unwrap();

        assert_eq!(items.len(), 2);
    }

    #[tokio::test]
    async fn test_research_empty_results_returns_empty_vec() {
        let temp = TempDir::new().unwrap();
        let config = test_config(&temp);
        let fetcher = make_fetcher(&config);

        let aggregator = make_aggregator(Vec::new(), 5);

        let items = research(
            &aggregator,
            &fetcher,
            "test query",
            &ResearchOptions::default(),
        )
        .await
        .unwrap();

        assert!(items.is_empty());
    }

    #[test]
    fn test_format_research_json_is_array() {
        let items = vec![ResearchItem {
            rank: 1,
            title: "Alpha".to_string(),
            url: "https://example.com/a".to_string(),
            snippet: "snippet".to_string(),
            engine: "static".to_string(),
            page: Some(FetchedPage::new(
                "https://example.com/a".to_string(),
                "page content".to_string(),
                "text/html".to_string(),
                Some("Alpha".to_string()),
            )),
            error: None,
        }];

        let out = format_research("test query", &items, OutputFormat::Json);
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value.as_array().unwrap().len(), 1);
        assert_eq!(value[0]["title"], "Alpha");
        assert_eq!(value[0]["page"]["content"], "page content");
        assert!(value[0].get("error").is_none());
    }

    #[test]
    fn test_format_research_markdown_contains_link_and_error() {
        let items = vec![ResearchItem {
            rank: 1,
            title: "Alpha".to_string(),
            url: "https://example.com/a".to_string(),
            snippet: "snippet text".to_string(),
            engine: "static".to_string(),
            page: None,
            error: Some("connection refused".to_string()),
        }];

        let out = format_research("test query", &items, OutputFormat::Markdown);
        assert!(out.contains("[Alpha](https://example.com/a)"), "out: {out}");
        assert!(out.contains("engine: static"), "out: {out}");
        assert!(out.contains("connection refused"), "out: {out}");
    }

    #[test]
    fn test_research_options_default_max_pages_is_five() {
        assert_eq!(ResearchOptions::default().max_pages, 5);
    }
}
