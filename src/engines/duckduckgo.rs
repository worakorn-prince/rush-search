//! DuckDuckGo HTML search engine implementation.
//! Uses the HTML endpoint at html.duckduckgo.com/html/ for JS-free scraping.

#![allow(unused_imports)]

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::SearchResult;
use crate::engines::base::{Engine, normalize_url};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use futures::future::BoxFuture;
use scraper::{Html, Selector};
use std::sync::Arc;

/// DuckDuckGo search engine using the HTML endpoint.
#[derive(Debug, Clone)]
pub struct DuckDuckGoEngine {
    fetcher: Arc<HttpFetcher>,
}

impl DuckDuckGoEngine {
    /// Create a new DuckDuckGo engine with the given HTTP fetcher.
    pub fn new(fetcher: Arc<HttpFetcher>) -> Self {
        Self { fetcher }
    }

    fn select_title(&self) -> Selector {
        Selector::parse(".result__title a").expect("valid selector")
    }

    fn select_snippet(&self) -> Selector {
        Selector::parse(".result__snippet").expect("valid selector")
    }
}

impl Engine for DuckDuckGoEngine {
    fn name(&self) -> &str {
        "duckduckgo"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Web]
    }

    fn description(&self) -> &str {
        "DuckDuckGo HTML search (no JavaScript required)"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        let encoded_query = urlencoding::encode(query);
        let url = format!(
            "https://html.duckduckgo.com/html/?q={}&kl=us-en&df=&s={}",
            encoded_query,
            (max_results as isize - 1).max(0) * 50
        );
        url
    }

    fn parse(&self, html: &str) -> Vec<SearchResult> {
        let document = Html::parse_document(html);
        let mut results = Vec::new();

        let title_selector = self.select_title();
        let snippet_selector = self.select_snippet();

        // Find all result containers
        let result_containers: Vec<_> = document
            .select(&Selector::parse(".result").unwrap())
            .collect();

        for (rank, container) in result_containers.into_iter().enumerate() {
            // Extract title and link from .result__title a
            let title_elem = container.select(&title_selector).next();
            let (title, link) = match title_elem {
                Some(elem) => (
                    elem.text().collect::<String>().trim().to_string(),
                    elem.value().attr("href").unwrap_or("").to_string(),
                ),
                None => continue,
            };

            if title.is_empty() || link.is_empty() {
                continue;
            }

            // Extract snippet from .result__snippet (could be the same element or sibling)
            let snippet = container
                .select(&snippet_selector)
                .next()
                .map(|e| e.text().collect::<String>().trim().to_string())
                .unwrap_or_default();

            // Normalize the link URL
            let normalized_url = normalize_url(&link);

            results.push(SearchResult {
                title,
                url: normalized_url,
                snippet,
                engine: self.name().to_string(),
                rank: rank + 1,
                category: Some(SearchCategory::Web),
                published: None,
            });
        }

        results
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
        filters: Option<&'a SearchFilters>,
    ) -> BoxFuture<'a, Result<Vec<SearchResult>, AppError>> {
        Box::pin(async move {
            let url = self.build_url(query, max_results, filters);
            let response = self.fetcher.fetch_text(&url).await?;
            let mut results = self.parse(&response);
            results.truncate(max_results);
            Ok(results)
        })
    }

    fn is_available(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::engines::base::SearchResult;
    use crate::httpfetch::HttpFetcher;
    use reqwest::Client;
    use std::sync::Arc;

    fn test_fetcher() -> Arc<HttpFetcher> {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        Arc::new(HttpFetcher::new(client, &AppConfig::default()))
    }

    #[test]
    fn test_parse_duckduckgo_fixture_page1() {
        let html = include_str!("../../tests/fixtures/duckduckgo/results_page_1.html");
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let results = engine.parse(html);

        assert!(
            results.len() >= 5,
            "expected at least 5 results, got {}",
            results.len()
        );

        for result in &results {
            assert!(!result.title.is_empty(), "title should not be empty");
            assert!(!result.url.is_empty(), "url should not be empty");
            assert_eq!(result.engine, "duckduckgo");
            assert!(result.rank > 0);
            assert_eq!(result.category, Some(SearchCategory::Web));
        }

        // Check first result content
        assert!(results[0].title.contains("Rust"));
        assert!(results[0].url.contains("rust-lang"));
    }

    #[test]
    fn test_parse_duckduckgo_fixture_page2() {
        let html = include_str!("../../tests/fixtures/duckduckgo/results_page_2.html");
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let results = engine.parse(html);

        assert!(
            results.len() >= 5,
            "expected at least 5 results, got {}",
            results.len()
        );

        for result in &results {
            assert!(!result.title.is_empty());
            assert!(!result.url.is_empty());
            assert_eq!(result.engine, "duckduckgo");
        }
    }

    #[test]
    fn test_parse_empty_html() {
        let html = "<html><body></body></html>";
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let results = engine.parse(html);
        assert!(results.is_empty());
    }

    #[test]
    fn test_parse_malformed_html() {
        let html = "<div class=\"result\"><h2 class=\"result__title\"><a href=\"\">Incomplete";
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let results = engine.parse(html);
        // Should not panic, may return empty or partial results
        assert!(results.is_empty() || results.iter().all(|r| !r.title.is_empty()));
    }

    #[test]
    fn test_build_url_encodes_query() {
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let url = engine.build_url("rust programming", 10, None);
        assert!(url.contains("rust+programming") || url.contains("rust%20programming"));
        assert!(url.contains("html.duckduckgo.com/html/"));
    }
}
