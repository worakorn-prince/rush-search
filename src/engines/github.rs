//! GitHub repository search engine implementation.
//! Uses the public `/search/repositories` REST API without authentication.

use crate::categories::{SearchCategory, SearchFilters, freshness_cutoff_date};
use crate::engines::base::{Engine, SearchResult, engine_parse_error};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use crate::keystore::Keystore;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// GitHub repository search (authenticated via `RUSH_SEARCH_GITHUB_TOKEN` or
/// keystore `github_token`).
#[derive(Debug, Clone)]
pub struct GitHubEngine {
    fetcher: Arc<HttpFetcher>,
    keystore: Arc<Keystore>,
}

impl GitHubEngine {
    /// Create a new GitHub engine with the given HTTP fetcher and keystore.
    pub fn new(fetcher: Arc<HttpFetcher>, keystore: Arc<Keystore>) -> Self {
        Self { fetcher, keystore }
    }

    /// Build the HTTP headers to send with GitHub API requests.
    ///
    /// Returns an empty vec when no token is configured (unauthenticated).
    pub(crate) fn build_headers(&self) -> Vec<(String, String)> {
        let Some(token) = self.keystore.get("github_token") else {
            return Vec::new();
        };
        vec![
            ("Authorization".to_string(), format!("Bearer {token}")),
            (
                "Accept".to_string(),
                "application/vnd.github+json".to_string(),
            ),
            ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
        ]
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

/// Use the description when present, otherwise `language · N stars`.
fn repository_snippet(item: &Value) -> String {
    if let Some(description) = string_field(item, "description") {
        return description;
    }

    let mut parts: Vec<String> = Vec::new();
    if let Some(language) = string_field(item, "language") {
        parts.push(language);
    }
    if let Some(stars) = item.get("stargazers_count").and_then(Value::as_u64) {
        parts.push(format!("{stars} stars"));
    }
    parts.join(" · ")
}

/// Parse an RFC 3339 timestamp into UTC.
fn parse_rfc3339(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|datetime| datetime.with_timezone(&Utc))
}

impl Engine for GitHubEngine {
    fn name(&self) -> &str {
        "github"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Code]
    }

    fn description(&self) -> &str {
        "GitHub repository search (authenticated via RUSH_SEARCH_GITHUB_TOKEN or keystore github_token)"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        filters: Option<&SearchFilters>,
    ) -> String {
        let per_page = max_results.clamp(1, 100);
        let effective_query = match freshness_cutoff_date(filters) {
            Some(date) => format!("{query} created:>={date}"),
            None => query.to_string(),
        };
        format!(
            "https://api.github.com/search/repositories?q={}&per_page={}",
            urlencoding::encode(&effective_query),
            per_page
        )
    }

    fn parse(&self, payload: &str) -> Result<Vec<SearchResult>, AppError> {
        // Ok(empty) only for a well-formed `items` array with no entries;
        // malformed JSON or a missing/non-array `items` is Err.
        let value: Value = serde_json::from_str(payload)
            .map_err(|e| engine_parse_error(self.name(), format!("invalid JSON: {e}")))?;
        let items = value
            .get("items")
            .and_then(Value::as_array)
            .ok_or_else(|| engine_parse_error(self.name(), "missing items array in response"))?;

        let mut results = Vec::new();
        for item in items {
            let (Some(title), Some(url)) = (
                string_field(item, "full_name"),
                string_field(item, "html_url"),
            ) else {
                continue;
            };

            let published = item
                .get("pushed_at")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339)
                .or_else(|| {
                    item.get("updated_at")
                        .and_then(Value::as_str)
                        .and_then(parse_rfc3339)
                });

            results.push(SearchResult {
                title,
                url,
                snippet: repository_snippet(item),
                engine: self.name().to_string(),
                rank: results.len() + 1,
                category: Some(SearchCategory::Code),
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
            let headers = self.build_headers();
            let header_refs: Vec<(&str, &str)> = headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let response = self
                .fetcher
                .fetch_engine_text_with_headers(&url, &header_refs)
                .await?;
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

    fn test_engine() -> GitHubEngine {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        let fetcher = Arc::new(HttpFetcher::new(client, &AppConfig::default()));
        let keystore = Arc::new(Keystore::new(std::path::PathBuf::from(
            ".rush-cache/test-keystore.json",
        )));
        GitHubEngine::new(fetcher, keystore)
    }

    #[test]
    fn test_parse_github_fixture() {
        let engine = test_engine();
        let payload = include_str!("../../tests/fixtures/github/repositories.json");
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
            assert_eq!(result.engine, "github");
            assert_eq!(result.rank, index + 1);
            assert_eq!(result.category, Some(SearchCategory::Code));
        }

        assert_eq!(results[0].title, "example/rust-search");
        assert_eq!(results[0].url, "https://github.com/example/rust-search");
        assert!(results[0].snippet.contains("keyless"));
        assert!(results[0].published.is_some());

        assert_eq!(results[1].snippet, "C · 42 stars");
        assert!(results[1].published.is_some());

        assert_eq!(results[2].snippet, "7 stars");
        assert!(results[2].snippet.contains("stars"));
    }

    #[test]
    fn test_parse_github_empty_response() {
        let engine = test_engine();
        // A well-formed empty `items` array is Ok(empty); a missing or
        // non-array `items` (including error envelopes without items) is Err.
        assert!(
            engine
                .parse("{\"items\":[]}")
                .expect("valid empty items parses")
                .is_empty()
        );
        for payload in [
            "",
            "{}",
            "[]",
            "{\"items\":\"nope\"}",
            "{\"message\":\"Bad credentials\"}",
        ] {
            let err = engine.parse(payload).expect_err("payload must be Err");
            assert!(
                matches!(&err, AppError::EngineError { engine, .. } if engine.as_str() == "github"),
                "payload {payload:?} must name the github engine, got {err:?}"
            );
        }
    }

    #[test]
    fn test_build_url_github_encodes_query() {
        let engine = test_engine();
        let url = engine.build_url("rust programming", 5, None);
        assert!(url.contains("https://api.github.com/search/repositories"));
        assert!(url.contains("q=rust%20programming"));
        assert!(url.contains("per_page=5"));
        let parsed = url::Url::parse(&url).expect("built URL parses");
        assert!(
            parsed
                .query_pairs()
                .all(|(key, _)| key != "sort" && key != "order"),
            "must omit sort/order so API default best match applies: {url}"
        );
    }

    #[test]
    fn test_build_url_github_freshness_pushdown() {
        let engine = test_engine();
        fn query_param(url: &str) -> String {
            let parsed = url::Url::parse(url).expect("built URL parses");
            parsed
                .query_pairs()
                .find(|(key, _)| key == "q")
                .map(|(_, value)| value.into_owned())
                .expect("q param present")
        }

        assert_eq!(
            query_param(&engine.build_url("rust programming", 5, None)),
            "rust programming"
        );
        let all = engine.build_url(
            "rust programming",
            5,
            Some(&SearchFilters {
                freshness: Some("ทั้งหมด".to_string()),
                ..Default::default()
            }),
        );
        assert_eq!(query_param(&all), "rust programming");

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
            let q = query_param(&url);
            let date_str = q
                .strip_prefix("rust programming created:>=")
                .unwrap_or_else(|| panic!("{label}: unexpected q {q:?}"));
            let date = chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
                .expect("cutoff date parses");
            let diff = (Utc::now().date_naive() - date).num_days();
            assert!(
                diff == days || diff == days + 1,
                "{label}: cutoff {date} diff {diff} != {days}"
            );
            let parsed_fresh = url::Url::parse(&url).expect("built URL parses");
            assert!(
                parsed_fresh
                    .query_pairs()
                    .all(|(key, _)| key != "sort" && key != "order"),
                "{label}: freshness URL must still omit sort/order: {url}"
            );
        }
    }

    #[test]
    fn test_parse_github_malformed() {
        let engine = test_engine();
        assert!(engine.parse("{\"items\":[").is_err());

        let partial = engine
            .parse("{\"items\":[{\"full_name\":\"a/b\",\"html_url\":\"https://github.com/a/b\"}]}")
            .expect("structurally valid payload parses");
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].title, "a/b");
        assert_eq!(partial[0].url, "https://github.com/a/b");
        assert!(partial[0].snippet.is_empty());
        assert!(partial[0].published.is_none());
    }

    #[test]
    fn test_parse_github_missing_description_falls_back() {
        let engine = test_engine();
        let payload = r#"{
            "items": [
                {
                    "full_name": "a/one",
                    "html_url": "https://github.com/a/one",
                    "description": "",
                    "language": "Rust",
                    "stargazers_count": 10
                },
                {
                    "full_name": "a/two",
                    "html_url": "https://github.com/a/two",
                    "description": null,
                    "language": null,
                    "stargazers_count": 0
                },
                {
                    "full_name": "a/three",
                    "html_url": "https://github.com/a/three",
                    "description": "Has a description",
                    "language": "Go",
                    "stargazers_count": 5
                }
            ]
        }"#;
        let results = engine
            .parse(payload)
            .expect("structurally valid payload parses");

        assert_eq!(results.len(), 3);
        assert_eq!(results[0].snippet, "Rust · 10 stars");
        assert_eq!(results[1].snippet, "0 stars");
        assert_eq!(results[2].snippet, "Has a description");
    }

    #[test]
    fn test_build_headers_without_token_empty() {
        let engine = test_engine();
        assert!(engine.build_headers().is_empty());
    }

    #[test]
    fn test_build_headers_with_token_contains_auth() {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        let fetcher = Arc::new(HttpFetcher::new(client, &AppConfig::default()));
        let keystore = Arc::new(Keystore::new(std::path::PathBuf::from(
            ".rush-cache/test-keystore2.json",
        )));
        keystore.set("github_token", "ghp_test123").unwrap();
        let engine = GitHubEngine::new(fetcher, keystore);
        let headers = engine.build_headers();
        let headers: Vec<(String, String)> = headers;
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer ghp_test123")
        );
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "Accept" && v == "application/vnd.github+json")
        );
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "X-GitHub-Api-Version" && v == "2022-11-28")
        );
        // Secret must not leak into the test itself (values are only compared structurally).
        assert_eq!(headers.len(), 3);
    }
}
