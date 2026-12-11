//! GDELT search engine implementation.
//! Uses the public DOC 2.0 API in `artlist` mode, which returns global news
//! articles as JSON.

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::{Engine, SearchResult, engine_parse_error};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use chrono::{DateTime, NaiveDateTime, Utc};
use futures::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// GDELT global news search.
#[derive(Debug, Clone)]
pub struct GdeltEngine {
    fetcher: Arc<HttpFetcher>,
}

impl GdeltEngine {
    /// Create a new GDELT engine with the given HTTP fetcher.
    pub fn new(fetcher: Arc<HttpFetcher>) -> Self {
        Self { fetcher }
    }
}

/// Collapse runs of whitespace into single spaces and trim the ends.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Non-empty, whitespace-collapsed string value of a JSON field.
fn string_field(value: &Value, field: &str) -> Option<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(collapse_whitespace)
        .filter(|text| !text.is_empty())
}

/// Snippet composed of the article `domain` and `language` when present,
/// joined with ` · `.
fn article_snippet(item: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(domain) = string_field(item, "domain") {
        parts.push(domain);
    }
    if let Some(language) = string_field(item, "language") {
        parts.push(language);
    }
    parts.join(" · ")
}

/// Parse a GDELT `seendate` (`YYYYMMDDTHHMMSSZ`) into UTC.
fn parse_seendate(value: &str) -> Option<DateTime<Utc>> {
    let value = value.trim();
    NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%SZ")
        .or_else(|_| NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S"))
        .ok()
        .map(|datetime| datetime.and_utc())
}

impl Engine for GdeltEngine {
    fn name(&self) -> &str {
        "gdelt"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::News]
    }

    fn description(&self) -> &str {
        "GDELT global news search"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        let maxrecords = max_results.clamp(1, 50);
        format!(
            "https://api.gdeltproject.org/api/v2/doc/doc?query={}&mode=artlist&maxrecords={}&format=json&sort=relevancetimesc",
            urlencoding::encode(query),
            maxrecords
        )
    }

    fn parse(&self, payload: &str) -> Result<Vec<SearchResult>, AppError> {
        // Ok(empty) only for a well-formed `articles` array with no entries;
        // malformed JSON or a missing/non-array `articles` is Err.
        let value: Value = serde_json::from_str(payload)
            .map_err(|e| engine_parse_error(self.name(), format!("invalid JSON: {e}")))?;
        let items = value
            .get("articles")
            .and_then(Value::as_array)
            .ok_or_else(|| engine_parse_error(self.name(), "missing articles array in response"))?;

        let mut results = Vec::new();
        for item in items {
            let (Some(title), Some(url)) = (string_field(item, "title"), string_field(item, "url"))
            else {
                continue;
            };

            results.push(SearchResult {
                title,
                url,
                snippet: article_snippet(item),
                engine: self.name().to_string(),
                rank: results.len() + 1,
                category: Some(SearchCategory::News),
                published: string_field(item, "seendate").and_then(|raw| parse_seendate(&raw)),
            });
        }

        Ok(results)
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
    use reqwest::Client;

    fn test_engine() -> GdeltEngine {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        let fetcher = Arc::new(HttpFetcher::new(client, &AppConfig::default()));
        GdeltEngine::new(fetcher)
    }

    #[test]
    fn test_parse_gdelt_fixture() {
        let engine = test_engine();
        let payload = include_str!("../../tests/fixtures/gdelt/articles.json");
        let results = engine.parse(payload).expect("fixture parses");

        assert_eq!(engine.name(), "gdelt");
        assert_eq!(engine.description(), "GDELT global news search");
        assert_eq!(engine.categories(), vec![SearchCategory::News]);

        assert!(
            results.len() >= 3,
            "expected at least 3 results, got {}",
            results.len()
        );

        for (index, result) in results.iter().enumerate() {
            assert!(!result.title.is_empty(), "title should not be empty");
            assert!(!result.url.is_empty(), "url should not be empty");
            assert_eq!(result.engine, "gdelt");
            assert_eq!(result.rank, index + 1);
            assert_eq!(result.category, Some(SearchCategory::News));
        }

        assert_eq!(
            results[0].title,
            "Rust adoption grows in systems programming"
        );
        assert_eq!(results[0].url, "https://www.bbc.co.uk/news/tech-12345678");
        assert_eq!(results[0].snippet, "bbc.co.uk · English");
        assert_eq!(
            results[0]
                .published
                .map(|date| date.format("%Y-%m-%d %H:%M:%S").to_string()),
            Some("2024-01-15 09:30:00".to_string())
        );

        assert_eq!(results[1].title, "การค้นหาข้อมูลด้วยปัญญาประดิษฐ์เติบโตต่อเนื่อง");
        assert_eq!(results[1].snippet, "thairath.co.th · Thai");
        assert_eq!(
            results[1]
                .published
                .map(|date| date.format("%Y-%m-%d %H:%M:%S").to_string()),
            Some("2024-02-01 12:00:00".to_string())
        );

        assert_eq!(results[2].title, "Study links sleep and memory");
        assert_eq!(results[2].snippet, "English");
        assert!(results[2].published.is_none());

        assert_eq!(results[3].title, "Markets steady amid uncertainty");
        assert_eq!(results[3].snippet, "example.com");
        assert!(
            results[3].published.is_none(),
            "an unparseable seendate should leave published empty"
        );
    }

    #[test]
    fn test_parse_gdelt_empty_response() {
        let engine = test_engine();
        // A well-formed empty `articles` array is Ok(empty); a missing or
        // non-array `articles` (including null and wrong top-level shapes)
        // is Err.
        assert!(
            engine
                .parse("{\"articles\":[]}")
                .expect("valid empty articles parses")
                .is_empty()
        );
        for payload in [
            "",
            "{}",
            "[]",
            "{\"articles\":null}",
            "{\"articles\":\"nope\"}",
        ] {
            let err = engine.parse(payload).expect_err("payload must be Err");
            assert!(
                matches!(&err, AppError::EngineError { engine, .. } if engine.as_str() == "gdelt"),
                "payload {payload:?} must name the gdelt engine, got {err:?}"
            );
        }
    }

    #[test]
    fn test_build_url_gdelt_encodes_query() {
        let engine = test_engine();
        let url = engine.build_url("rust programming", 5, None);
        assert!(
            url.starts_with("https://api.gdeltproject.org/api/v2/doc/doc?"),
            "url: {url}"
        );
        assert!(url.contains("query=rust%20programming"), "url: {url}");
        assert!(url.contains("mode=artlist"), "url: {url}");
        assert!(url.contains("maxrecords=5"), "url: {url}");
        assert!(url.contains("format=json"), "url: {url}");
        assert!(url.contains("sort=relevancetimesc"), "url: {url}");
        let parsed = url::Url::parse(&url).expect("built URL parses");
        assert_eq!(
            parsed
                .query_pairs()
                .find(|(key, _)| key == "sort")
                .map(|(_, value)| value.into_owned()),
            Some("relevancetimesc".to_string()),
            "url: {url}"
        );

        let special = engine.build_url("a&b=c d", 0, None);
        assert!(special.contains("query=a%26b%3Dc%20d"), "url: {special}");
        assert!(special.contains("maxrecords=1"), "url: {special}");
    }

    #[test]
    fn test_parse_gdelt_malformed() {
        let engine = test_engine();
        assert!(engine.parse("{\"articles\":[").is_err());
        assert!(engine.parse("not json at all").is_err());

        let title_only = engine
            .parse("{\"articles\":[{\"title\":\"Only a title\"}]}")
            .expect("structurally valid payload parses");
        assert!(
            title_only.is_empty(),
            "items without a URL should be skipped"
        );

        let partial = engine
            .parse(
                "{\"articles\":[{\"title\":\"Partial\",\"url\":\"https://example.com/p\",\"seendate\":\"20240115T093000\"}]}",
            )
            .expect("structurally valid payload parses");
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].title, "Partial");
        assert_eq!(partial[0].url, "https://example.com/p");
        assert!(partial[0].snippet.is_empty());
        assert_eq!(
            partial[0]
                .published
                .map(|date| date.format("%Y-%m-%d %H:%M:%S").to_string()),
            Some("2024-01-15 09:30:00".to_string()),
            "seendate without the trailing Z should still parse"
        );

        let bad_date = engine
            .parse(
                "{\"articles\":[{\"title\":\"Bad date\",\"url\":\"https://example.com/b\",\"seendate\":\"2024-01-15\"}]}",
            )
            .expect("structurally valid payload parses");
        assert_eq!(bad_date.len(), 1);
        assert_eq!(bad_date[0].title, "Bad date");
        assert!(bad_date[0].published.is_none());
    }
}
