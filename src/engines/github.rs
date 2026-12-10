//! GitHub repository search engine implementation.
//! Uses the public `/search/repositories` REST API without authentication.

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::{Engine, SearchResult};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// GitHub repository search (unauthenticated rate limits).
#[derive(Debug, Clone)]
pub struct GitHubEngine {
    fetcher: Arc<HttpFetcher>,
}

impl GitHubEngine {
    /// Create a new GitHub engine with the given HTTP fetcher.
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
        "GitHub repository search (unauthenticated rate limits)"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        let per_page = max_results.clamp(1, 100);
        format!(
            "https://api.github.com/search/repositories?q={}&per_page={}&sort=stars&order=desc",
            urlencoding::encode(query),
            per_page
        )
    }

    fn parse(&self, payload: &str) -> Vec<SearchResult> {
        let Ok(value) = serde_json::from_str::<Value>(payload) else {
            return Vec::new();
        };
        let Some(items) = value.get("items").and_then(Value::as_array) else {
            return Vec::new();
        };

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
    use reqwest::Client;

    fn test_engine() -> GitHubEngine {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        let fetcher = Arc::new(HttpFetcher::new(client, &AppConfig::default()));
        GitHubEngine::new(fetcher)
    }

    #[test]
    fn test_parse_github_fixture() {
        let engine = test_engine();
        let payload = include_str!("../../tests/fixtures/github/repositories.json");
        let results = engine.parse(payload);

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
        assert!(engine.parse("").is_empty());
        assert!(engine.parse("{}").is_empty());
        assert!(engine.parse("[]").is_empty());
        assert!(engine.parse("{\"items\":[]}").is_empty());
        assert!(engine.parse("{\"items\":\"nope\"}").is_empty());
    }

    #[test]
    fn test_build_url_github_encodes_query() {
        let engine = test_engine();
        let url = engine.build_url("rust programming", 5, None);
        assert!(url.contains("https://api.github.com/search/repositories"));
        assert!(url.contains("q=rust%20programming"));
        assert!(url.contains("per_page=5"));
        assert!(url.contains("sort=stars"));
        assert!(url.contains("order=desc"));
    }

    #[test]
    fn test_parse_github_malformed() {
        let engine = test_engine();
        assert!(engine.parse("{\"items\":[").is_empty());

        let partial = engine
            .parse("{\"items\":[{\"full_name\":\"a/b\",\"html_url\":\"https://github.com/a/b\"}]}");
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
        let results = engine.parse(payload);

        assert_eq!(results.len(), 3);
        assert_eq!(results[0].snippet, "Rust · 10 stars");
        assert_eq!(results[1].snippet, "0 stars");
        assert_eq!(results[2].snippet, "Has a description");
    }
}
