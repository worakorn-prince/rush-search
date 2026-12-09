//! Mojeek search engine implementation.
//! Uses www.mojeek.com/search for HTML scraping.

#![allow(unused_imports)]

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::SearchResult;
use crate::engines::base::{Engine, normalize_url};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use futures::future::BoxFuture;
use scraper::{Html, Selector};
use std::sync::Arc;
use urlencoding;

/// Mojeek search engine using the HTML endpoint.
#[derive(Debug, Clone)]
pub struct MojeekEngine {
    fetcher: Arc<HttpFetcher>,
}

impl MojeekEngine {
    /// Create a new Mojeek engine with the given HTTP fetcher.
    pub fn new(fetcher: Arc<HttpFetcher>) -> Self {
        Self { fetcher }
    }

    fn select_result(&self) -> Selector {
        Selector::parse(".results-standard .result").expect("valid selector")
    }

    fn select_title_link(&self) -> Selector {
        Selector::parse(".title a").expect("valid selector")
    }

    fn select_snippet(&self) -> Selector {
        Selector::parse(".s").expect("valid selector")
    }
}

impl Engine for MojeekEngine {
    fn name(&self) -> &str {
        "mojeek"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Web]
    }

    fn description(&self) -> &str {
        "Mojeek HTML search (independent index)"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        let encoded_query = urlencoding::encode(query);
        let count = max_results.clamp(1, 50);
        let url = format!(
            "https://www.mojeek.com/search?q={}&fmt=html&count={}",
            encoded_query, count
        );
        url
    }

    fn parse(&self, html: &str) -> Vec<SearchResult> {
        let document = Html::parse_document(html);
        let mut results = Vec::new();

        let result_selector = self.select_result();
        let title_link_selector = self.select_title_link();
        let snippet_selector = self.select_snippet();

        for (rank, result_elem) in document.select(&result_selector).enumerate() {
            // Extract title and URL from .title a
            let title_link = match result_elem.select(&title_link_selector).next() {
                Some(elem) => elem,
                None => continue,
            };

            let title = title_link.text().collect::<String>().trim().to_string();
            let link = title_link.value().attr("href").unwrap_or("").to_string();

            if title.is_empty() || link.is_empty() {
                continue;
            }

            // Extract snippet from .s
            let snippet = result_elem
                .select(&snippet_selector)
                .next()
                .map(|e| e.text().collect::<String>().trim().to_string())
                .unwrap_or_default();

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
    fn test_parse_mojeek_fixture_page1() {
        let html = include_str!("../../tests/fixtures/mojeek/results_page_1.html");
        let fetcher = test_fetcher();
        let engine = MojeekEngine::new(fetcher);
        let results = engine.parse(html);

        assert!(
            results.len() >= 5,
            "expected at least 5 results, got {}",
            results.len()
        );

        for result in &results {
            assert!(!result.title.is_empty(), "title should not be empty");
            assert!(!result.url.is_empty(), "url should not be empty");
            assert_eq!(result.engine, "mojeek");
            assert!(result.rank > 0);
            assert_eq!(result.category, Some(SearchCategory::Web));
        }

        // Check first result content
        assert!(results[0].title.contains("Rust"));
        assert!(results[0].url.contains("rust-lang"));
    }

    #[test]
    fn test_parse_mojeek_fixture_page2() {
        let html = include_str!("../../tests/fixtures/mojeek/results_page_2.html");
        let fetcher = test_fetcher();
        let engine = MojeekEngine::new(fetcher);
        let results = engine.parse(html);

        assert!(
            results.len() >= 5,
            "expected at least 5 results, got {}",
            results.len()
        );

        for result in &results {
            assert!(!result.title.is_empty());
            assert!(!result.url.is_empty());
            assert_eq!(result.engine, "mojeek");
        }
    }

    #[test]
    fn test_parse_empty_html() {
        let html = "<html><body></body></html>";
        let fetcher = test_fetcher();
        let engine = MojeekEngine::new(fetcher);
        let results = engine.parse(html);
        assert!(results.is_empty());
    }

    #[test]
    fn test_parse_malformed_html() {
        let html = "<div class=\"results-standard\"><div class=\"result\"><h3 class=\"title\"><a href=\"\">Incomplete";
        let fetcher = test_fetcher();
        let engine = MojeekEngine::new(fetcher);
        let results = engine.parse(html);
        assert!(results.is_empty() || results.iter().all(|r| !r.title.is_empty()));
    }

    #[test]
    fn test_build_url_encodes_query() {
        let fetcher = test_fetcher();
        let engine = MojeekEngine::new(fetcher);
        let url = engine.build_url("rust programming", 10, None);
        assert!(url.contains("rust+programming") || url.contains("rust%20programming"));
        assert!(url.contains("www.mojeek.com/search"));
        assert!(url.contains("fmt=html"));
    }
}
