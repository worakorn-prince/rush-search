//! Agent summarization backend (off / api / claude-code / codex).
//! Fully offline in tests: the `api` path uses a loopback mock only.

use crate::config::AppConfig;
use crate::error::AppError;
use crate::fetcher::FetchedPage;
use crate::httpfetch::HttpFetcher;
use crate::keystore::Keystore;
use crate::url_safety::is_safe_url;
use serde_json::Value;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;

/// Summarization backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Off,
    Api,
    ClaudeCode,
    Codex,
}

/// Parse a backend string (case-insensitive; `claude_code` accepted).
pub fn parse_backend(raw: &str) -> Result<Backend, AppError> {
    let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
    match normalized.as_str() {
        "off" => Ok(Backend::Off),
        "api" => Ok(Backend::Api),
        "claude-code" => Ok(Backend::ClaudeCode),
        "codex" => Ok(Backend::Codex),
        other => Err(AppError::ConfigError(format!(
            "unknown agent backend '{other}': expected off/api/claude-code/codex"
        ))),
    }
}

/// Build the summarization prompt for a query plus fetched pages.
///
/// Context per page: `[n] URL\n<title>\n<content cut to 2000 chars>`.
/// Total context is capped at 12,000 characters.
pub fn build_prompt(query: &str, pages: &[FetchedPage]) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(pages.len() + 3);
    parts.push(
        "You are a research assistant. Answer concisely in the same language as the query.\
         Use ONLY the provided context. Cite sources as [1], [2], ... matching the context numbering.\
         If the answer is not supported by the context, say so.\n\nQUERY:\n".to_string(),
    );
    parts.push(query.to_string());
    parts.push("\n\nCONTEXT:\n".to_string());
    let mut total = 0usize;
    for (i, page) in pages.iter().enumerate() {
        let n = i + 1;
        let content = page.content.chars().take(2000).collect::<String>();
        let entry = format!(
            "[{n}] {}\n{}\n{}\n\n",
            page.url,
            page.title.as_deref().unwrap_or(""),
            content
        );
        if total + entry.chars().count() > 12000 {
            break;
        }
        total += entry.chars().count();
        parts.push(entry);
    }
    parts.push("\nAnswer with citations:".to_string());
    parts.concat()
}

/// Weight of one query-token occurrence in a page title, relative to one
/// occurrence in the page content.
const TITLE_TOKEN_WEIGHT: usize = 10;

/// Per-token cap for content occurrences so a very long page cannot drown
/// out title matches by sheer repetition alone.
const CONTENT_TOKEN_CAP: usize = 20;

/// Relevance score of `page` for the tokenized `query_tokens`: title hits
/// outweigh plain content hits. Tokenization uses
/// [`crate::thai::word_tokens`] (the same segmentation as FTS indexing, so
/// Thai queries match Thai pages). Empty title/content simply score 0.
fn page_relevance_score(query_tokens: &[String], page: &FetchedPage) -> usize {
    if query_tokens.is_empty() {
        return 0;
    }
    let title_tokens = crate::thai::word_tokens(page.title.as_deref().unwrap_or(""));
    let content_tokens = crate::thai::word_tokens(&page.content);
    let mut score = 0usize;
    for query_token in query_tokens {
        let title_hits = title_tokens.iter().filter(|t| *t == query_token).count();
        let content_hits = content_tokens
            .iter()
            .filter(|t| *t == query_token)
            .count()
            .min(CONTENT_TOKEN_CAP);
        score += title_hits * TITLE_TOKEN_WEIGHT + content_hits;
    }
    score
}

/// Rank fetched `pages` by relevance to `query`, most relevant first.
///
/// Scoring: query tokens (tokenized with [`crate::thai::word_tokens`]) are
/// matched against each page's title and content tokens; a title occurrence
/// outweighs a content occurrence. Ties keep the original order (stable).
/// Pure function — no network access — so it can be unit-tested directly.
/// The caller truncates the ranked list to the desired length, and the
/// resulting order defines the `[1]`, `[2]`, ... citation numbering.
pub fn rank_pages_by_query(query: &str, pages: &[FetchedPage]) -> Vec<FetchedPage> {
    let query_tokens = crate::thai::word_tokens(query);
    let mut scored: Vec<(usize, FetchedPage)> = pages
        .iter()
        .map(|page| (page_relevance_score(&query_tokens, page), page.clone()))
        .collect();
    // `sort_by` on a slice is stable, so equal scores keep input order.
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.into_iter().map(|(_, page)| page).collect()
}

/// Rank `pages` by relevance to `query` (see [`rank_pages_by_query`]) and
/// keep only the top `limit` pages.
pub fn rank_pages_by_query_limited(
    query: &str,
    pages: &[FetchedPage],
    limit: usize,
) -> Vec<FetchedPage> {
    let mut ranked = rank_pages_by_query(query, pages);
    ranked.truncate(limit);
    ranked
}

/// Build the CLI command for a CLI-backed backend (None for Off / Api).
/// Prompt is sent on stdin; no shell interpolation is used.
pub fn build_cli_command(backend: &Backend) -> Option<(String, Vec<String>)> {
    match backend {
        Backend::ClaudeCode => Some(("claude".to_string(), vec!["--print".to_string()])),
        Backend::Codex => Some(("codex".to_string(), vec!["exec".to_string()])),
        _ => None,
    }
}

/// Format a final answer with sources as Markdown.
pub fn format_answer(_query: &str, answer: &str, pages: &[FetchedPage]) -> String {
    let mut out = String::new();
    out.push_str("## คำตอบ\n");
    out.push_str(answer);
    out.push_str("\n\n## แหล่งอ้างอิง\n");
    for (i, page) in pages.iter().enumerate() {
        let title = page.title.as_deref().unwrap_or(page.url.as_str());
        out.push_str(&format!("[{}] {} — {}\n", i + 1, title, page.url));
    }
    out
}

/// Summarize search results through the configured backend.
pub async fn summarize(
    http: &HttpFetcher,
    config: &AppConfig,
    keystore: &Keystore,
    query: &str,
    pages: &[FetchedPage],
) -> Result<String, AppError> {
    let backend = parse_backend(&config.agent.agent_backend)?;
    match backend {
        Backend::Off => Err(AppError::ConfigError(
            "agent backend is off; set RUSH_SEARCH_AGENT_BACKEND=api|claude-code|codex".to_string(),
        )),
        Backend::Api => summarize_api(http, config, keystore, query, pages).await,
        Backend::ClaudeCode | Backend::Codex => summarize_cli(config, backend, query, pages).await,
    }
}

async fn summarize_api(
    http: &HttpFetcher,
    config: &AppConfig,
    keystore: &Keystore,
    query: &str,
    pages: &[FetchedPage],
) -> Result<String, AppError> {
    let key = keystore.get("agent_api_key").ok_or_else(|| {
        AppError::ConfigError(
            "agent api key not set; set RUSH_SEARCH_AGENT_API_KEY or keystore agent_api_key"
                .to_string(),
        )
    })?;
    let url = &config.agent.api_url;
    is_safe_url(url, config)?;
    let prompt = build_prompt(query, pages);
    let json_value = serde_json::json!({
        "model": config.agent.model,
        "messages": [
            {"role": "system", "content": "You are a research assistant. Answer concisely. Cite sources as [1],[2] based only on the provided context."},
            {"role": "user", "content": prompt},
        ],
        "temperature": 0.2,
    });
    let body = serde_json::to_string(&json_value).map_err(AppError::SerializeError)?;
    let timeout_secs = config.agent.timeout_seconds;
    let response = timeout(
        Duration::from_secs(timeout_secs),
        http.client()
            .post(url)
            .header("Authorization", format!("Bearer {key}"))
            .header("Content-Type", "application/json")
            .body(body)
            .send(),
    )
    .await
    .map_err(|_| AppError::ConfigError("agent api request timed out".to_string()))?
    .map_err(|e| AppError::FetchError(e.to_string()))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| AppError::FetchError(e.to_string()))?;
    if !status.is_success() {
        return Err(AppError::FetchError(format!(
            "agent api returned {status}: {text}"
        )));
    }
    let value: Value = serde_json::from_str(&text).map_err(AppError::SerializeError)?;
    let content = value
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|c| c.get("content"))
        .and_then(|c| c.as_str())
        .ok_or_else(|| {
            AppError::ConfigError("agent api response missing choices[0].message/content".into())
        })?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(AppError::ConfigError(
            "agent api returned empty content".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

async fn summarize_cli(
    config: &AppConfig,
    backend: Backend,
    query: &str,
    pages: &[FetchedPage],
) -> Result<String, AppError> {
    let (cmd, args) = build_cli_command(&backend)
        .ok_or_else(|| AppError::ConfigError(format!("no CLI command for backend {backend:?}")))?;
    let prompt = build_prompt(query, pages);
    let timeout_secs = config.agent.timeout_seconds;
    let mut child = tokio::process::Command::new(&cmd)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AppError::ConfigError(format!("failed to spawn '{cmd}': {e}")))?;
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| AppError::ConfigError(format!("failed to open stdin for '{cmd}'")))?;
        stdin.write_all(prompt.as_bytes()).await.map_err(|e| {
            AppError::ConfigError(format!("failed to write prompt to '{cmd}': {e}"))
        })?;
        let _ = stdin;
    }
    let output = timeout(Duration::from_secs(timeout_secs), child.wait_with_output())
        .await
        .map_err(|_| AppError::ConfigError(format!("{cmd} timed out after {timeout_secs}s")))?
        .map_err(|e| AppError::ConfigError(format!("failed to wait for '{cmd}': {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::ConfigError(format!(
            "{cmd} exited with {}: {stderr}",
            output.status.code().unwrap_or(-1)
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(AppError::ConfigError(format!(
            "{cmd} returned empty output"
        )));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use tempfile::TempDir;

    fn test_config() -> AppConfig {
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = true;
        config
    }

    fn test_http_fetcher(config: &AppConfig) -> HttpFetcher {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client builds");
        HttpFetcher::new(client, config)
    }

    fn spawn_mock_openai() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let body = r#"{"choices":[{"message":{"content":"สรุป: Rust เร็วและปลอดภัย [1]"}}]}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/v1/chat/completions")
    }

    #[test]
    fn test_parse_backend_variants() {
        assert_eq!(parse_backend("off").unwrap(), Backend::Off);
        assert_eq!(parse_backend("OFF").unwrap(), Backend::Off);
        assert_eq!(parse_backend("api").unwrap(), Backend::Api);
        assert_eq!(parse_backend("API").unwrap(), Backend::Api);
        assert_eq!(parse_backend("claude-code").unwrap(), Backend::ClaudeCode);
        assert_eq!(parse_backend("claude_code").unwrap(), Backend::ClaudeCode);
        assert_eq!(parse_backend("Claude-Code").unwrap(), Backend::ClaudeCode);
        assert_eq!(parse_backend("codex").unwrap(), Backend::Codex);
        assert!(parse_backend("unknown").is_err());
        assert!(parse_backend("").is_err());
    }

    #[test]
    fn test_build_prompt_contains_query_urls_and_citations() {
        let pages = vec![
            FetchedPage::new(
                "https://example.com/a".to_string(),
                "x".repeat(3000),
                "text/html".to_string(),
                Some("Page A".to_string()),
            ),
            FetchedPage::new(
                "https://example.com/b".to_string(),
                "short".to_string(),
                "text/plain".to_string(),
                None,
            ),
        ];
        let prompt = build_prompt("what is rust?", &pages);
        assert!(prompt.contains("what is rust?"));
        assert!(prompt.contains("https://example.com/a"));
        assert!(prompt.contains("https://example.com/b"));
        assert!(prompt.contains("[1]"));
        assert!(prompt.contains("[2]"));
        assert!(prompt.contains("Page A"));
        let x_run = "x".repeat(2000);
        assert!(
            prompt.contains(&x_run),
            "page content must contain 2000-char run (truncation working)"
        );
        assert!(
            !prompt.contains(&"x".repeat(2001)),
            "page content must not exceed 2000 chars"
        );
    }

    #[tokio::test]
    async fn test_summarize_off_returns_error() {
        let config = test_config();
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("keystore.json");
        fs::write(&path, "{}").unwrap();
        let keystore = Keystore::new(path);
        let http = test_http_fetcher(&config);
        let result = summarize(&http, &config, &keystore, "q", &[]).await;
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("agent backend is off"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_summarize_api_without_key_errors() {
        let mut config = test_config();
        config.agent.agent_backend = "api".to_string();
        config.agent.api_url = "http://127.0.0.1:1/v1/chat/completions".to_string();
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("keystore.json");
        fs::write(&path, "{}").unwrap();
        let keystore = Keystore::new(path);
        let http = test_http_fetcher(&config);
        let result = summarize(&http, &config, &keystore, "q", &[]).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_summarize_api_parses_loopback_response() {
        let url = spawn_mock_openai();
        let mut config = test_config();
        config.agent.agent_backend = "api".to_string();
        config.agent.api_url = url;
        config.agent.api_key = Some("test-key".to_string());
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("keystore.json");
        fs::write(&path, r#"{"agent_api_key":"file-key"}"#).unwrap();
        let keystore = Keystore::new(path);
        let http = test_http_fetcher(&config);
        let pages = vec![FetchedPage::new(
            "https://example.com/a".to_string(),
            "Rust is a systems programming language focused on safety, speed, and concurrency."
                .to_string(),
            "text/html".to_string(),
            Some("Rust Page".to_string()),
        )];
        let answer = summarize(&http, &config, &keystore, "what is rust?", &pages)
            .await
            .expect("summarize should succeed");
        assert!(!answer.is_empty());
        assert!(answer.contains("Rust"));
    }

    #[test]
    fn test_build_cli_command_variants() {
        assert_eq!(
            build_cli_command(&Backend::ClaudeCode),
            Some(("claude".to_string(), vec!["--print".to_string()]))
        );
        assert_eq!(
            build_cli_command(&Backend::Codex),
            Some(("codex".to_string(), vec!["exec".to_string()]))
        );
        assert_eq!(build_cli_command(&Backend::Off), None);
        assert_eq!(build_cli_command(&Backend::Api), None);
    }

    #[test]
    fn test_format_answer_markdown_sources() {
        let pages = vec![
            FetchedPage::new(
                "https://example.com/a".to_string(),
                "content a".to_string(),
                "text/html".to_string(),
                Some("Title A".to_string()),
            ),
            FetchedPage::new(
                "https://example.com/b".to_string(),
                "content b".to_string(),
                "text/plain".to_string(),
                None,
            ),
        ];
        let out = format_answer("q", "The answer is 42 [1][2].", &pages);
        assert!(out.starts_with("## คำตอบ\n"));
        assert!(out.contains("The answer is 42 [1][2]."));
        assert!(out.contains("## แหล่งอ้างอิง\n"));
        assert!(out.contains("[1] Title A — https://example.com/a"));
        assert!(out.contains("[2] https://example.com/b — https://example.com/b"));
    }

    fn ranked_page(url: &str, title: Option<&str>, content: &str) -> FetchedPage {
        FetchedPage::new(
            url.to_string(),
            content.to_string(),
            "text/html".to_string(),
            title.map(|t| t.to_string()),
        )
    }

    #[test]
    fn test_rank_pages_most_relevant_first_from_tail() {
        let pages = vec![
            ranked_page(
                "https://example.com/cooking",
                Some("Cooking recipes"),
                "pasta tomato recipes for dinner tonight",
            ),
            ranked_page(
                "https://example.com/mid",
                Some("Rust intro"),
                "rust is a language",
            ),
            ranked_page(
                "https://example.com/best",
                Some("Rust programming language guide"),
                "rust programming language rust programming language",
            ),
        ];
        let ranked = rank_pages_by_query("rust programming language", &pages);
        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0].url, "https://example.com/best");
        assert_eq!(ranked[1].url, "https://example.com/mid");
        assert_eq!(ranked[2].url, "https://example.com/cooking");
    }

    #[test]
    fn test_rank_pages_title_match_outweighs_content() {
        let pages = vec![
            ranked_page(
                "https://example.com/content-only",
                Some("Unrelated notes"),
                "rust rust rust rust rust",
            ),
            ranked_page(
                "https://example.com/title-match",
                Some("Rust"),
                "short body",
            ),
        ];
        let ranked = rank_pages_by_query("rust", &pages);
        assert_eq!(ranked[0].url, "https://example.com/title-match");
    }

    #[test]
    fn test_rank_pages_thai_tone_query_matches() {
        let pages = vec![
            ranked_page(
                "https://example.com/cooking-th",
                Some("สูตรอาหาร"),
                "วิธีทำpad thai ให้อร่อยและเผ็ด",
            ),
            ranked_page(
                "https://example.com/install-th",
                Some("คู่มือการใช้งาน"),
                "วิธีติดตั้งโปรแกรมสำหรับผู้เริ่มต้น ดาวน์โหลดแล้วติดตั้งโปรแกรมให้เสร็จ",
            ),
        ];
        let ranked = rank_pages_by_query("วิธีติดตั้งโปรแกรม", &pages);
        assert_eq!(ranked[0].url, "https://example.com/install-th");
        assert_eq!(ranked[1].url, "https://example.com/cooking-th");
    }

    #[test]
    fn test_rank_pages_empty_content_does_not_panic() {
        let pages = vec![
            ranked_page("https://example.com/empty", None, ""),
            ranked_page(
                "https://example.com/relevant",
                Some("Rust"),
                "rust rust rust",
            ),
            ranked_page("https://example.com/blank-title", Some(""), ""),
        ];
        let ranked = rank_pages_by_query("rust", &pages);
        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0].url, "https://example.com/relevant");
        // Zero-score pages keep their relative input order at the tail.
        assert_eq!(ranked[1].url, "https://example.com/empty");
        assert_eq!(ranked[2].url, "https://example.com/blank-title");
    }

    #[test]
    fn test_rank_pages_limited_truncates_after_ranking() {
        let pages = vec![
            ranked_page(
                "https://example.com/cooking",
                Some("Cooking"),
                "pasta recipes",
            ),
            ranked_page(
                "https://example.com/best",
                Some("Rust programming language"),
                "rust programming language",
            ),
            ranked_page("https://example.com/mid", Some("Notes"), "rust programming"),
        ];
        let ranked = rank_pages_by_query_limited("rust programming language", &pages, 2);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].url, "https://example.com/best");
        assert_eq!(ranked[1].url, "https://example.com/mid");
    }

    #[test]
    fn test_rank_pages_ties_keep_original_order() {
        let pages = vec![
            ranked_page("https://example.com/a", Some("One"), "nothing here"),
            ranked_page("https://example.com/b", Some("Two"), "nothing here either"),
        ];
        let ranked = rank_pages_by_query("rust", &pages);
        assert_eq!(ranked[0].url, "https://example.com/a");
        assert_eq!(ranked[1].url, "https://example.com/b");
        // Empty query tokenizes to nothing: order is preserved, no panic.
        let ranked = rank_pages_by_query("!!!", &pages);
        assert_eq!(ranked[0].url, "https://example.com/a");
    }
}
