//! Output formatting layer: render search/fetch results as JSON or Markdown,
//! truncate over-long content with a notice, and estimate token counts.
//!
//! The rendering structs live here (instead of importing `server.rs`) so the
//! server can map its MCP argument/result types into them without a circular
//! dependency.

use crate::error::AppError;
use crate::fetcher::FetchedPage;
use serde::Serialize;
use std::collections::HashMap;

/// Supported output formats for tool results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    /// Structured JSON (the historical default).
    #[default]
    Json,
    /// Human-readable Markdown.
    Markdown,
}

impl OutputFormat {
    /// Parse a user-supplied format string (case-insensitive, surrounding
    /// whitespace ignored). Accepts only `"json"` and `"markdown"`.
    pub fn parse(value: &str) -> Result<Self, AppError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "json" => Ok(Self::Json),
            "markdown" => Ok(Self::Markdown),
            _ => Err(AppError::ConfigError(format!(
                "unsupported format '{}': expected 'json' or 'markdown'",
                value.trim()
            ))),
        }
    }
}

/// Truncate `text` to `max_chars` characters, appending a notice when content
/// was removed. The notice states how many characters were dropped.
pub fn truncate_with_notice(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }

    let removed = total - max_chars;
    let mut truncated: String = text.chars().take(max_chars).collect();
    truncated.push_str("\n\n…[เนื้อหาถูกตัดทอน ");
    truncated.push_str(&removed.to_string());
    truncated.push_str(" ตัวอักษร]");
    truncated
}

/// Coarse token estimate: roughly one token per four characters, with a
/// minimum of one token for any non-empty text. This is a rough heuristic,
/// not a real tokenizer.
pub fn estimate_tokens(text: &str) -> usize {
    let chars = text.chars().count();
    if chars == 0 { 0 } else { chars.div_ceil(4) }
}

/// Minimal search-result shape used for rendering.
#[derive(Debug, Clone, Serialize)]
pub struct SearchResultView {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub engine: String,
    pub rank: usize,
    pub category: String,
    pub published: Option<String>,
}

#[derive(Serialize)]
struct SearchJsonResponse<'a> {
    results: &'a [SearchResultView],
    query: &'a str,
    total: usize,
}

/// Render search results in the requested format.
///
/// JSON keeps the exact `{query, total, results[]}` shape the `search` tool has
/// always returned; Markdown produces a readable ranked list.
pub fn format_search_results(
    query: &str,
    results: &[SearchResultView],
    format: OutputFormat,
) -> String {
    match format {
        OutputFormat::Json => {
            let response = SearchJsonResponse {
                results,
                query,
                total: results.len(),
            };
            serde_json::to_string(&response)
                .unwrap_or_else(|_| "{\"error\":\"serialization failed\"}".to_string())
        }
        OutputFormat::Markdown => {
            let mut out = format!("# ผลการค้นหา: {query}\n\nพบ {} รายการ\n", results.len());
            for item in results {
                out.push('\n');
                out.push_str(&format!("{}. [{}]({})\n", item.rank, item.title, item.url));
                if !item.snippet.trim().is_empty() {
                    out.push_str(item.snippet.trim());
                    out.push('\n');
                }
                out.push_str(&format!(
                    "— engine: {} · category: {}",
                    item.engine, item.category
                ));
                if let Some(published) = &item.published {
                    out.push_str(&format!(" · published: {published}"));
                }
                out.push('\n');
            }
            out
        }
    }
}

#[derive(Serialize)]
struct FetchedPageJson<'a> {
    url: &'a str,
    content: &'a str,
    content_type: &'a str,
    title: &'a Option<String>,
    metadata: &'a HashMap<String, String>,
    hash: &'a str,
}

/// Render a fetched page in the requested format.
///
/// JSON keeps the same field layout the `fetch` tool returns; Markdown adds a
/// heading, the URL, the content, and a trailing size/token line.
pub fn format_fetched_page(page: &FetchedPage, format: OutputFormat) -> String {
    match format {
        OutputFormat::Json => {
            let json = FetchedPageJson {
                url: &page.url,
                content: &page.content,
                content_type: &page.content_type,
                title: &page.title,
                metadata: &page.metadata,
                hash: &page.hash,
            };
            serde_json::to_string(&json)
                .unwrap_or_else(|_| "{\"error\":\"serialization failed\"}".to_string())
        }
        OutputFormat::Markdown => {
            let mut out = String::new();
            if let Some(title) = &page.title {
                out.push_str(&format!("# {title}\n\n"));
            }
            out.push_str(&format!("URL: {}\n\n", page.url));
            out.push_str(&page.content);
            out.push_str(&format!(
                "\n\n---\n_content_type: {} · chars: {} · ~{} tokens_\n",
                page.content_type,
                page.content.chars().count(),
                estimate_tokens(&page.content)
            ));
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_view(rank: usize, title: &str, url: &str) -> SearchResultView {
        SearchResultView {
            title: title.to_string(),
            url: url.to_string(),
            snippet: "A snippet with enough text to read.".to_string(),
            engine: "duckduckgo".to_string(),
            rank,
            category: "web".to_string(),
            published: None,
        }
    }

    fn sample_page() -> FetchedPage {
        let mut page = FetchedPage::new(
            "https://example.com/page".to_string(),
            "# Heading\n\nBody text.".to_string(),
            "text/html".to_string(),
            Some("Example Title".to_string()),
        );
        page.metadata
            .insert("extraction_method".to_string(), "reader_mode".to_string());
        page
    }

    #[test]
    fn test_parse_json() {
        assert_eq!(OutputFormat::parse("json").unwrap(), OutputFormat::Json);
        assert_eq!(OutputFormat::parse("  JSON ").unwrap(), OutputFormat::Json);
    }

    #[test]
    fn test_parse_markdown_case_insensitive() {
        assert_eq!(
            OutputFormat::parse("MarkDown").unwrap(),
            OutputFormat::Markdown
        );
    }

    #[test]
    fn test_parse_invalid_lists_accepted_values() {
        let err = OutputFormat::parse("xml").unwrap_err();
        match err {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("json"), "message: {msg}");
                assert!(msg.contains("markdown"), "message: {msg}");
                assert!(msg.contains("xml"), "message: {msg}");
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[test]
    fn test_output_format_default_is_json() {
        assert_eq!(OutputFormat::default(), OutputFormat::Json);
    }

    #[test]
    fn test_truncate_within_limit_returns_unchanged() {
        assert_eq!(truncate_with_notice("short", 10), "short");
    }

    #[test]
    fn test_truncate_exact_boundary_returns_unchanged() {
        assert_eq!(truncate_with_notice("abcd", 4), "abcd");
    }

    #[test]
    fn test_truncate_over_limit_appends_notice() {
        let out = truncate_with_notice("abcdefghij", 4);
        assert!(out.starts_with("abcd"), "out: {out}");
        assert!(out.contains("ตัดทอน"), "out: {out}");
        assert!(out.contains("6 ตัวอักษร"), "out: {out}");
    }

    #[test]
    fn test_estimate_tokens_empty_is_zero() {
        assert_eq!(estimate_tokens(""), 0);
    }

    #[test]
    fn test_estimate_tokens_rounds_up() {
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens("a"), 1);
    }

    #[test]
    fn test_format_search_results_markdown_contains_link_and_metadata() {
        let results = vec![
            sample_view(1, "First Result", "https://example.com/1"),
            sample_view(2, "Second Result", "https://example.com/2"),
        ];
        let out = format_search_results("rust", &results, OutputFormat::Markdown);
        assert!(out.contains("rust"), "out: {out}");
        assert!(
            out.contains("1. [First Result](https://example.com/1)"),
            "out: {out}"
        );
        assert!(
            out.contains("2. [Second Result](https://example.com/2)"),
            "out: {out}"
        );
        assert!(out.contains("engine: duckduckgo"), "out: {out}");
        assert!(out.contains("category: web"), "out: {out}");
    }

    #[test]
    fn test_format_search_results_json_shape() {
        let results = vec![sample_view(1, "Only", "https://example.com/1")];
        let out = format_search_results("rust", &results, OutputFormat::Json);
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["query"], "rust");
        assert_eq!(value["total"], 1);
        assert_eq!(value["results"][0]["title"], "Only");
        assert_eq!(value["results"][0]["rank"], 1);
        assert_eq!(value["results"][0]["published"], serde_json::Value::Null);
    }

    #[test]
    fn test_format_fetched_page_markdown_contains_title_url_and_token_line() {
        let page = sample_page();
        let out = format_fetched_page(&page, OutputFormat::Markdown);
        assert!(out.contains("# Example Title"), "out: {out}");
        assert!(out.contains("URL: https://example.com/page"), "out: {out}");
        assert!(out.contains("Body text."), "out: {out}");
        assert!(out.contains("~"), "out: {out}");
        assert!(out.contains("tokens"), "out: {out}");
    }

    #[test]
    fn test_format_fetched_page_json_shape() {
        let page = sample_page();
        let out = format_fetched_page(&page, OutputFormat::Json);
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["url"], "https://example.com/page");
        assert_eq!(value["title"], "Example Title");
        assert_eq!(value["content_type"], "text/html");
        assert_eq!(value["hash"], page.hash);
        assert_eq!(
            value["metadata"]["extraction_method"],
            "reader_mode".to_string()
        );
    }
}
