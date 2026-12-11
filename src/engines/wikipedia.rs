//! Wikipedia search engine implementation.
//! Uses the MediaWiki action API (`list=search`) at th.wikipedia.org for
//! Thai queries and en.wikipedia.org otherwise.

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::{Engine, SearchResult, engine_parse_error, query_locale};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use scraper::Html;
use serde_json::Value;
use std::sync::Arc;

/// Wikipedia article search using the MediaWiki API.
#[derive(Debug, Clone)]
pub struct WikipediaEngine {
    fetcher: Arc<HttpFetcher>,
}

impl WikipediaEngine {
    /// Create a new Wikipedia engine with the given HTTP fetcher.
    pub fn new(fetcher: Arc<HttpFetcher>) -> Self {
        Self { fetcher }
    }

    fn parse_with_locale(
        &self,
        payload: &str,
        locale: &str,
    ) -> Result<Vec<SearchResult>, AppError> {
        // Ok(empty) only for a well-formed `query.search` array with no
        // entries; malformed JSON or a missing/non-array `query.search`
        // (including MediaWiki error envelopes) is Err.
        let value: Value = serde_json::from_str(payload)
            .map_err(|e| engine_parse_error(self.name(), format!("invalid JSON: {e}")))?;
        let items = value
            .get("query")
            .and_then(|query| query.get("search"))
            .and_then(Value::as_array)
            .ok_or_else(|| {
                engine_parse_error(self.name(), "missing query.search array in response")
            })?;

        let mut results = Vec::new();
        for item in items {
            let Some(raw_title) = item.get("title").and_then(Value::as_str) else {
                continue;
            };
            let title = collapse_whitespace(raw_title);
            if title.is_empty() {
                continue;
            }

            let snippet = item
                .get("snippet")
                .and_then(Value::as_str)
                .map(strip_markup)
                .unwrap_or_default();
            let published = item
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339);

            results.push(SearchResult {
                url: article_url_for_locale(&title, locale),
                title,
                snippet,
                engine: self.name().to_string(),
                rank: results.len() + 1,
                category: Some(SearchCategory::Reference),
                published,
            });
        }

        Ok(results)
    }
}

/// Collapse runs of whitespace into single spaces and trim the ends.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strip HTML tags from a MediaWiki snippet, keeping the text and entities.
fn strip_markup(fragment: &str) -> String {
    let document = Html::parse_fragment(fragment);
    let text = document.root_element().text().collect::<String>();
    collapse_whitespace(&text)
}

/// Parse an RFC 3339 timestamp into UTC.
fn parse_rfc3339(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Build the canonical article URL for a page title on `locale`'s host.
fn article_url_for_locale(title: &str, locale: &str) -> String {
    let slug = title.replace(' ', "_");
    format!(
        "https://{locale}.wikipedia.org/wiki/{}",
        urlencoding::encode(&slug)
    )
}

impl Engine for WikipediaEngine {
    fn name(&self) -> &str {
        "wikipedia"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Reference]
    }

    fn description(&self) -> &str {
        "Wikipedia article search (MediaWiki API)"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        let limit = max_results.clamp(1, 50);
        let locale = query_locale(query);
        format!(
            "https://{locale}.wikipedia.org/w/api.php?action=query&list=search&srsearch={}&format=json&srlimit={}&srprop=snippet|timestamp",
            urlencoding::encode(query),
            limit
        )
    }

    fn parse(&self, payload: &str) -> Result<Vec<SearchResult>, AppError> {
        self.parse_with_locale(payload, "en")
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
            let mut results = self.parse_with_locale(&response, query_locale(query))?;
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
    use reqwest::Client;

    fn test_engine() -> WikipediaEngine {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        let fetcher = Arc::new(HttpFetcher::new(client, &AppConfig::default()));
        WikipediaEngine::new(fetcher)
    }

    #[test]
    fn test_parse_wikipedia_fixture() {
        let engine = test_engine();
        let payload = include_str!("../../tests/fixtures/wikipedia/search.json");
        let results = engine
            .parse(payload)
            .expect("structurally valid payload parses");

        assert!(
            results.len() >= 3,
            "expected at least 3 results, got {}",
            results.len()
        );

        for (index, result) in results.iter().enumerate() {
            assert!(!result.title.is_empty(), "title should not be empty");
            assert!(!result.url.is_empty(), "url should not be empty");
            assert!(
                result.url.starts_with("https://en.wikipedia.org/wiki/"),
                "unexpected url: {}",
                result.url
            );
            assert_eq!(result.engine, "wikipedia");
            assert_eq!(result.rank, index + 1);
            assert_eq!(result.category, Some(SearchCategory::Reference));
            assert!(
                !result.snippet.contains('<') && !result.snippet.contains("span"),
                "snippet should be plain text, got {:?}",
                result.snippet
            );
        }

        assert_eq!(results[0].title, "Rust (programming language)");
        assert_eq!(
            results[0].url,
            "https://en.wikipedia.org/wiki/Rust_%28programming_language%29"
        );
        assert!(results[0].published.is_some());
    }

    #[test]
    fn test_parse_wikipedia_empty_response() {
        let engine = test_engine();
        // A well-formed empty `query.search` array is Ok(empty); a missing
        // or non-array `query.search` (including MediaWiki error
        // envelopes) is Err.
        assert!(
            engine
                .parse("{\"query\":{\"search\":[]}}")
                .expect("valid empty search parses")
                .is_empty()
        );
        for payload in ["", "{}", "{\"query\":{}}", "{\"error\":{\"code\":\"x\"}}"] {
            let err = engine.parse(payload).expect_err("payload must be Err");
            assert!(
                matches!(&err, AppError::EngineError { engine, .. } if engine.as_str() == "wikipedia"),
                "payload {payload:?} must name the wikipedia engine, got {err:?}"
            );
        }
    }

    #[test]
    fn test_build_url_wikipedia_encodes_query() {
        let engine = test_engine();
        let url = engine.build_url("rust programming", 5, None);
        assert!(url.contains("en.wikipedia.org/w/api.php"));
        assert!(url.contains("action=query"));
        assert!(url.contains("list=search"));
        assert!(url.contains("srsearch=rust%20programming"));
        assert!(url.contains("format=json"));
        assert!(url.contains("srlimit=5"));
        assert!(url.contains("srprop=snippet|timestamp"));
    }

    #[test]
    fn test_build_url_wikipedia_thai_and_mixed_queries_use_th_host() {
        let engine = test_engine();
        for query in ["ภาษาไทย", "rust ภาษาไทย programming"] {
            let url = engine.build_url(query, 5, None);
            assert!(
                url.contains("th.wikipedia.org/w/api.php"),
                "thai/mixed query {query:?} must use th host: {url}"
            );
            assert!(
                !url.contains("en.wikipedia.org"),
                "thai/mixed query {query:?} must not use en host: {url}"
            );
        }
    }

    #[test]
    fn test_parse_with_locale_thai_search_result_urls_use_th_host() {
        let engine = test_engine();
        let payload = "{\"query\":{\"search\":[{\"title\":\"ภาษาไทย\",\"snippet\":\"บทความไทย\",\"timestamp\":\"2024-01-15T09:30:00Z\"}]}}";
        let thai_locale = query_locale("ค้นหาภาษาไทย");
        let results = engine
            .parse_with_locale(payload, thai_locale)
            .expect("structurally valid payload parses");
        assert_eq!(results.len(), 1);
        assert!(
            results[0].url.starts_with("https://th.wikipedia.org/wiki/"),
            "thai search result url must use th host: {}",
            results[0].url
        );

        let english_results = engine.parse(payload).expect("trait parse still parses");
        assert!(
            english_results[0]
                .url
                .starts_with("https://en.wikipedia.org/wiki/"),
            "trait parse default must stay english: {}",
            english_results[0].url
        );
    }

    #[test]
    fn test_parse_wikipedia_malformed() {
        let engine = test_engine();
        assert!(engine.parse("{\"query\": [").is_err());
        assert!(
            engine
                .parse("{\"query\":{\"search\":\"not-an-array\"}}")
                .is_err()
        );
        assert!(engine.parse("[]").is_err());

        let partial = engine
            .parse(
                "{\"query\":{\"search\":[{\"title\":\"Rust\"},{\"snippet\":\"no title here\"}]}}",
            )
            .expect("structurally valid payload parses");
        assert_eq!(partial.len(), 1);
        assert!(partial.iter().all(|r| !r.title.is_empty()));
        assert!(partial.iter().all(|r| !r.url.is_empty()));
        assert!(partial.iter().all(|r| r.rank >= 1));
    }
}
