//! Search over locally cached pages (SQLite FTS5).
//!
//! The cache layer already knows how to run an FTS5 `MATCH` query; this module
//! maps those rows into a compact, serializable result item (with a whitespace
//! collapsed, keyword-in-context snippet) and renders them as JSON or Markdown.

use crate::cache::{Cache, CachedPage};
use crate::error::AppError;
use crate::formatting::{OutputFormat, estimate_tokens};
use crate::thai::{has_thai, loose_form, word_tokens};
use serde::Serialize;
use std::sync::Arc;

/// Maximum number of characters kept in a result snippet.
const SNIPPET_MAX_CHARS: usize = 300;

/// Characters kept before the first query-token match in a long snippet.
const SNIPPET_BEFORE_CHARS: usize = 120;

/// Characters kept after the first query-token match in a long snippet.
const SNIPPET_AFTER_CHARS: usize = 180;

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
    Ok(pages
        .into_iter()
        .map(|page| item_from_page(page, query))
        .collect())
}

/// Async wrapper around [`search_cached`].
pub async fn search_cached_async(
    cache: &Arc<Cache>,
    query: &str,
    options: &CacheSearchOptions,
) -> Result<Vec<CacheSearchItem>, AppError> {
    let pages = cache.search_pages_fts_async(query, options.limit).await?;
    Ok(pages
        .into_iter()
        .map(|page| item_from_page(page, query))
        .collect())
}

fn item_from_page(page: CachedPage, query: &str) -> CacheSearchItem {
    CacheSearchItem {
        snippet: snippet_from_content(&page.content, query),
        url: page.url,
        title: page.title,
        content_type: page.content_type,
        fetched_at: page.fetched_at,
        expires_at: page.expires_at,
        hash: page.content_hash,
    }
}

/// Collapse all whitespace runs into single spaces and trim the ends.
fn collapse_content_whitespace(content: &str) -> String {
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

    collapsed
}

/// Derive snippet search tokens from `query` the same way the FTS matcher in
/// `cache.rs` derives its terms: whitespace chunks containing Thai are
/// segmented with [`word_tokens`], other chunks are lowercased with FTS5
/// operator characters removed.
fn query_snippet_tokens(query: &str) -> Vec<String> {
    fn strip_fts_operators(text: &str) -> String {
        text.chars()
            .filter(|c| !matches!(c, '"' | '(' | ')' | '*' | ':' | '^'))
            .collect()
    }

    let mut tokens = Vec::new();
    for chunk in query.split_whitespace() {
        if has_thai(chunk) {
            for token in word_tokens(chunk) {
                let cleaned = strip_fts_operators(&token);
                if !cleaned.is_empty() {
                    tokens.push(cleaned);
                }
            }
        } else {
            let cleaned = strip_fts_operators(&chunk.to_lowercase());
            if !cleaned.is_empty() {
                tokens.push(cleaned);
            }
        }
    }
    tokens
}

/// Map every source character to its comparable form: lowercase, or the
/// tone-tolerant [`loose_form`] when `loose` is set. Each produced character
/// keeps the index of the source character it came from, so a match in the
/// mapped text converts back to a span of the original content even when
/// tone marks vanish in the loose form.
fn mapped_chars(chars: &[char], loose: bool) -> Vec<(char, usize)> {
    let mut out: Vec<(char, usize)> = Vec::with_capacity(chars.len());
    for (index, ch) in chars.iter().enumerate() {
        if loose {
            for mapped in loose_form(&ch.to_string()).chars() {
                out.push((mapped, index));
            }
        } else {
            for mapped in ch.to_lowercase() {
                out.push((mapped, index));
            }
        }
    }
    out
}

/// Find the first occurrence of `token` among the mapped characters and
/// return its `(start, end)` char-index span in the original content.
fn find_token_span(mapped: &[(char, usize)], token: &str) -> Option<(usize, usize)> {
    let needle: Vec<char> = token.chars().collect();
    if needle.is_empty() || mapped.len() < needle.len() {
        return None;
    }
    for start in 0..=(mapped.len() - needle.len()) {
        if mapped[start..start + needle.len()]
            .iter()
            .zip(&needle)
            .all(|((mapped_char, _), needle_char)| mapped_char == needle_char)
        {
            let span_start = mapped[start].1;
            let span_end = mapped[start + needle.len() - 1].1 + 1;
            return Some((span_start, span_end));
        }
    }
    None
}

/// Earliest span of any token in `tokens` within `chars`, searched
/// case-insensitively or, when `loose`, in the tone-tolerant loose form.
fn find_first_span(chars: &[char], tokens: &[String], loose: bool) -> Option<(usize, usize)> {
    if tokens.is_empty() || chars.is_empty() {
        return None;
    }
    let mapped = mapped_chars(chars, loose);
    let mut best: Option<(usize, usize)> = None;
    for token in tokens {
        let needle = if loose {
            loose_form(token)
        } else {
            token.clone()
        };
        if let Some(span) = find_token_span(&mapped, &needle) {
            if best.is_none_or(|current| span.0 < current.0) {
                best = Some(span);
            }
        }
    }
    best
}

/// Build a snippet from `content`: whitespace collapsed, then, for long
/// content, a window around the first place a query token appears
/// ([`SNIPPET_BEFORE_CHARS`] characters before it and
/// [`SNIPPET_AFTER_CHARS`] after it, with `…` on each side that was cut).
/// The search is case-insensitive and, for Thai queries, retries with the
/// tone-tolerant loose form when the exact form is not found. When no token
/// matches, the first [`SNIPPET_MAX_CHARS`] characters are kept, as before.
///
/// All cutting happens on `char` indices, so multi-byte text (Thai, emoji)
/// never lands on a byte boundary and cannot panic.
fn snippet_from_content(content: &str, query: &str) -> String {
    let collapsed = collapse_content_whitespace(content);
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() <= SNIPPET_MAX_CHARS {
        return collapsed;
    }

    let tokens = query_snippet_tokens(query);
    let span = find_first_span(&chars, &tokens, false).or_else(|| {
        if has_thai(query) {
            find_first_span(&chars, &tokens, true)
        } else {
            None
        }
    });

    let Some((match_start, match_end)) = span else {
        let mut out: String = chars.iter().take(SNIPPET_MAX_CHARS).collect();
        out.push('…');
        return out;
    };

    let mut start = match_start.saturating_sub(SNIPPET_BEFORE_CHARS);
    while start < match_start && chars[start] == ' ' {
        start += 1;
    }
    let mut end = (match_end + SNIPPET_AFTER_CHARS).min(chars.len());
    while end > match_end && chars[end - 1] == ' ' {
        end -= 1;
    }

    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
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
        let snippet = snippet_from_content("hello   world\n\tagain  ", "");
        assert_eq!(snippet, "hello world again");
        assert!(!snippet.ends_with(' '), "snippet: {snippet:?}");
    }

    #[test]
    fn test_snippet_truncates_on_char_boundary() {
        let mut content: String = "ไทย".chars().cycle().take(350).collect();
        content.push('😀');
        content.push_str(" tail");

        let snippet = snippet_from_content(&content, "missing-term");

        assert!(snippet.ends_with('…'), "snippet: {snippet}");
        assert_eq!(snippet.chars().count(), SNIPPET_MAX_CHARS + 1);
        let body: String = snippet.chars().take(SNIPPET_MAX_CHARS).collect();
        assert!(
            content.starts_with(&body),
            "truncated text must be a prefix of the collapsed content"
        );
    }

    #[test]
    fn test_snippet_windows_around_middle_keyword() {
        let content = format!("{} needle {}", "a".repeat(200), "b".repeat(200));
        let snippet = snippet_from_content(&content, "NEEDLE");

        assert!(
            snippet.starts_with('…'),
            "windowed snippet should mark the cut head: {snippet}"
        );
        assert!(
            snippet.ends_with('…'),
            "windowed snippet should mark the cut tail: {snippet}"
        );
        assert!(
            snippet.contains("needle"),
            "snippet should contain the keyword (case-insensitive): {snippet}"
        );
        assert!(
            snippet.chars().count() < content.chars().count(),
            "snippet should be shorter than the full content: {snippet}"
        );
    }

    #[test]
    fn test_snippet_thai_loose_tone_finds_keyword() {
        let content = format!("{}ติดตั้งโปรแกรม{}", "ก".repeat(200), "ข".repeat(200));
        // `ติดตัง` drops the tone mark of the content word `ติดตั้ง`.
        let snippet = snippet_from_content(&content, "ติดตัง");

        assert!(
            snippet.starts_with('…'),
            "windowed snippet should mark the cut head: {snippet}"
        );
        assert!(
            snippet.contains("ติดตั้ง"),
            "loose-form match should window the original word: {snippet}"
        );
        assert!(
            snippet.contains("โปรแกรม"),
            "snippet should include the following word: {snippet}"
        );
    }

    #[test]
    fn test_snippet_falls_back_when_keyword_missing() {
        let content = "a".repeat(400);
        let snippet = snippet_from_content(&content, "needle");

        assert!(snippet.starts_with('a'), "snippet: {snippet}");
        assert!(snippet.ends_with('…'), "snippet: {snippet}");
        assert_eq!(snippet.chars().count(), SNIPPET_MAX_CHARS + 1);
    }

    #[test]
    fn test_snippet_short_and_empty_content_do_not_panic() {
        assert_eq!(snippet_from_content("", "needle"), "");
        assert_eq!(snippet_from_content("   \n\t ", "needle"), "");
        assert_eq!(
            snippet_from_content("short needle text", "needle"),
            "short needle text"
        );
        assert_eq!(
            snippet_from_content("😀 needle 😀", "needle"),
            "😀 needle 😀"
        );

        let long_emoji = format!("{}needle{}", "😀".repeat(200), "😀".repeat(200));
        let snippet = snippet_from_content(&long_emoji, "needle");
        assert!(snippet.contains("needle"), "snippet: {snippet}");
    }

    #[test]
    fn test_search_cached_snippet_windows_around_keyword() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let content = format!("{} zorblax {}", "a".repeat(200), "b".repeat(200));
        cache
            .put_page(&make_page("https://example.com/deep", &content, "Deep"))
            .unwrap();

        let items = search_cached(&cache, "zorblax", &CacheSearchOptions::default()).unwrap();
        assert_eq!(items.len(), 1);
        assert!(
            items[0].snippet.contains("zorblax"),
            "snippet: {}",
            items[0].snippet
        );
        assert!(
            items[0].snippet.starts_with('…'),
            "snippet should be windowed around the keyword: {}",
            items[0].snippet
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
