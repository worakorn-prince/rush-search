//! Mojeek search engine implementation.
//! Uses www.mojeek.com/search for HTML scraping.

#![allow(unused_imports)]

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::SearchResult;
use crate::engines::base::{Engine, engine_parse_error, normalize_url};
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

    fn parse(&self, html: &str) -> Result<Vec<SearchResult>, AppError> {
        // Ok(empty) criteria (TASK-061): the results page structure is
        // present (`.results-standard` container) or the page carries a
        // known no-results message, but no result entries were extracted.
        // Err criteria: CAPTCHA/blocked markers, or neither results nor
        // any page/no-results marker (blocked page, changed structure,
        // blank document) — unreadable, not an empty success.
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

        if !results.is_empty() {
            return Ok(results);
        }
        let page_text = document
            .root_element()
            .text()
            .collect::<String>()
            .to_ascii_lowercase();
        const BLOCKED_MARKERS: [&str; 3] = ["captcha", "403 forbidden", "access denied"];
        if BLOCKED_MARKERS.iter().any(|m| page_text.contains(m)) {
            return Err(engine_parse_error(
                self.name(),
                "blocked or CAPTCHA page (no results readable)",
            ));
        }
        let has_results_container = document
            .select(&Selector::parse(".results-standard").expect("valid selector"))
            .next()
            .is_some();
        if has_results_container || page_text.contains("no results") {
            return Ok(results);
        }
        Err(engine_parse_error(
            self.name(),
            "no Mojeek results or recognizable page structure found",
        ))
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
        filters: Option<&'a SearchFilters>,
    ) -> BoxFuture<'a, Result<Vec<SearchResult>, AppError>> {
        Box::pin(async move {
            let url = self.build_url(query, max_results, filters);
            let response = self.fetcher.fetch_engine_text(&url).await?;
            let mut results = self.parse(&response)?;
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
        let results = engine.parse(html).expect("fixture page parses");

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
        let results = engine.parse(html).expect("fixture page parses");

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
        // A blank document carries neither results nor page structure:
        // unreadable (Err), not a successful empty answer.
        let html = "<html><body></body></html>";
        let fetcher = test_fetcher();
        let engine = MojeekEngine::new(fetcher);
        let err = engine.parse(html).expect_err("blank page must be Err");
        assert!(matches!(err, AppError::EngineError { engine, .. } if engine == "mojeek"));
    }

    #[test]
    fn test_parse_malformed_html() {
        // The `.results-standard` page structure is present but the only
        // entry is incomplete (empty href) and gets skipped per-item:
        // a genuine empty page, Ok(empty).
        let html = "<div class=\"results-standard\"><div class=\"result\"><h3 class=\"title\"><a href=\"\">Incomplete";
        let fetcher = test_fetcher();
        let engine = MojeekEngine::new(fetcher);
        assert!(
            engine
                .parse(html)
                .expect("page structure present parses")
                .is_empty()
        );
    }

    #[test]
    fn test_parse_captcha_page_is_err() {
        let html = "<html><body><h1>403 Forbidden</h1>\
                    <p>Access denied. Please complete the CAPTCHA.</p></body></html>";
        let fetcher = test_fetcher();
        let engine = MojeekEngine::new(fetcher);
        let err = engine.parse(html).expect_err("blocked page must be Err");
        assert!(matches!(err, AppError::EngineError { engine, .. } if engine == "mojeek"));
    }

    #[test]
    fn test_parse_no_results_page_is_ok_empty() {
        let fetcher = test_fetcher();
        let engine = MojeekEngine::new(fetcher);
        // Known no-results message inside the page structure.
        let with_message = "<html><body><div class=\"results-standard\">\
            <p>No results found for zzzzqqqq</p></div></body></html>";
        assert!(
            engine
                .parse(with_message)
                .expect("genuine no-results page parses")
                .is_empty()
        );
        // Bare page structure with no entries is also a genuine empty.
        let bare_structure = "<html><body><div class=\"results-standard\"></div></body></html>";
        assert!(
            engine
                .parse(bare_structure)
                .expect("empty results structure parses")
                .is_empty()
        );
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
