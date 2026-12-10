//! Search over locally cached pages (SQLite FTS5).
//!
//! The cache layer already knows how to run an FTS5 `MATCH` query; this module
//! maps those rows into a compact, serializable result item (with a whitespace
//! collapsed snippet) and renders them as JSON or Markdown.

use crate::cache::{Cache, CachedPage};
use crate::error::AppError;
use crate::formatting::{OutputFormat, estimate_tokens};
use serde::Serialize;
use std::sync::Arc;

/// Maximum number of characters kept in a result snippet.
const SNIPPET_MAX_CHARS: usize = 300;

/// Options controlling a cache search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheSearchOptions {
    /// Maximum number of results to return.
    pub limit: usize,
}

impl Default for CacheSearchOptions {
    fn default() -> Self {
        Self { limit: 10 }
    }
}

impl CacheSearchOptions {
    /// Create options with the default limit (10).
    pub fn new() -> Self {
        Self::default()
    }
}

/// One cache search hit: the cached page's metadata plus a short snippet.
#[derive(Debug, Clone, Serialize)]
pub struct CacheSearchItem {
    pub url: String,
    pub title: Option<String>,
    pub content_type: String,
    /// Unix seconds when the page was cached.
    pub fetched_at: i64,
    /// Unix seconds when the page expires.
    pub expires_at: i64,
    /// `content_hash` of the cached page.
    pub hash: String,
    /// Whitespace-collapsed excerpt of the cached content.
    pub snippet: String,
}

/// Full-text search the cached, unexpired pages.
///
/// The cache already sanitizes the query and filters expired rows, so this is a
/// thin mapping over [`Cache::search_pages_fts`].
pub fn search_cached(
    cache: &Cache,
    query: &str,
    options: &CacheSearchOptions,
) -> Result<Vec<CacheSearchItem>, AppError> {
    let pages = cache.search_pages_fts(query, options.limit)?;
    Ok(pages.into_iter().map(item_from_page).collect())
}

/// Async wrapper around [`search_cached`].
pub async fn search_cached_async(
    cache: &Arc<Cache>,
    query: &str,
    options: &CacheSearchOptions,
) -> Result<Vec<CacheSearchItem>, AppError> {
    let pages = cache.search_pages_fts_async(query, options.limit).await?;
    Ok(pages.into_iter().map(item_from_page).collect())
}

fn item_from_page(page: CachedPage) -> CacheSearchItem {
    CacheSearchItem {
        snippet: snippet_from_content(&page.content),
        url: page.url,
        title: page.title,
        content_type: page.content_type,
        fetched_at: page.fetched_at,
        expires_at: page.expires_at,
        hash: page.content_hash,
    }
}

/// Collapse all whitespace runs into single spaces and truncate the result to
/// [`SNIPPET_MAX_CHARS`] characters (appending `…` when truncated).
///
/// Truncation is character-based, so multi-byte text (Thai, emoji) never lands
/// on a byte boundary and cannot panic.
fn snippet_from_content(content: &str) -> String {
    let mut collapsed = String::new();
    let mut previous_was_space = false;

    for ch in content.chars() {
        if ch.is_whitespace() {
            if !previous_was_space && !collapsed.is_empty() {
                collapsed.push(' ');
                previous_was_space = true;
            }
        } else {
            collapsed.push(ch);
            previous_was_space = false;
        }
    }

    while collapsed.ends_with(' ') {
        collapsed.pop();
    }

    if collapsed.chars().count() <= SNIPPET_MAX_CHARS {
        return collapsed;
    }

    let mut out: String = collapsed.chars().take(SNIPPET_MAX_CHARS).collect();
    out.push('…');
    out
}

#[derive(Serialize)]
struct CacheSearchJson<'a> {
    query: &'a str,
    total: usize,
    results: &'a [CacheSearchItem],
}

/// Render cache search results in the requested format.
pub fn format_cache_search(query: &str, items: &[CacheSearchItem], format: OutputFormat) -> String {
    match format {
        OutputFormat::Json => {
            let response = CacheSearchJson {
                query,
                total: items.len(),
                results: items,
            };
            serde_json::to_string(&response)
                .unwrap_or_else(|_| "{\"error\":\"serialization failed\"}".to_string())
        }
        OutputFormat::Markdown => {
            let mut out = format!("# ผลการค้นหาในแคช: {query}\n\nพบ {} รายการ\n", items.len());
            for item in items {
                out.push('\n');
                let heading = item.title.as_deref().unwrap_or(&item.url);
                out.push_str(&format!("## {heading}\n\n"));
                out.push_str(&format!("URL: {}\n\n", item.url));
                if !item.snippet.is_empty() {
                    out.push_str(&item.snippet);
                    out.push_str("\n\n");
                }
                out.push_str(&format!(
                    "_content_type: {} · cached_at: {} · ~{} tokens_\n",
                    item.content_type,
                    item.fetched_at,
                    estimate_tokens(&item.snippet)
                ));
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::fetcher::FetchedPage;
    use tempfile::TempDir;

    fn test_config() -> (AppConfig, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let mut config = AppConfig::default();
        config.cache.cache_dir = temp_dir.path().to_path_buf();
        config.cache.cache_ttl_seconds = 3600;
        config.cache.cache_max_size_mb = 10;
        (config, temp_dir)
    }

    fn make_page(url: &str, content: &str, title: &str) -> FetchedPage {
        FetchedPage {
            url: url.to_string(),
            content: content.to_string(),
            content_type: "text/html".to_string(),
            title: Some(title.to_string()),
            metadata: std::collections::HashMap::new(),
            hash: String::new(),
        }
    }

    #[test]
    fn test_default_limit_is_ten() {
        assert_eq!(CacheSearchOptions::default().limit, 10);
        assert_eq!(CacheSearchOptions::new().limit, 10);
    }

    #[test]
    fn test_snippet_short_content_unchanged() {
        let snippet = snippet_from_content("hello   world\n\tagain  ");
        assert_eq!(snippet, "hello world again");
        assert!(!snippet.ends_with(' '), "snippet: {snippet:?}");
    }

    #[test]
    fn test_snippet_truncates_on_char_boundary() {
        let mut content: String = "ไทย".chars().cycle().take(350).collect();
        content.push('😀');
        content.push_str(" tail");

        let snippet = snippet_from_content(&content);

        assert!(snippet.ends_with('…'), "snippet: {snippet}");
        assert_eq!(snippet.chars().count(), SNIPPET_MAX_CHARS + 1);
        let body: String = snippet.chars().take(SNIPPET_MAX_CHARS).collect();
        assert!(
            content.starts_with(&body),
            "truncated text must be a prefix of the collapsed content"
        );
    }

    #[test]
    fn test_search_cached_maps_fields_and_respects_limit() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        for i in 0..3 {
            cache
                .put_page(&make_page(
                    &format!("https://example.com/{i}"),
                    &format!("zorblax payload number {i}"),
                    &format!("Page {i}"),
                ))
                .unwrap();
        }

        let options = CacheSearchOptions { limit: 2 };
        let items = search_cached(&cache, "zorblax", &options).unwrap();

        assert_eq!(items.len(), 2);
        for item in &items {
            assert!(item.url.starts_with("https://example.com/"));
            assert!(item.title.is_some());
            assert_eq!(item.content_type, "text/html");
            assert_eq!(item.hash.len(), 64);
            assert!(
                item.snippet.contains("zorblax"),
                "snippet: {}",
                item.snippet
            );
            assert!(item.fetched_at > 0);
            assert!(item.expires_at > item.fetched_at);
        }
    }

    #[test]
    fn test_search_cached_skips_expired() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        cache
            .put_page(&make_page(
                "https://example.com/expired",
                "zorblax expired content",
                "Expired",
            ))
            .unwrap();
        cache
            .put_page(&make_page(
                "https://example.com/fresh",
                "zorblax fresh content",
                "Fresh",
            ))
            .unwrap();

        // `put_page` always derives `expires_at` from the TTL, so force one row
        // into the past through a second connection on the same database.
        let conn = rusqlite::Connection::open(config.cache.cache_dir.join("cache.db")).unwrap();
        conn.execute(
            "UPDATE pages SET expires_at = 1 WHERE url = ?1",
            rusqlite::params!["https://example.com/expired"],
        )
        .unwrap();
        drop(conn);

        let items = search_cached(&cache, "zorblax", &CacheSearchOptions::default()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].url, "https://example.com/fresh");
    }

    #[test]
    fn test_search_cached_returns_empty_for_unknown_term() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        cache
            .put_page(&make_page(
                "https://example.com/page",
                "some ordinary content",
                "Page",
            ))
            .unwrap();

        let items = search_cached(&cache, "zorblax", &CacheSearchOptions::default()).unwrap();
        assert!(items.is_empty());
    }

    fn sample_item() -> CacheSearchItem {
        CacheSearchItem {
            url: "https://example.com/a".to_string(),
            title: Some("Alpha".to_string()),
            content_type: "text/html".to_string(),
            fetched_at: 1_700_000_000,
            expires_at: 1_700_003_600,
            hash: "abc123".to_string(),
            snippet: "alpha snippet with zorblax".to_string(),
        }
    }

    #[test]
    fn test_format_cache_search_json_shape() {
        let items = vec![sample_item()];
        let out = format_cache_search("zorblax", &items, OutputFormat::Json);
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();

        assert_eq!(value["query"], "zorblax");
        assert_eq!(value["total"], 1);
        assert_eq!(value["results"][0]["url"], "https://example.com/a");
        assert_eq!(value["results"][0]["title"], "Alpha");
        assert_eq!(value["results"][0]["content_type"], "text/html");
        assert_eq!(value["results"][0]["fetched_at"], 1_700_000_000);
        assert_eq!(value["results"][0]["expires_at"], 1_700_003_600);
        assert_eq!(value["results"][0]["hash"], "abc123");
        assert_eq!(value["results"][0]["snippet"], "alpha snippet with zorblax");
    }

    #[test]
    fn test_format_cache_search_json_empty_results() {
        let out = format_cache_search("zorblax", &[], OutputFormat::Json);
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["total"], 0);
        assert_eq!(value["results"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn test_format_cache_search_markdown_contains_url_and_snippet() {
        let items = vec![sample_item()];
        let out = format_cache_search("zorblax", &items, OutputFormat::Markdown);

        assert!(out.contains("# ผลการค้นหาในแคช: zorblax"), "out: {out}");
        assert!(out.contains("พบ 1 รายการ"), "out: {out}");
        assert!(out.contains("## Alpha"), "out: {out}");
        assert!(out.contains("URL: https://example.com/a"), "out: {out}");
        assert!(out.contains("alpha snippet with zorblax"), "out: {out}");
        assert!(out.contains("content_type: text/html"), "out: {out}");
        assert!(out.contains("cached_at: 1700000000"), "out: {out}");
        assert!(out.contains("tokens"), "out: {out}");
    }

    #[test]
    fn test_format_cache_search_markdown_falls_back_to_url_heading() {
        let mut item = sample_item();
        item.title = None;
        let out = format_cache_search("zorblax", &[item], OutputFormat::Markdown);
        assert!(out.contains("## https://example.com/a"), "out: {out}");
    }

    #[tokio::test]
    async fn test_search_cached_async_maps_fields_and_respects_limit() {
        let (config, _temp) = test_config();
        let cache = Arc::new(Cache::new(&config).unwrap());

        for i in 0..3 {
            cache
                .put_page(&make_page(
                    &format!("https://example.com/{i}"),
                    &format!("zorblax payload number {i}"),
                    &format!("Page {i}"),
                ))
                .unwrap();
        }

        let options = CacheSearchOptions { limit: 2 };
        let items = search_cached_async(&cache, "zorblax", &options)
            .await
            .unwrap();

        assert_eq!(items.len(), 2);
        for item in &items {
            assert!(item.url.starts_with("https://example.com/"));
            assert!(item.title.is_some());
        }
    }
}
