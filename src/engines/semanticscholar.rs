//! Semantic Scholar search engine implementation.
//! Uses the public Graph API `/paper/search`, which returns scholarly
//! metadata as JSON.

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::{Engine, SearchResult, engine_parse_error};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use chrono::{DateTime, NaiveDate, Utc};
use futures::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// Maximum number of characters kept in a result snippet.
const SNIPPET_MAX_CHARS: usize = 300;

/// Semantic Scholar academic paper search.
#[derive(Debug, Clone)]
pub struct SemanticScholarEngine {
    fetcher: Arc<HttpFetcher>,
}

impl SemanticScholarEngine {
    /// Create a new Semantic Scholar engine with the given HTTP fetcher.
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

/// Resolve the paper URL: open-access PDF first, then the canonical
/// Semantic Scholar URL, then a DOI link built from `externalIds.DOI`.
fn paper_url(item: &Value) -> Option<String> {
    if let Some(pdf_url) = item
        .get("openAccessPdf")
        .and_then(|pdf| pdf.get("url"))
        .and_then(Value::as_str)
        .map(collapse_whitespace)
        .filter(|url| !url.is_empty())
    {
        return Some(pdf_url);
    }
    if let Some(url) = string_field(item, "url") {
        return Some(url);
    }
    let doi = item
        .get("externalIds")
        .and_then(|ids| ids.get("DOI"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|doi| !doi.is_empty())?;
    let doi = doi
        .strip_prefix("https://doi.org/")
        .or_else(|| doi.strip_prefix("http://doi.org/"))
        .unwrap_or(doi);
    Some(format!("https://doi.org/{doi}"))
}

/// Snippet from `abstract`, falling back to `tldr.text`, truncated to about
/// [`SNIPPET_MAX_CHARS`] characters (appending `…` when cut).
fn paper_snippet(item: &Value) -> String {
    let text = string_field(item, "abstract")
        .or_else(|| {
            item.get("tldr")
                .and_then(|tldr| tldr.get("text"))
                .and_then(Value::as_str)
                .map(collapse_whitespace)
                .filter(|text| !text.is_empty())
        })
        .unwrap_or_default();
    if text.chars().count() <= SNIPPET_MAX_CHARS {
        return text;
    }
    let mut out: String = text.chars().take(SNIPPET_MAX_CHARS).collect();
    out.push('…');
    out
}

/// Parse `year` into UTC midnight on 1 January of that year.
fn parse_year(item: &Value) -> Option<DateTime<Utc>> {
    let year = i32::try_from(item.get("year")?.as_i64()?).ok()?;
    NaiveDate::from_ymd_opt(year, 1, 1)?
        .and_hms_opt(0, 0, 0)
        .map(|datetime| datetime.and_utc())
}

impl Engine for SemanticScholarEngine {
    fn name(&self) -> &str {
        "semanticscholar"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Academic]
    }

    fn description(&self) -> &str {
        "Semantic Scholar academic paper search"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        let limit = max_results.clamp(1, 50);
        format!(
            "https://api.semanticscholar.org/graph/v1/paper/search?query={}&limit={}&fields=title,abstract,url,year,externalIds,openAccessPdf,tldr",
            urlencoding::encode(query),
            limit
        )
    }

    fn parse(&self, payload: &str) -> Result<Vec<SearchResult>, AppError> {
        // Ok(empty) only for a well-formed `data` array with no entries;
        // malformed JSON or a missing/non-array `data` is Err.
        let value: Value = serde_json::from_str(payload)
            .map_err(|e| engine_parse_error(self.name(), format!("invalid JSON: {e}")))?;
        let items = value
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| engine_parse_error(self.name(), "missing data array in response"))?;

        let mut results = Vec::new();
        for item in items {
            let (Some(title), Some(url)) = (string_field(item, "title"), paper_url(item)) else {
                continue;
            };

            results.push(SearchResult {
                title,
                url,
                snippet: paper_snippet(item),
                engine: self.name().to_string(),
                rank: results.len() + 1,
                category: Some(SearchCategory::Academic),
                published: parse_year(item),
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

    fn test_engine() -> SemanticScholarEngine {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        let fetcher = Arc::new(HttpFetcher::new(client, &AppConfig::default()));
        SemanticScholarEngine::new(fetcher)
    }

    #[test]
    fn test_parse_semanticscholar_fixture() {
        let engine = test_engine();
        let payload = include_str!("../../tests/fixtures/semanticscholar/search.json");
        let results = engine.parse(payload).expect("fixture parses");

        assert_eq!(engine.name(), "semanticscholar");
        assert_eq!(
            engine.description(),
            "Semantic Scholar academic paper search"
        );
        assert_eq!(engine.categories(), vec![SearchCategory::Academic]);

        assert!(
            results.len() >= 3,
            "expected at least 3 results, got {}",
            results.len()
        );

        for (index, result) in results.iter().enumerate() {
            assert!(!result.title.is_empty(), "title should not be empty");
            assert!(!result.url.is_empty(), "url should not be empty");
            assert!(!result.snippet.is_empty(), "snippet should not be empty");
            assert_eq!(result.engine, "semanticscholar");
            assert_eq!(result.rank, index + 1);
            assert_eq!(result.category, Some(SearchCategory::Academic));
        }

        assert_eq!(results[0].title, "Deep Learning for Memory-Safe Systems");
        assert_eq!(
            results[0].url, "https://arxiv.org/pdf/2301.00001",
            "openAccessPdf.url should win over url and DOI"
        );
        assert!(
            results[0]
                .snippet
                .contains("borrow checking and ownership."),
            "snippet: {}",
            results[0].snippet
        );
        assert!(
            !results[0].snippet.contains("  "),
            "snippet whitespace should be collapsed: {}",
            results[0].snippet
        );
        assert_eq!(
            results[0]
                .published
                .map(|date| date.format("%Y-%m-%d").to_string()),
            Some("2023-01-01".to_string())
        );

        assert_eq!(
            results[1].title,
            "A Survey of Garbage-Free Memory Management"
        );
        assert_eq!(
            results[1].url, "https://www.semanticscholar.org/paper/bbb222",
            "url field should be used when no open-access PDF exists"
        );
        assert_eq!(
            results[1].snippet, "A survey of garbage-free memory management techniques.",
            "tldr.text should be used when abstract is missing"
        );
        assert_eq!(
            results[1]
                .published
                .map(|date| date.format("%Y-%m-%d").to_string()),
            Some("2020-01-01".to_string())
        );

        assert_eq!(results[2].title, "Verified Compilers for Safe Languages");
        assert_eq!(results[2].url, "https://doi.org/10.1000/s2.study.3");
        assert!(
            results[2].snippet.starts_with("This paper presents"),
            "snippet: {}",
            results[2].snippet
        );
        assert!(
            results[2].snippet.ends_with('…'),
            "long abstract should be truncated with an ellipsis: {}",
            results[2].snippet
        );
        assert!(results[2].snippet.chars().count() <= SNIPPET_MAX_CHARS + 1);
        assert!(
            results[2].published.is_none(),
            "missing year should leave published empty"
        );
    }

    #[test]
    fn test_parse_semanticscholar_empty_response() {
        let engine = test_engine();
        // A well-formed empty `data` array is Ok(empty); a missing or
        // non-array `data` (including null and wrong top-level shapes) is Err.
        assert!(
            engine
                .parse("{\"data\":[]}")
                .expect("valid empty data parses")
                .is_empty()
        );
        for payload in ["", "{}", "[]", "{\"data\":null}", "{\"data\":\"nope\"}"] {
            let err = engine.parse(payload).expect_err("payload must be Err");
            assert!(
                matches!(&err, AppError::EngineError { engine, .. } if engine.as_str() == "semanticscholar"),
                "payload {payload:?} must name the semanticscholar engine, got {err:?}"
            );
        }
    }

    #[test]
    fn test_build_url_semanticscholar_encodes_query() {
        let engine = test_engine();
        let url = engine.build_url("rust programming", 5, None);
        assert!(
            url.starts_with("https://api.semanticscholar.org/graph/v1/paper/search?"),
            "url: {url}"
        );
        assert!(url.contains("query=rust%20programming"), "url: {url}");
        assert!(url.contains("limit=5"), "url: {url}");
        assert!(
            url.contains("fields=title,abstract,url,year,externalIds,openAccessPdf,tldr"),
            "url: {url}"
        );

        let special = engine.build_url("a&b=c d", 0, None);
        assert!(special.contains("query=a%26b%3Dc%20d"), "url: {special}");
        assert!(special.contains("limit=1"), "url: {special}");
    }

    #[test]
    fn test_parse_semanticscholar_malformed() {
        let engine = test_engine();
        assert!(engine.parse("{\"data\":[").is_err());
        assert!(engine.parse("not json at all").is_err());

        let title_only = engine
            .parse("{\"data\":[{\"title\":\"Only a title\"}]}")
            .expect("structurally valid payload parses");
        assert!(
            title_only.is_empty(),
            "items without any URL source should be skipped"
        );

        let partial = engine
            .parse(
                "{\"data\":[{\"title\":\"Partial\",\"url\":\"https://example.com/p\",\"year\":\"2023\"}]}",
            )
            .expect("structurally valid payload parses");
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].title, "Partial");
        assert_eq!(partial[0].url, "https://example.com/p");
        assert!(partial[0].snippet.is_empty());
        assert!(
            partial[0].published.is_none(),
            "a non-numeric year should leave published empty"
        );

        let bad_year = engine
            .parse(
                "{\"data\":[{\"title\":\"Bad year\",\"url\":\"https://example.com/b\",\"year\":999999999}]}",
            )
            .expect("structurally valid payload parses");
        assert_eq!(bad_year.len(), 1);
        assert!(bad_year[0].published.is_none());
    }
}
