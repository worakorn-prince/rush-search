//! arXiv search engine implementation.
//! Uses the public Atom API at export.arxiv.org; the feed is parsed with the
//! HTML parser (`scraper`) because Atom is XML-ish and tag-based extraction is
//! sufficient (no dedicated XML dependency in the tree).

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::{Engine, SearchResult};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use scraper::{Html, Selector};
use std::sync::Arc;

/// arXiv preprint search using the export API.
#[derive(Debug, Clone)]
pub struct ArxivEngine {
    fetcher: Arc<HttpFetcher>,
}

impl ArxivEngine {
    /// Create a new arXiv engine with the given HTTP fetcher.
    pub fn new(fetcher: Arc<HttpFetcher>) -> Self {
        Self { fetcher }
    }
}

/// Collapse runs of whitespace into single spaces and trim the ends.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse an RFC 3339 timestamp into UTC.
fn parse_rfc3339(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Upgrade the API's `http://arxiv.org/...` ids to `https`.
fn normalize_arxiv_url(id: &str) -> String {
    match id.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => id.to_string(),
    }
}

/// Text content of the first descendant matching `selector`.
fn first_text(element: scraper::ElementRef<'_>, selector: &Selector) -> String {
    element
        .select(selector)
        .next()
        .map(|node| collapse_whitespace(&node.text().collect::<String>()))
        .unwrap_or_default()
}

impl Engine for ArxivEngine {
    fn name(&self) -> &str {
        "arxiv"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Academic]
    }

    fn description(&self) -> &str {
        "arXiv preprint search (Atom API)"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        let limit = max_results.clamp(1, 50);
        format!(
            "https://export.arxiv.org/api/query?search_query=all:{}&start=0&max_results={}&sortBy=relevance",
            urlencoding::encode(query),
            limit
        )
    }

    fn parse(&self, payload: &str) -> Vec<SearchResult> {
        let document = Html::parse_document(payload);
        let entry_selector = Selector::parse("entry").expect("valid selector");
        let title_selector = Selector::parse("title").expect("valid selector");
        let summary_selector = Selector::parse("summary").expect("valid selector");
        let id_selector = Selector::parse("id").expect("valid selector");
        let published_selector = Selector::parse("published").expect("valid selector");

        let mut results = Vec::new();
        for entry in document.select(&entry_selector) {
            let id = first_text(entry, &id_selector);
            let title = first_text(entry, &title_selector);
            if id.is_empty() || title.is_empty() {
                continue;
            }

            let snippet = first_text(entry, &summary_selector);
            let published = {
                let raw = first_text(entry, &published_selector);
                parse_rfc3339(&raw)
            };

            results.push(SearchResult {
                title,
                url: normalize_arxiv_url(&id),
                snippet,
                engine: self.name().to_string(),
                rank: results.len() + 1,
                category: Some(SearchCategory::Academic),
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

    fn test_engine() -> ArxivEngine {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        let fetcher = Arc::new(HttpFetcher::new(client, &AppConfig::default()));
        ArxivEngine::new(fetcher)
    }

    #[test]
    fn test_parse_arxiv_fixture() {
        let engine = test_engine();
        let payload = include_str!("../../tests/fixtures/arxiv/query.xml");
        let results = engine.parse(payload);

        assert!(
            results.len() >= 3,
            "expected at least 3 results, got {}",
            results.len()
        );

        for (index, result) in results.iter().enumerate() {
            assert!(!result.title.is_empty(), "title should not be empty");
            assert!(!result.url.is_empty(), "url should not be empty");
            assert!(
                result.url.starts_with("https://arxiv.org/abs/"),
                "unexpected url: {}",
                result.url
            );
            assert!(!result.snippet.is_empty(), "snippet should not be empty");
            assert_eq!(result.engine, "arxiv");
            assert_eq!(result.rank, index + 1);
            assert_eq!(result.category, Some(SearchCategory::Academic));
        }

        assert_eq!(results[0].url, "https://arxiv.org/abs/2401.00001v1");
        assert!(
            results[0]
                .title
                .contains("Ownership Without Garbage Collection")
        );
        assert!(results[0].published.is_some());
        assert!(results[1].title.contains("Zero-Copy Parsing"));
        assert!(results[1].title.contains('&'), "entities should be decoded");
        assert_eq!(results[2].url, "https://arxiv.org/abs/2403.00003v1");
    }

    #[test]
    fn test_parse_arxiv_empty_response() {
        let engine = test_engine();
        assert!(engine.parse("").is_empty());
        assert!(
            engine
                .parse("<?xml version=\"1.0\" encoding=\"UTF-8\"?><feed></feed>")
                .is_empty()
        );
        assert!(
            engine
                .parse("<feed xmlns=\"http://www.w3.org/2005/Atom\"><title>empty</title></feed>")
                .is_empty()
        );
    }

    #[test]
    fn test_build_url_arxiv_encodes_query() {
        let engine = test_engine();
        let url = engine.build_url("rust programming", 5, None);
        assert!(url.contains("export.arxiv.org/api/query"));
        assert!(url.contains("search_query=all:rust%20programming"));
        assert!(url.contains("start=0"));
        assert!(url.contains("max_results=5"));
        assert!(url.contains("sortBy=relevance"));
    }

    #[test]
    fn test_parse_arxiv_malformed() {
        let engine = test_engine();
        assert!(engine.parse("<feed><entry><title>Broken").is_empty());
        assert!(
            engine
                .parse("<entry><id>http://arxiv.org/abs/1234</id></entry>")
                .is_empty()
        );

        let partial = engine.parse(
            "<feed><entry><id>http://arxiv.org/abs/1234.5678</id><title>Recovered</title></entry></feed>",
        );
        assert_eq!(partial.len(), 1);
        assert!(partial.iter().all(|r| !r.title.is_empty()));
        assert!(partial.iter().all(|r| !r.url.is_empty()));
        assert_eq!(partial[0].rank, 1);
    }
}
