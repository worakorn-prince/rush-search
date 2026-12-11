//! OpenAlex search engine implementation.
//! Uses the public `/works` REST API, which returns scholarly works as JSON.

use crate::categories::{SearchCategory, SearchFilters, freshness_cutoff_date};
use crate::engines::base::{Engine, SearchResult, engine_parse_error};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use chrono::{DateTime, NaiveDate, Utc};
use futures::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// Fields requested via `select=`: every top-level field the parser reads
/// (`work_url`, title fallback, `publication_date`, snippet authors/year/
/// source). Nested objects are requested whole; only top-level trimming is
/// applied.
pub(crate) const OPENALEX_SELECT_FIELDS: &str =
    "id,doi,display_name,title,publication_date,publication_year,authorships,primary_location";

/// OpenAlex scholarly works search.
#[derive(Debug, Clone)]
pub struct OpenAlexEngine {
    fetcher: Arc<HttpFetcher>,
}

impl OpenAlexEngine {
    /// Create a new OpenAlex engine with the given HTTP fetcher.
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

/// Resolve the work URL from `doi` (prefixing raw DOIs) or fall back to `id`.
fn work_url(item: &Value) -> Option<String> {
    if let Some(doi) = string_field(item, "doi") {
        if doi.starts_with("http://") || doi.starts_with("https://") {
            return Some(doi);
        }
        return Some(format!("https://doi.org/{doi}"));
    }
    string_field(item, "id")
}

/// First two author display names.
fn author_names(item: &Value) -> Vec<String> {
    item.get("authorships")
        .and_then(Value::as_array)
        .map(|authorships| {
            authorships
                .iter()
                .filter_map(|authorship| {
                    authorship
                        .get("author")
                        .and_then(|author| author.get("display_name"))
                        .and_then(Value::as_str)
                })
                .map(collapse_whitespace)
                .filter(|name| !name.is_empty())
                .take(2)
                .collect()
        })
        .unwrap_or_default()
}

/// Compose `source · authors · year` from the fields OpenAlex provides.
fn work_snippet(item: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(source) = item
        .get("primary_location")
        .and_then(|location| location.get("source"))
        .and_then(|source| source.get("display_name"))
        .and_then(Value::as_str)
        .map(collapse_whitespace)
        .filter(|name| !name.is_empty())
    {
        parts.push(source);
    }

    let authors = author_names(item);
    if !authors.is_empty() {
        parts.push(authors.join(", "));
    }

    if let Some(year) = item.get("publication_year").and_then(Value::as_i64) {
        parts.push(year.to_string());
    }

    parts.join(" · ")
}

/// Parse a `YYYY-MM-DD` publication date into UTC midnight.
fn parse_publication_date(value: &str) -> Option<DateTime<Utc>> {
    NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|datetime| datetime.and_utc())
}

impl Engine for OpenAlexEngine {
    fn name(&self) -> &str {
        "openalex"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Academic]
    }

    fn description(&self) -> &str {
        "OpenAlex scholarly works search"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        filters: Option<&SearchFilters>,
    ) -> String {
        let per_page = max_results.clamp(1, 50);
        // `select=` restricts the payload to exactly what the parser reads
        // (id/doi/display_name/title/publication_date/publication_year/
        // authorships/primary_location) so large unused fields such as the
        // inverted-index abstract cannot push results past the byte cap.
        let freshness_filter = freshness_cutoff_date(filters)
            .map(|date| format!("&filter=from_publication_date:{date}"))
            .unwrap_or_default();
        format!(
            "https://api.openalex.org/works?search={}&per-page={}&select={}{}",
            urlencoding::encode(query),
            per_page,
            OPENALEX_SELECT_FIELDS,
            freshness_filter
        )
    }

    fn parse(&self, payload: &str) -> Result<Vec<SearchResult>, AppError> {
        // Ok(empty) only for a well-formed `results` array with no entries;
        // malformed JSON or a missing/non-array `results` is Err.
        let value: Value = serde_json::from_str(payload)
            .map_err(|e| engine_parse_error(self.name(), format!("invalid JSON: {e}")))?;
        let items = value
            .get("results")
            .and_then(Value::as_array)
            .ok_or_else(|| engine_parse_error(self.name(), "missing results array in response"))?;

        let mut results = Vec::new();
        for item in items {
            let url = work_url(item);
            let title = string_field(item, "display_name")
                .or_else(|| string_field(item, "title"))
                .or_else(|| url.clone());
            let (Some(title), Some(url)) = (title, url) else {
                continue;
            };

            let published = item
                .get("publication_date")
                .and_then(Value::as_str)
                .and_then(parse_publication_date);

            results.push(SearchResult {
                title,
                url,
                snippet: work_snippet(item),
                engine: self.name().to_string(),
                rank: results.len() + 1,
                category: Some(SearchCategory::Academic),
                published,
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

    fn test_engine() -> OpenAlexEngine {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        let fetcher = Arc::new(HttpFetcher::new(client, &AppConfig::default()));
        OpenAlexEngine::new(fetcher)
    }

    #[test]
    fn test_parse_openalex_fixture() {
        let engine = test_engine();
        let payload = include_str!("../../tests/fixtures/openalex/works.json");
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
            assert!(!result.snippet.is_empty(), "snippet should not be empty");
            assert_eq!(result.engine, "openalex");
            assert_eq!(result.rank, index + 1);
            assert_eq!(result.category, Some(SearchCategory::Academic));
        }

        assert_eq!(results[0].title, "Memory Safety Without Garbage Collection");
        assert_eq!(results[0].url, "https://doi.org/10.5555/openalex.study.1");
        assert!(results[0].snippet.contains("Journal of Systems"));
        assert!(results[0].snippet.contains("Ada Lovelace"));
        assert!(results[0].snippet.contains("Grace Hopper"));
        assert!(results[0].snippet.contains("2023"));
        assert!(
            !results[0].snippet.contains("Alan Kay"),
            "only the first two authors should be included"
        );
        assert!(results[0].published.is_some());

        assert_eq!(results[1].title, "Concurrent Data Structures Revisited");
        assert_eq!(results[1].url, "https://doi.org/10.5555/openalex.study.2");

        assert_eq!(
            results[2].url, "https://openalex.org/W1000000003",
            "works without a DOI should fall back to the OpenAlex id"
        );
        assert!(!results[2].snippet.is_empty());
    }

    #[test]
    fn test_parse_openalex_empty_response() {
        let engine = test_engine();
        // A well-formed empty `results` array is Ok(empty); a missing or
        // non-array `results` is Err.
        assert!(
            engine
                .parse("{\"results\":[]}")
                .expect("valid empty results parses")
                .is_empty()
        );
        for payload in ["", "{}", "[]", "{\"results\":\"nope\"}"] {
            let err = engine.parse(payload).expect_err("payload must be Err");
            assert!(
                matches!(&err, AppError::EngineError { engine, .. } if engine.as_str() == "openalex"),
                "payload {payload:?} must name the openalex engine, got {err:?}"
            );
        }
    }

    #[test]
    fn test_build_url_openalex_encodes_query() {
        let engine = test_engine();
        let url = engine.build_url("rust programming", 5, None);
        assert!(url.contains("https://api.openalex.org/works"));
        assert!(url.contains("search=rust%20programming"));
        assert!(url.contains("per-page=5"));
        // select= must cover every field the parser reads.
        assert!(url.contains(&format!("select={OPENALEX_SELECT_FIELDS}")));
        for field in [
            "id",
            "doi",
            "display_name",
            "title",
            "publication_date",
            "publication_year",
            "authorships",
            "primary_location",
        ] {
            assert!(
                OPENALEX_SELECT_FIELDS.split(',').any(|f| f == field),
                "select missing {field}"
            );
        }
    }

    #[test]
    fn test_build_url_openalex_freshness_pushdown() {
        let engine = test_engine();
        let no_filters = engine.build_url("rust programming", 5, None);
        assert!(
            !no_filters.contains("from_publication_date"),
            "{no_filters}"
        );
        let all = engine.build_url(
            "rust programming",
            5,
            Some(&SearchFilters {
                freshness: Some("ทั้งหมด".to_string()),
                ..Default::default()
            }),
        );
        assert!(!all.contains("from_publication_date"), "{all}");

        for (label, days) in [("วันนี้", 1i64), ("สัปดาห์นี้", 7), ("เดือนนี้", 30)]
        {
            let url = engine.build_url(
                "rust programming",
                5,
                Some(&SearchFilters {
                    freshness: Some(label.to_string()),
                    ..Default::default()
                }),
            );
            let start = url
                .find("filter=from_publication_date:")
                .expect("freshness filter param present");
            let date_str = &url[start + "filter=from_publication_date:".len()..];
            let date =
                NaiveDate::parse_from_str(&date_str[..10], "%Y-%m-%d").expect("cutoff date parses");
            let diff = (Utc::now().date_naive() - date).num_days();
            assert!(
                diff == days || diff == days + 1,
                "{label}: cutoff {date} diff {diff} != {days}"
            );
        }
    }

    #[test]
    fn test_parse_openalex_malformed() {
        let engine = test_engine();
        assert!(engine.parse("{\"results\":[").is_err());

        let partial = engine
            .parse("{\"results\":[{\"id\":\"https://openalex.org/W9\"}]}")
            .expect("structurally valid payload parses");
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].title, "https://openalex.org/W9");
        assert_eq!(partial[0].url, "https://openalex.org/W9");
        assert!(partial[0].snippet.is_empty());
        assert!(partial[0].published.is_none());

        let bad_date = engine
            .parse(
                "{\"results\":[{\"id\":\"https://openalex.org/W8\",\"display_name\":\"X\",\"publication_date\":\"not-a-date\"}]}",
            )
            .expect("structurally valid payload parses");
        assert_eq!(bad_date.len(), 1);
        assert_eq!(bad_date[0].title, "X");
        assert!(bad_date[0].published.is_none());
    }
}
