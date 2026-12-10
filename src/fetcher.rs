//! High-level fetch layer: orchestrates HTTP fetching, SSRF guard, reader-mode extraction,
//! caching, and concurrent batch fetching with semaphore-based concurrency control.

use crate::browser::BrowserRenderer;
use crate::cache::{Cache, CachedPage};
use crate::config::AppConfig;
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use crate::reader::extract_main_content;
use crate::url_safety::is_safe_url;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Result of a successful fetch operation.
#[derive(Debug, Clone)]
pub struct FetchedPage {
    pub url: String,
    pub content: String,
    pub content_type: String,
    pub title: Option<String>,
    pub metadata: HashMap<String, String>,
    pub hash: String,
}

impl FetchedPage {
    /// Create a new FetchedPage from raw content.
    pub fn new(url: String, content: String, content_type: String, title: Option<String>) -> Self {
        let hash = Self::compute_hash(&content);
        Self {
            url,
            content,
            content_type,
            title,
            metadata: HashMap::new(),
            hash,
        }
    }

    /// Compute SHA-256 hash of content.
    fn compute_hash(content: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        let result = hasher.finalize();
        Self::bytes_to_hex(&result)
    }

    /// Convert bytes to hex string.
    fn bytes_to_hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            s.push_str(&format!("{:02x}", b));
        }
        s
    }
}

/// High-level fetcher that coordinates HTTP fetching, SSRF checking, reader-mode,
/// caching, and concurrency control.
#[derive(Debug, Clone)]
pub struct Fetcher {
    http_fetcher: HttpFetcher,
    cache: Arc<Cache>,
    config: AppConfig,
    semaphore: Arc<Semaphore>,
    browser: Option<BrowserRenderer>,
}

impl Fetcher {
    /// Create a new fetcher with the given configuration.
    ///
    /// The underlying `HttpFetcher` builds its own client with
    /// `redirect::Policy::none()` so every redirect hop passes the SSRF guard.
    pub fn new(config: &AppConfig, cache: Arc<Cache>) -> Result<Self, AppError> {
        let http_fetcher = HttpFetcher::from_config(config)?;
        let semaphore = Arc::new(Semaphore::new(config.network.max_concurrent_fetch));
        let browser = if config.browser.enabled {
            Some(BrowserRenderer::new(config))
        } else {
            None
        };

        Ok(Self {
            http_fetcher,
            cache,
            config: config.clone(),
            semaphore,
            browser,
        })
    }

    /// Fetch a single URL, applying SSRF guard, cache lookup, HTTP fetch,
    /// reader-mode extraction (for HTML), and caching.
    ///
    /// The extracted content is truncated to `max_chars` characters when given,
    /// otherwise to `config.safety.max_content_chars`.
    pub async fn fetch(&self, url: &str) -> Result<FetchedPage, AppError> {
        self.fetch_with_limit(url, None).await
    }

    /// Fetch a single URL with an explicit content-character limit.
    ///
    /// `max_chars` overrides `config.safety.max_content_chars` for this call only.
    pub async fn fetch_with_limit(
        &self,
        url: &str,
        max_chars: Option<usize>,
    ) -> Result<FetchedPage, AppError> {
        // 1. SSRF guard
        is_safe_url(url, &self.config)?;

        // 2. Check cache
        if let Some(cached) = self.cache.get_page_async(url).await? {
            tracing::debug!(url, "cache hit");
            let mut page = self.cached_page_to_fetched(cached);
            self.apply_limit(&mut page, max_chars);
            return Ok(page);
        }

        // 3. Acquire semaphore for concurrency control
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| AppError::FetchError("semaphore closed".to_string()))?;

        // 4. Fetch via HTTP
        let (content, content_type) = self.fetch_raw(url).await?;

        // 5. Process based on content type
        let (mut final_content, mut title, mut metadata) =
            self.process_content(url, &content, &content_type).await?;

        // 5b. Browser fallback for HTML that extracted too little content.
        let mime = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let browser_fallback = (mime == "text/html" || mime == "application/xhtml+xml")
            && self.config.browser.enabled
            && self.browser.as_ref().is_some_and(|b| b.is_available())
            && final_content.chars().count() < 200;
        if browser_fallback {
            if let Ok(rendered) = self.browser.as_ref().unwrap().render(url).await {
                match extract_main_content(&rendered, url) {
                    Ok(reader_output) if !reader_output.markdown.is_empty() => {
                        final_content = reader_output.markdown;
                        title = reader_output.title.clone();
                        metadata.insert("extraction_method".to_string(), "browser".to_string());
                        if let Some(ref t) = reader_output.title {
                            metadata.insert("original_title".to_string(), t.clone());
                        }
                    }
                    _ => {
                        tracing::warn!(
                            url,
                            "browser render extraction failed, keeping HTTP result"
                        );
                    }
                }
            } else {
                tracing::warn!(url, "browser render failed, keeping HTTP result");
            }
        }

        // 6. Create fetched page
        let mut page = FetchedPage::new(url.to_string(), final_content, content_type, title);
        page.metadata = metadata;

        // 7. Cache the result (untruncated, so later calls can pick another limit)
        self.cache.put_page_async(&page).await?;

        // 8. Apply the requested character limit to the returned page
        self.apply_limit(&mut page, max_chars);

        Ok(page)
    }

    /// Truncate the page content to the effective character limit.
    fn apply_limit(&self, page: &mut FetchedPage, max_chars: Option<usize>) {
        let limit = max_chars.unwrap_or(self.config.safety.max_content_chars);
        if page.content.chars().count() > limit {
            tracing::debug!(
                url = %page.url,
                limit,
                "content truncated to max_content_chars"
            );
            page.content = page.content.chars().take(limit).collect();
            page.hash = FetchedPage::compute_hash(&page.content);
        }
    }

    /// Fetch multiple URLs concurrently with bounded concurrency.
    pub async fn fetch_batch(&self, urls: &[String]) -> Vec<Result<FetchedPage, AppError>> {
        self.fetch_batch_with_limit(urls, None).await
    }

    /// Fetch multiple URLs concurrently with an explicit content-character limit.
    pub async fn fetch_batch_with_limit(
        &self,
        urls: &[String],
        max_chars: Option<usize>,
    ) -> Vec<Result<FetchedPage, AppError>> {
        let mut handles = Vec::new();

        for url in urls {
            let fetcher = self.clone();
            let url = url.clone();
            handles.push(tokio::spawn(async move {
                fetcher.fetch_with_limit(&url, max_chars).await
            }));
        }

        let mut results = Vec::with_capacity(urls.len());
        for handle in handles {
            match handle.await {
                Ok(result) => results.push(result),
                Err(e) => results.push(Err(AppError::FetchError(format!("task join error: {e}")))),
            }
        }

        results
    }

    /// Raw HTTP fetch returning content and content-type.
    ///
    /// The download is capped at `max_body_bytes` so a hostile server cannot
    /// stream an unbounded body into memory.
    async fn fetch_raw(&self, url: &str) -> Result<(String, String), AppError> {
        let max_body_bytes = self
            .config
            .safety
            .max_content_chars
            .saturating_mul(8)
            .max(64 * 1024);
        let (text, content_type) = self
            .http_fetcher
            .fetch_text_with_type(url, max_body_bytes)
            .await?;
        let content_type = content_type.unwrap_or_else(|| "application/octet-stream".to_string());

        Ok((text, content_type))
    }

    /// Process content based on content-type.
    async fn process_content(
        &self,
        url: &str,
        content: &str,
        content_type: &str,
    ) -> Result<(String, Option<String>, HashMap<String, String>), AppError> {
        let mime = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        if mime == "text/html" || mime == "application/xhtml+xml" {
            // HTML: apply reader-mode extraction
            let reader_output = extract_main_content(content, url)?;
            let mut metadata = HashMap::new();
            metadata.insert("extraction_method".to_string(), "reader_mode".to_string());
            if let Some(ref title) = reader_output.title {
                metadata.insert("original_title".to_string(), title.clone());
            }
            Ok((reader_output.markdown, reader_output.title, metadata))
        } else if mime.starts_with("text/")
            || crate::httpfetch::is_text_content_type(Some(content_type))
        {
            // Other text types: return as-is with basic metadata
            let mut metadata = HashMap::new();
            metadata.insert("extraction_method".to_string(), "raw_text".to_string());
            Ok((content.to_string(), None, metadata))
        } else {
            // Binary types: not supported for content extraction
            Err(AppError::FetchError(format!(
                "unsupported content-type '{}' for {}",
                content_type, url
            )))
        }
    }

    /// Convert a cached page to a FetchedPage.
    fn cached_page_to_fetched(&self, cached: CachedPage) -> FetchedPage {
        let mut page = FetchedPage::new(
            cached.url,
            cached.content,
            cached.content_type,
            cached.title,
        );
        page.hash = cached.content_hash;
        page.metadata
            .insert("source".to_string(), "cache".to_string());
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn test_config() -> AppConfig {
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = true; // Allow localhost for tests
        config.safety.max_content_chars = 10000;
        config.network.max_concurrent_fetch = 4;
        config
    }

    fn spawn_test_server(response: &str, content_type: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let response = response.to_string();
        let content_type = content_type.to_string();

        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let http_response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    content_type,
                    response.len(),
                    response
                );
                let _ = stream.write_all(http_response.as_bytes());
                let _ = stream.flush();
            }
        });

        format!("http://{addr}/page")
    }

    #[tokio::test]
    async fn test_fetcher_html_reader_mode() {
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let html = r#"
            <html>
                <head><title>Test Article</title></head>
                <body>
                    <header>Header</header>
                    <main>
                        <article>
                            <h1>Main Title</h1>
                            <p>First paragraph with <strong>bold</strong> text.</p>
                            <h2>Subheading</h2>
                            <p>Second paragraph.</p>
                        </article>
                    </main>
                    <footer>Footer</footer>
                </body>
            </html>
        "#;

        let url = spawn_test_server(html, "text/html; charset=utf-8");
        let page = fetcher.fetch(&url).await.unwrap();

        assert!(page.content.contains("# Main Title"));
        assert!(page.content.contains("First paragraph"));
        assert!(page.content.contains("**bold**"));
        assert!(page.content.contains("## Subheading"));
        assert!(page.content.contains("Second paragraph"));
        assert!(!page.content.contains("Header"));
        assert!(!page.content.contains("Footer"));
        assert_eq!(page.title, Some("Test Article".to_string()));
        assert!(!page.hash.is_empty());
    }

    #[tokio::test]
    async fn test_fetcher_text_plain() {
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let text = "Plain text content\nwith multiple lines.";
        let url = spawn_test_server(text, "text/plain; charset=utf-8");
        let page = fetcher.fetch(&url).await.unwrap();

        assert_eq!(page.content, text);
        assert_eq!(page.content_type, "text/plain; charset=utf-8");
        assert!(page.title.is_none());
    }

    #[tokio::test]
    async fn test_fetcher_cache_hit() {
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let html = "<html><body><main><h1>Cached</h1><p>Content</p></main></body></html>";
        let url = spawn_test_server(html, "text/html");

        // First fetch
        let page1 = fetcher.fetch(&url).await.unwrap();
        assert!(!page1.metadata.contains_key("source"));

        // Second fetch should hit cache
        let page2 = fetcher.fetch(&url).await.unwrap();
        assert_eq!(page2.metadata.get("source"), Some(&"cache".to_string()));
        assert_eq!(page1.hash, page2.hash);
    }

    #[tokio::test]
    async fn test_fetcher_ssrf_blocked() {
        let mut config = test_config();
        config.safety.allow_private_hosts = false;
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let result = fetcher.fetch("http://127.0.0.1/").await;
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::UnsafeURLError(msg) => {
                assert!(msg.contains("loopback"));
            }
            other => panic!("expected UnsafeURLError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_fetcher_batch() {
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let html1 = "<html><body><main><h1>Page 1</h1><p>Content 1</p></main></body></html>";
        let html2 = "<html><body><main><h1>Page 2</h1><p>Content 2</p></main></body></html>";
        let url1 = spawn_test_server(html1, "text/html");
        let url2 = spawn_test_server(html2, "text/html");

        let urls = vec![url1, url2];
        let results = fetcher.fetch_batch(&urls).await;

        assert_eq!(results.len(), 2);
        assert!(results[0].is_ok());
        assert!(results[1].is_ok());
        assert!(results[0].as_ref().unwrap().content.contains("Page 1"));
        assert!(results[1].as_ref().unwrap().content.contains("Page 2"));
    }

    #[tokio::test]
    async fn test_fetcher_batch_concurrency_limit() {
        let mut config = test_config();
        config.network.max_concurrent_fetch = 2;
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        // Create 4 URLs with delay to test concurrency
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            for _ in 0..4 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 8192];
                    let _ = stream.read(&mut buf);
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 25\r\nConnection: close\r\n\r\n<html><body>Delayed</body></html>";
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        });

        let urls: Vec<String> = (0..4).map(|_| format!("http://{addr}/page")).collect();
        let started = std::time::Instant::now();
        let results = fetcher.fetch_batch(&urls).await;
        let elapsed = started.elapsed();

        assert_eq!(results.len(), 4);
        assert!(results.iter().all(|r| r.is_ok()));

        // With concurrency limit of 2 and 50ms delay each, should take ~100ms
        // (2 batches of 2), not 200ms (4 sequential)
        assert!(elapsed >= std::time::Duration::from_millis(80));
    }

    #[tokio::test]
    async fn test_fetcher_rejects_binary_content() {
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let url = spawn_test_server("\x00\x01\x02", "application/octet-stream");
        let result = fetcher.fetch(&url).await;

        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::FetchError(msg) => {
                assert!(msg.contains("unsupported content-type"));
            }
            other => panic!("expected FetchError, got {other:?}"),
        }
    }

    #[test]
    fn test_fetched_page_hash() {
        let page = FetchedPage::new(
            "https://example.com".to_string(),
            "test content".to_string(),
            "text/html".to_string(),
            Some("Title".to_string()),
        );
        assert!(!page.hash.is_empty());
        assert_eq!(page.hash.len(), 64); // SHA-256 hex

        // Same content should produce same hash
        let page2 = FetchedPage::new(
            "https://example.com/2".to_string(),
            "test content".to_string(),
            "text/html".to_string(),
            Some("Title".to_string()),
        );
        assert_eq!(page.hash, page2.hash);
    }

    #[tokio::test]
    async fn test_fetch_with_limit_truncates_content() {
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let html = "<html><body><main><h1>Title</h1><p>abcdefghijklmnopqrstuvwxyz</p></main></body></html>";
        let url = spawn_test_server(html, "text/html");

        let page = fetcher.fetch_with_limit(&url, Some(10)).await.unwrap();
        assert_eq!(page.content.chars().count(), 10);
        // Hash must match the truncated content.
        let expected_hash = FetchedPage::compute_hash(&page.content);
        assert_eq!(page.hash, expected_hash);
    }

    #[tokio::test]
    async fn test_fetch_uses_config_max_content_chars() {
        let mut config = test_config();
        config.safety.max_content_chars = 12;
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let html = "<html><body><main><h1>Title</h1><p>abcdefghijklmnopqrstuvwxyz</p></main></body></html>";
        let url = spawn_test_server(html, "text/html");

        let page = fetcher.fetch(&url).await.unwrap();
        assert_eq!(page.content.chars().count(), 12);
    }

    #[tokio::test]
    async fn test_fetch_batch_with_limit_truncates_all_pages() {
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let html1 = "<html><body><main><h1>Page 1</h1><p>abcdefghijklmnop</p></main></body></html>";
        let html2 = "<html><body><main><h1>Page 2</h1><p>qrstuvwxyz123456</p></main></body></html>";
        let url1 = spawn_test_server(html1, "text/html");
        let url2 = spawn_test_server(html2, "text/html");

        let urls = vec![url1, url2];
        let results = fetcher.fetch_batch_with_limit(&urls, Some(8)).await;

        assert_eq!(results.len(), 2);
        for result in &results {
            let page = result.as_ref().unwrap();
            assert_eq!(page.content.chars().count(), 8);
        }
    }

    #[tokio::test]
    async fn test_fetch_rejects_oversized_body() {
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        // max_content_chars = 10000 -> body cap = max(10000 * 8, 64 KiB) = 80 KB
        let big = "x".repeat(200_000);
        let url = spawn_test_server(&big, "text/plain");

        let result = fetcher.fetch(&url).await;
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::FetchError(msg) => {
                assert!(msg.contains("too large"), "got: {msg}");
            }
            other => panic!("expected FetchError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_browser_fallback_disabled_keeps_http_result() {
        // Default config has browser.enabled = false, so no browser call happens.
        let config = test_config();
        assert!(!config.browser.enabled);
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();
        assert!(fetcher.browser.is_none());

        let html = "<html><body><main><h1>Fallback Test</h1><p>Content</p></main></body></html>";
        let url = spawn_test_server(html, "text/html");
        let page = fetcher.fetch(&url).await.unwrap();
        assert!(page.content.contains("Fallback Test"));
        assert_eq!(
            page.metadata.get("extraction_method"),
            Some(&"reader_mode".to_string())
        );
    }
}
