//! Crossref search engine implementation.
//! Uses the public `/works` REST API, which returns scholarly metadata as JSON.

use crate::categories::{SearchCategory, SearchFilters, freshness_cutoff_date};
use crate::engines::base::{Engine, SearchResult, engine_parse_error};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use chrono::{DateTime, NaiveDate, Utc};
use futures::future::BoxFuture;
use scraper::Html;
use serde_json::Value;
use std::sync::Arc;

/// Crossref scholarly metadata search.
#[derive(Debug, Clone)]
pub struct CrossrefEngine {
    fetcher: Arc<HttpFetcher>,
}

impl CrossrefEngine {
    /// Create a new Crossref engine with the given HTTP fetcher.
    pub fn new(fetcher: Arc<HttpFetcher>) -> Self {
        Self { fetcher }
    }
}

/// Collapse runs of whitespace into single spaces and trim the ends.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strip JATS/HTML markup from an abstract, keeping the text.
fn strip_markup(fragment: &str) -> String {
    let document = Html::parse_fragment(fragment);
    let text = document.root_element().text().collect::<String>();
    collapse_whitespace(&text)
}

/// First non-empty string of a JSON string array field (e.g. `title`).
fn first_string_array(item: &Value, field: &str) -> Option<String> {
    item.get(field)
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .and_then(Value::as_str)
        .map(collapse_whitespace)
        .filter(|value| !value.is_empty())
}

/// Join up to three author family names, if any.
fn authors_snippet(item: &Value) -> Option<String> {
    let authors = item.get("author").and_then(Value::as_array)?;
    let names: Vec<String> = authors
        .iter()
        .filter_map(|author| author.get("family").and_then(Value::as_str))
        .map(collapse_whitespace)
        .filter(|name| !name.is_empty())
        .take(3)
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(names.join(", "))
    }
}

/// Parse `published.date-parts[0]` (`[year, month, day]`) into UTC midnight.
fn parse_date_parts(item: &Value) -> Option<DateTime<Utc>> {
    let parts = item
        .get("published")?
        .get("date-parts")?
        .as_array()?
        .first()?
        .as_array()?;
    let year = i32::try_from(parts.first()?.as_i64()?).ok()?;
    let month = u32::try_from(parts.get(1).and_then(Value::as_i64).unwrap_or(1)).ok()?;
    let day = u32::try_from(parts.get(2).and_then(Value::as_i64).unwrap_or(1)).ok()?;
    NaiveDate::from_ymd_opt(year, month, day)?
        .and_hms_opt(0, 0, 0)
        .map(|datetime| datetime.and_utc())
}

impl Engine for CrossrefEngine {
    fn name(&self) -> &str {
        "crossref"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Academic]
    }

    fn description(&self) -> &str {
        "Crossref scholarly metadata search"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        filters: Option<&SearchFilters>,
    ) -> String {
        let rows = max_results.clamp(1, 50);
        let freshness_filter = freshness_cutoff_date(filters)
            .map(|date| format!("&filter=from-pub-date:{date}"))
            .unwrap_or_default();
        format!(
            "https://api.crossref.org/works?query={}&rows={}&select=DOI,title,abstract,published,container-title,URL,author{}",
            urlencoding::encode(query),
            rows,
            freshness_filter
        )
    }

    fn parse(&self, payload: &str) -> Result<Vec<SearchResult>, AppError> {
        // Ok(empty) only for a well-formed envelope with an empty items
        // array; malformed JSON or a missing/non-array message.items is Err.
        let value: Value = serde_json::from_str(payload)
            .map_err(|e| engine_parse_error(self.name(), format!("invalid JSON: {e}")))?;
        let items = value
            .get("message")
            .and_then(|message| message.get("items"))
            .and_then(Value::as_array)
            .ok_or_else(|| {
                engine_parse_error(self.name(), "missing message.items array in response")
            })?;

        let mut results = Vec::new();
        for item in items {
            let doi = item
                .get("DOI")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let title = first_string_array(item, "title").unwrap_or_else(|| doi.to_string());
            if title.is_empty() {
                continue;
            }

            let url = match item
                .get("URL")
                .and_then(Value::as_str)
                .map(collapse_whitespace)
                .filter(|url| !url.is_empty())
            {
                Some(url) => url,
                None if !doi.is_empty() => format!("https://doi.org/{doi}"),
                None => continue,
            };

            let snippet = item
                .get("abstract")
                .and_then(Value::as_str)
                .map(strip_markup)
                .filter(|text| !text.is_empty())
                .or_else(|| first_string_array(item, "container-title"))
                .or_else(|| authors_snippet(item))
                .unwrap_or_default();

            results.push(SearchResult {
                title,
                url,
                snippet,
                engine: self.name().to_string(),
                rank: results.len() + 1,
                category: Some(SearchCategory::Academic),
                published: parse_date_parts(item),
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

    fn test_engine() -> CrossrefEngine {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        let fetcher = Arc::new(HttpFetcher::new(client, &AppConfig::default()));
        CrossrefEngine::new(fetcher)
    }

    #[test]
    fn test_parse_crossref_fixture() {
        let engine = test_engine();
        let payload = include_str!("../../tests/fixtures/crossref/works.json");
        let results = engine.parse(payload).expect("fixture parses");

        assert!(
            results.len() >= 3,
            "expected at least 3 results, got {}",
            results.len()
        );

        for (index, result) in results.iter().enumerate() {
            assert!(!result.title.is_empty(), "title should not be empty");
            assert!(!result.url.is_empty(), "url should not be empty");
            assert!(!result.snippet.is_empty(), "snippet should not be empty");
            assert_eq!(result.engine, "crossref");
            assert_eq!(result.rank, index + 1);
            assert_eq!(result.category, Some(SearchCategory::Academic));
        }

        assert_eq!(
            results[0].title,
            "A Survey of Memory-Safe Systems Programming Languages"
        );
        assert_eq!(
            results[0].url,
            "https://dl.example.org/doi/10.1145/0000001.0000002"
        );
        assert!(results[0].snippet.contains("borrow checking"));
        assert!(!results[0].snippet.contains("jats"));
        assert!(results[0].published.is_some());

        assert_eq!(
            results[1].url,
            "https://doi.org/10.1000/synthetic.article.2"
        );
        assert_eq!(results[1].snippet, "Journal of Synthetic Systems");

        assert_eq!(results[2].title, "10.9999/synthetic.article.3");
        assert_eq!(
            results[2].snippet, "Hamilton, Kay",
            "authors should be used when no abstract or container title exists"
        );
        assert!(results[2].published.is_none());
    }

    #[test]
    fn test_parse_crossref_empty_response() {
        let engine = test_engine();
        // Well-formed envelope with an empty items array is a genuine
        // no-results answer; anything structurally off is Err.
        let empty = engine
            .parse("{\"message\":{\"items\":[]}}")
            .expect("valid empty items parses");
        assert!(empty.is_empty());
        for payload in ["", "{}", "[]", "{\"message\":{}}"] {
            let err = engine.parse(payload).expect_err("payload must be Err");
            assert!(
                matches!(&err, AppError::EngineError { engine, .. } if engine.as_str() == "crossref"),
                "payload {payload:?} must name the crossref engine, got {err:?}"
            );
        }
    }

    #[test]
    fn test_build_url_crossref_encodes_query() {
        let engine = test_engine();
        let url = engine.build_url("rust programming", 5, None);
        assert!(url.contains("api.crossref.org/works"));
        assert!(url.contains("query=rust%20programming"));
        assert!(url.contains("rows=5"));
        assert!(url.contains("select=DOI,title,abstract,published,container-title,URL,author"));
    }

    #[test]
    fn test_build_url_crossref_freshness_pushdown() {
        let engine = test_engine();
        let no_filters = engine.build_url("rust programming", 5, None);
        assert!(!no_filters.contains("from-pub-date"), "{no_filters}");
        let all = engine.build_url(
            "rust programming",
            5,
            Some(&SearchFilters {
                freshness: Some("ทั้งหมด".to_string()),
                ..Default::default()
            }),
        );
        assert!(!all.contains("from-pub-date"), "{all}");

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
                .find("filter=from-pub-date:")
                .expect("freshness filter param present");
            let date_str = &url[start + "filter=from-pub-date:".len()..];
            let date =
                NaiveDate::parse_from_str(&date_str[..10], "%Y-%m-%d").expect("cutoff date parses");
            let diff = (Utc::now().date_naive() - date).num_days();
            assert!(
                diff == days || diff == days + 1,
                "{label}: cutoff {date} diff {diff} != {days}"
            );
            assert!(url.contains("rows=5"), "{url}");
        }
    }

    #[test]
    fn test_parse_crossref_malformed() {
        let engine = test_engine();
        // Truncated JSON and a non-array items field are unreadable
        // responses, not empty successes.
        assert!(engine.parse("{\"message\":").is_err());
        assert!(engine.parse("{\"message\":{\"items\":\"nope\"}}").is_err());

        // Missing per-item fields keep the old DOI/title fallback.
        let partial = engine
            .parse("{\"message\":{\"items\":[{\"DOI\":\"10.1/x\"}]}}")
            .expect("structurally valid payload parses");
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].title, "10.1/x");
        assert_eq!(partial[0].url, "https://doi.org/10.1/x");
        assert!(partial[0].snippet.is_empty());
        assert!(partial[0].published.is_none());
    }

    fn spawn_loopback_once(body: String) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/works")
    }

    fn loopback_fetcher(max_response_bytes: u64) -> Arc<HttpFetcher> {
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = true;
        config.safety.max_response_bytes = max_response_bytes;
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client builds");
        Arc::new(HttpFetcher::new(client, &config))
    }

    #[tokio::test]
    async fn test_engine_fetch_over_100k_chars_parses_same_count() {
        // TASK-061 mandatory: a >100k-char JSON body must survive the engine
        // fetch path (fetch_text would truncate at max_content_chars and the
        // tail would be lost) and parse to the same number of results.
        let long_abstract = "x".repeat(150_000);
        let payload = format!(
            "{{\"message\":{{\"items\":[\
             {{\"DOI\":\"10.1/a\",\"title\":[\"One\"],\"abstract\":\"{long_abstract}\"}},\
             {{\"DOI\":\"10.1/b\",\"title\":[\"Two\"]}},\
             {{\"DOI\":\"10.1/c\",\"title\":[\"Three\"]}}]}}}}"
        );
        assert!(payload.chars().count() > 100_000);

        let engine = CrossrefEngine::new(loopback_fetcher(5_242_880));
        let direct = engine.parse(&payload).expect("direct parse succeeds");
        assert_eq!(direct.len(), 3);

        let url = spawn_loopback_once(payload);
        let fetched = engine
            .fetcher
            .fetch_engine_text(&url)
            .await
            .expect("engine fetch succeeds");
        assert!(fetched.chars().count() > 100_000);
        let via_loopback = engine.parse(&fetched).expect("loopback parse succeeds");
        assert_eq!(via_loopback.len(), direct.len());
        assert_eq!(via_loopback[2].title, "Three");
    }

    #[tokio::test]
    async fn test_engine_fetch_over_byte_cap_errors() {
        // Body larger than the configured max_response_bytes must fail with
        // the collect_capped "content too large" error, not a truncation.
        let payload = format!(
            "{{\"message\":{{\"items\":[{{\"DOI\":\"10.1/a\",\"title\":[\"{}\"]}}]}}}}",
            "y".repeat(100_000)
        );
        let engine = CrossrefEngine::new(loopback_fetcher(64 * 1024));
        let url = spawn_loopback_once(payload);
        let result = engine.fetcher.fetch_engine_text(&url).await;
        match result {
            Err(AppError::FetchError(message)) => {
                assert!(message.contains("content too large"), "got: {message}");
                assert!(message.contains("65536"), "got: {message}");
            }
            other => panic!("expected FetchError, got {other:?}"),
        }
    }
}
