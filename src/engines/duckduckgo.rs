//! DuckDuckGo HTML search engine implementation.
//! Uses the HTML endpoint at html.duckduckgo.com/html/ for JS-free scraping.

#![allow(unused_imports)]

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::SearchResult;
use crate::engines::base::{Engine, unwrap_redirect_url};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use futures::future::BoxFuture;
use scraper::{Html, Selector};
use std::sync::Arc;

/// Base of the HTML endpoint, used to resolve relative result hrefs.
const DUCKDUCKGO_BASE_URL: &str = "https://html.duckduckgo.com/html/";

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
        _max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        let encoded_query = urlencoding::encode(query);
        format!(
            "https://html.duckduckgo.com/html/?q={}&kl=us-en&df=",
            encoded_query
        )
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

            // Resolve relative hrefs and unwrap /l/?uddg= redirects,
            // then normalize for dedup.
            let normalized_url = unwrap_redirect_url(&link, DUCKDUCKGO_BASE_URL);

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

    #[test]
    fn test_build_url_never_sends_s_param() {
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        for max_results in [1usize, 10, 50] {
            let url = engine.build_url("rust & c++ lang?", max_results, None);
            let parsed = url::Url::parse(&url).expect("build_url must produce a valid URL");
            let pairs: Vec<(String, String)> = parsed
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            assert!(
                pairs.iter().all(|(key, _)| key != "s"),
                "built URL must not carry an offset parameter: {url}"
            );
            let q = pairs
                .iter()
                .find(|(key, _)| key == "q")
                .map(|(_, value)| value.as_str());
            assert_eq!(q, Some("rust & c++ lang?"));
            assert_eq!(
                pairs
                    .iter()
                    .find(|(key, _)| key == "kl")
                    .map(|(_, value)| value.as_str()),
                Some("us-en")
            );
        }
    }

    #[test]
    fn test_parse_unwraps_redirect_hrefs() {
        let html = r#"
            <div class="result">
              <h2 class="result__title"><a href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa%3Fx%3D1&amp;rut=abc123">Protocol Relative</a></h2>
              <a class="result__snippet" href="https://example.com/">Snippet one</a>
            </div>
            <div class="result">
              <h2 class="result__title"><a href="https://duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2Fb&amp;rut=def456">Full Redirect</a></h2>
              <a class="result__snippet" href="https://example.org/">Snippet two</a>
            </div>
            <div class="result">
              <h2 class="result__title"><a href="https://example.net/direct?utm_source=test">Direct Link</a></h2>
              <a class="result__snippet" href="https://example.net/">Snippet three</a>
            </div>
            <div class="result">
              <h2 class="result__title"><a href="/l/?uddg=https%3A%2F%2Fexample.net%2Frel">Relative Redirect</a></h2>
              <a class="result__snippet" href="https://example.net/">Snippet four</a>
            </div>
        "#;
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let results = engine.parse(html);
        assert_eq!(results.len(), 4);
        assert_eq!(results[0].url, "https://example.com/a?x=1");
        assert_eq!(results[1].url, "https://example.org/b");
        assert_eq!(results[2].url, "https://example.net/direct");
        assert_eq!(results[3].url, "https://example.net/rel");
    }

    #[test]
    fn test_parse_bad_uddg_falls_back_safely() {
        let html = r#"
            <div class="result">
              <h2 class="result__title"><a href="//duckduckgo.com/l/?uddg=javascript%3Aalert(1)&amp;rut=x">Bad Target</a></h2>
              <a class="result__snippet" href="https://example.com/">Snippet</a>
            </div>
            <div class="result">
              <h2 class="result__title"><a href="/about">Relative Direct</a></h2>
              <a class="result__snippet" href="https://example.com/">Snippet</a>
            </div>
        "#;
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let results = engine.parse(html);
        assert_eq!(results.len(), 2);
        assert!(
            results[0].url.starts_with("https://duckduckgo.com/l/"),
            "unsafe uddg target must fall back to the absolute wrapper, got {}",
            results[0].url
        );
        assert!(!results[0].url.starts_with("//"));
        assert_eq!(results[1].url, "https://html.duckduckgo.com/about");
    }
}
