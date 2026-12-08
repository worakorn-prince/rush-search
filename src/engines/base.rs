//! Engine abstraction: the `Engine` trait every search engine implements,
//! the shared `SearchResult` type, and URL normalisation helpers.
//!
//! The trait is object-safe (`Arc<dyn Engine>` stored in the registry) so the
//! async `search` returns a boxed future instead of using an async-trait
//! dependency (which is not in the dependency set of this project).

use crate::categories::{SearchCategory, SearchFilters};
use crate::error::AppError;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

/// A single search result produced by an engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    /// Name of the engine that produced this result.
    pub engine: String,
    /// 1-based position of the result within its engine's list.
    pub rank: usize,
    /// Category assigned by the engine; `None` is treated as [`SearchCategory::Web`]
    /// by the filters.
    pub category: Option<SearchCategory>,
    /// Publication timestamp when the engine provides one.
    pub published: Option<DateTime<Utc>>,
}

/// Query-parameter keys treated as tracking and stripped by [`normalize_url`].
const TRACKING_PARAM_PREFIXES: [&str; 1] = ["utm_"];
const TRACKING_PARAMS: [&str; 1] = ["fbclid"];

/// Normalise a URL for deduplication and display:
/// - lowercase the host (the `url` crate does this while parsing),
/// - drop `utm_*` and `fbclid` tracking parameters,
/// - drop the fragment (never meaningful for fetching),
/// - keep path and remaining query parameters exactly as they are.
///
/// Unparseable input is returned unchanged.
pub fn normalize_url(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return url.to_string();
    };
    parsed.set_fragment(None);
    if let Some(query) = parsed.query() {
        let kept: Vec<&str> = query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .filter(|pair| {
                let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
                !(TRACKING_PARAM_PREFIXES.iter().any(|p| key.starts_with(p))
                    || TRACKING_PARAMS.contains(&key.as_str()))
            })
            .collect();
        let joined = kept.join("&");
        parsed.set_query(if joined.is_empty() {
            None
        } else {
            Some(&joined)
        });
    }
    parsed.to_string()
}

/// Behaviour shared by all search engines.
///
/// Implementations live in `src/engines/` (TASK-004 adds the concrete ones).
/// `parse` is synchronous so it can be unit-tested against offline HTML
/// fixtures; `search` composes URL building, fetching and parsing.
pub trait Engine: Send + Sync {
    /// Short lowercase identifier, e.g. `"duckduckgo"`.
    fn name(&self) -> &str;

    /// True when the engine needs a headless browser instead of plain HTTP.
    fn needs_browser(&self) -> bool {
        false
    }

    /// Categories this engine can serve.
    fn categories(&self) -> Vec<SearchCategory>;

    /// Human-readable description shown by the `engines` tool.
    fn description(&self) -> &str;

    /// Build the request URL for a query.
    fn build_url(&self, query: &str, max_results: usize, filters: Option<&SearchFilters>)
    -> String;

    /// Parse an HTML (or JSON/JSON-LD) response body into results.
    fn parse(&self, html: &str) -> Vec<SearchResult>;

    /// Run the full search: build URL, fetch, parse.
    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
        filters: Option<&'a SearchFilters>,
    ) -> BoxFuture<'a, Result<Vec<SearchResult>, AppError>>;

    /// Runtime availability toggle (API keys present, browser reachable, ...).
    fn is_available(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_url_strips_tracking_and_lowercases_host() {
        assert_eq!(
            normalize_url("https://Example.com/Path/?utm_source=x&utm_medium=y&id=3"),
            "https://example.com/Path/?id=3"
        );
    }

    #[test]
    fn test_normalize_url_strips_fbclid_keeps_rest() {
        assert_eq!(
            normalize_url("https://example.com/a?fbclid=abc&q=rust&lang=th"),
            "https://example.com/a?q=rust&lang=th"
        );
    }

    #[test]
    fn test_normalize_url_no_query() {
        assert_eq!(
            normalize_url("http://EXAMPLE.com/x/y"),
            "http://example.com/x/y"
        );
    }

    #[test]
    fn test_normalize_url_only_tracking_params_drops_query() {
        assert_eq!(
            normalize_url("https://example.com/p?utm_campaign=z"),
            "https://example.com/p"
        );
    }

    #[test]
    fn test_normalize_url_drops_fragment() {
        assert_eq!(
            normalize_url("https://example.com/p?keep=1#section"),
            "https://example.com/p?keep=1"
        );
    }

    #[test]
    fn test_normalize_url_invalid_returns_input() {
        assert_eq!(normalize_url("not a url"), "not a url");
    }

    #[test]
    fn test_normalize_url_preserves_path_case() {
        assert_eq!(
            normalize_url("https://example.com/Mixed/Case?utm_term=1&b=2"),
            "https://example.com/Mixed/Case?b=2"
        );
    }
}
