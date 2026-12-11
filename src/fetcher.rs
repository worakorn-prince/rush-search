//! High-level fetch layer: orchestrates HTTP fetching, SSRF guard, reader-mode extraction,
//! caching, and concurrent batch fetching with semaphore-based concurrency control.

use crate::browser::BrowserRenderer;
use crate::cache::{Cache, CachedPage};
use crate::config::AppConfig;
use crate::error::AppError;
use crate::httpfetch::{HttpFetcher, decode_body, parse_image_info};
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

/// ตัวเลือกต่อครั้งสำหรับ `fetch` / `fetch_batch`
#[derive(Debug, Clone, Copy, Default)]
pub struct FetchOptions {
    /// จำนวนตัวอักษรสูงสุดที่จะคืน (`None` = ใช้ `config.safety.max_content_chars`)
    pub max_chars: Option<usize>,
    /// บังคับใช้ผลเรนเดอร์ของเบราว์เซอร์เป็นหลักแทน heuristic เดิม (ค่าเริ่มต้น false)
    pub force_browser: bool,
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
        self.fetch_with_options(url, &FetchOptions::default()).await
    }

    /// Fetch a single URL with an explicit content-character limit.
    ///
    /// `max_chars` overrides `config.safety.max_content_chars` for this call only.
    pub async fn fetch_with_limit(
        &self,
        url: &str,
        max_chars: Option<usize>,
    ) -> Result<FetchedPage, AppError> {
        self.fetch_with_options(
            url,
            &FetchOptions {
                max_chars,
                force_browser: false,
            },
        )
        .await
    }

    /// Fetch a single URL with per-call options.
    ///
    /// เมื่อ `force_browser` เป็นจริงและเบราว์เซอร์พร้อมใช้งาน ผลเรนเดอร์จะถูกใช้
    /// เป็นหลักแทน heuristic เดิม (HTML สั้นกว่า 200 ตัวอักษร) และแคชถูกข้าม;
    /// ถ้าเบราว์เซอร์ไม่พร้อมหรือเรนเดอร์พัง จะใช้ผล HTTP เดิมพร้อม `warn`
    /// (การเรียกนี้ไม่ล้มเพราะเหตุผลดังกล่าว)
    pub async fn fetch_with_options(
        &self,
        url: &str,
        options: &FetchOptions,
    ) -> Result<FetchedPage, AppError> {
        let max_chars = options.max_chars;
        // 1. SSRF guard
        is_safe_url(url, &self.config)?;

        // 2. Check cache (force_browser ข้ามแคชเพื่อให้ผลเรนเดอร์เป็นหลักจริง)
        if !options.force_browser {
            if let Some(cached) = self.cache.get_page_async(url).await? {
                tracing::debug!(url, "cache hit");
                let mut page = self.cached_page_to_fetched(cached);
                self.apply_limit(&mut page, max_chars);
                return Ok(page);
            }
        }

        // 3. Acquire semaphore for concurrency control
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| AppError::FetchError("semaphore closed".to_string()))?;

        // 4. Fetch via HTTP (raw bytes so image bodies can be inspected)
        let (raw_bytes, content_type) = self.fetch_raw(url).await?;

        // 5. Process based on content type
        let mime = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let is_html = mime == "text/html" || mime == "application/xhtml+xml";
        let (mut final_content, mut title, mut metadata) = if mime.starts_with("image/") {
            Self::process_image_content(&raw_bytes, &content_type)
        } else {
            let content = decode_body(&raw_bytes, Some(&content_type));
            self.process_content(url, &content, &content_type).await?
        };

        // 5b. Browser render: forced per call, or the heuristic fallback for
        // HTML that extracted too little content. A failed/unavailable
        // browser never fails the fetch; the HTTP result is kept with a warn.
        let browser_available = self.browser.as_ref().is_some_and(|b| b.is_available());
        let use_browser = Self::should_render_browser(
            options.force_browser,
            self.config.browser.enabled,
            browser_available,
            is_html,
            final_content.chars().count(),
        );
        if use_browser {
            match self.browser.as_ref().unwrap().render(url).await {
                Ok(rendered) => match extract_main_content(&rendered, url) {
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
                },
                Err(_) => {
                    tracing::warn!(url, "browser render failed, keeping HTTP result");
                }
            }
        } else if options.force_browser && is_html {
            tracing::warn!(
                url,
                "force_browser requested but browser is disabled or unavailable, keeping HTTP result"
            );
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

    /// ตัดสินใจว่าจะเรนเดอร์ด้วยเบราว์เซอร์หรือไม่
    ///
    /// `force_browser` บังคับเรนเดอร์เสมอเมื่อเบราว์เซอร์พร้อม ส่วนค่าปกติเดิมคือ
    /// เฉพาะ HTML ที่สกัดได้สั้นกว่า 200 ตัวอักษรเท่านั้น
    fn should_render_browser(
        force_browser: bool,
        enabled: bool,
        available: bool,
        is_html: bool,
        content_chars: usize,
    ) -> bool {
        is_html && enabled && available && (force_browser || content_chars < 200)
    }

    /// สร้างเนื้อหาและ metadata สำหรับไฟล์ภาพจาก header โดยตรง
    ///
    /// ไฟล์เสียหรืออ่านขนาดไม่ได้จะไม่ panic: คงฟอร์แมตจาก content-type ไว้และ
    /// ระบุขนาดเป็นไม่ทราบแทน
    fn process_image_content(
        bytes: &[u8],
        content_type: &str,
    ) -> (String, Option<String>, HashMap<String, String>) {
        let info = parse_image_info(bytes, Some(content_type));
        let format = info
            .as_ref()
            .map(|info| info.format.clone())
            .unwrap_or_else(|| "IMAGE".to_string());
        let mut metadata = HashMap::new();
        metadata.insert(
            "extraction_method".to_string(),
            "image_metadata".to_string(),
        );
        metadata.insert("image_format".to_string(), format.clone());
        let content = match info.as_ref().and_then(|info| info.width.zip(info.height)) {
            Some((width, height)) => {
                metadata.insert("image_width".to_string(), width.to_string());
                metadata.insert("image_height".to_string(), height.to_string());
                format!("Image: {format}, {width}x{height}, {} bytes", bytes.len())
            }
            None => format!("Image: {format}, unknown dimensions, {} bytes", bytes.len()),
        };
        (content, None, metadata)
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
        self.fetch_batch_with_options(
            urls,
            &FetchOptions {
                max_chars,
                force_browser: false,
            },
        )
        .await
    }

    /// Fetch multiple URLs concurrently with per-call options.
    pub async fn fetch_batch_with_options(
        &self,
        urls: &[String],
        options: &FetchOptions,
    ) -> Vec<Result<FetchedPage, AppError>> {
        let mut handles = Vec::new();

        for url in urls {
            let fetcher = self.clone();
            let url = url.clone();
            let options = *options;
            handles.push(tokio::spawn(async move {
                fetcher.fetch_with_options(&url, &options).await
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

    /// Raw HTTP fetch returning body bytes and content-type.
    ///
    /// The download is capped at `max_response_bytes` (default 5 MiB) so a
    /// hostile server cannot stream an unbounded body into memory. This cap
    /// is independent of `max_content_chars`: the decoded content is still
    /// truncated to that many characters afterwards. Bytes (not decoded
    /// text) are returned so image bodies can be inspected by header before
    /// decoding.
    async fn fetch_raw(&self, url: &str) -> Result<(Vec<u8>, String), AppError> {
        let max_body_bytes =
            usize::try_from(self.config.safety.max_response_bytes).unwrap_or(usize::MAX);
        let (bytes, content_type) = self
            .http_fetcher
            .fetch_bytes_with_type(url, max_body_bytes)
            .await?;
        let content_type = content_type.unwrap_or_else(|| "application/octet-stream".to_string());

        Ok((bytes, content_type))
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
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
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

    fn spawn_test_server_bytes(response: &[u8], content_type: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let response = response.to_vec();
        let content_type = content_type.to_string();

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    content_type,
                    response.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
        });

        format!("http://{addr}/page")
    }

    fn png_header_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        bytes
    }

    /// สร้างไฟล์สคริปต์เบราว์เซอร์ปลอมที่พิมพ์ HTML คงที่ออก stdout
    /// (ใช้ทดสอบเส้นทางเรนเดอร์โดยไม่ต้องมีเบราว์เซอร์จริงหรือเน็ต)
    fn write_fake_browser_script(dir: &std::path::Path) -> std::path::PathBuf {
        let html = "<html><head><title>Rendered Title</title></head><body><main><article><h1>Rendered Heading</h1><p>Browser rendered content wins.</p></article></main></body></html>";
        #[cfg(windows)]
        {
            let path = dir.join("fake-browser.cmd");
            // Escape HTML angle brackets so cmd.exe does not treat them as
            // redirection operators in the echo line.
            let escaped = html.replace('<', "^<").replace('>', "^>");
            std::fs::write(&path, format!("@echo off\r\necho {escaped}\r\n"))
                .expect("write fake browser");
            path
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join("fake-browser.sh");
            std::fs::write(&path, format!("#!/bin/sh\nprintf '%s' '{html}'\n"))
                .expect("write fake browser");
            let mut perms = std::fs::metadata(&path)
                .expect("stat fake browser")
                .permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&path, perms).expect("chmod fake browser");
            path
        }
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
        let mut config = test_config();
        config.safety.max_response_bytes = 100_000;
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        // Body (200 KB) exceeds the configured max_response_bytes cap.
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
    async fn test_fetch_accepts_body_over_old_formula_under_new_cap() {
        // Default config: max_content_chars = 100_000, so the old byte cap
        // was 100_000 * 8 = 800_000 bytes. A 900 KB body is larger than
        // that but well under the new 5 MiB max_response_bytes default, so
        // the fetch must succeed and truncate to max_content_chars.
        let mut config = test_config();
        config.safety.max_content_chars = 100_000;
        assert_eq!(config.safety.max_response_bytes, 5_242_880);
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let body = "x".repeat(900_000);
        let url = spawn_test_server(&body, "text/plain");

        let page = fetcher.fetch(&url).await.unwrap();
        assert_eq!(page.content.chars().count(), 100_000);
        assert!(page.content.chars().all(|c| c == 'x'));
    }

    #[tokio::test]
    async fn test_fetch_rejects_body_over_default_response_cap() {
        // Default 5 MiB cap: a body just over 5 MiB must be rejected with a
        // clear error even though truncation could have handled it.
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());

        let fetcher = Fetcher::new(&config, cache).unwrap();

        let body = "x".repeat(5_242_880 + 1);
        let url = spawn_test_server(&body, "text/plain");

        let result = fetcher.fetch(&url).await;
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::FetchError(msg) => {
                assert!(msg.contains("too large"), "got: {msg}");
                assert!(msg.contains("5242880"), "got: {msg}");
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

    #[test]
    fn test_should_render_browser_decision_table() {
        // force เคยบังคับเรนเดอร์แม้เนื้อหายาว แต่เฉพาะ HTML + เบราว์เซอร์พร้อม
        assert!(Fetcher::should_render_browser(true, true, true, true, 5000));
        assert!(Fetcher::should_render_browser(true, true, true, true, 0));
        assert!(!Fetcher::should_render_browser(
            true, false, true, true, 5000
        ));
        assert!(!Fetcher::should_render_browser(
            true, true, false, true, 5000
        ));
        assert!(!Fetcher::should_render_browser(
            true, true, true, false, 5000
        ));
        // ค่าปกติเดิม: heuristic เฉพาะ HTML สั้นกว่า 200 ตัวอักษร
        assert!(Fetcher::should_render_browser(false, true, true, true, 199));
        assert!(!Fetcher::should_render_browser(
            false, true, true, true, 200
        ));
        assert!(!Fetcher::should_render_browser(
            false, true, true, false, 10
        ));
    }

    #[tokio::test]
    async fn test_force_browser_unavailable_keeps_http_result() {
        // เบราว์เซอร์ปิดอยู่ (ค่าเริ่มต้น) + force_browser=true ต้องไม่ทำให้ fetch ล้ม
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());
        let fetcher = Fetcher::new(&config, cache).unwrap();
        assert!(fetcher.browser.is_none());

        let html =
            "<html><body><main><h1>Http Heading</h1><p>Http body text.</p></main></body></html>";
        let url = spawn_test_server(html, "text/html");
        let page = fetcher
            .fetch_with_options(
                &url,
                &FetchOptions {
                    max_chars: None,
                    force_browser: true,
                },
            )
            .await
            .unwrap();
        assert!(page.content.contains("Http Heading"));
        assert_eq!(
            page.metadata.get("extraction_method"),
            Some(&"reader_mode".to_string())
        );
    }

    #[tokio::test]
    async fn test_force_browser_uses_rendered_result() {
        let mut config = test_config();
        config.browser.enabled = true;
        config.browser.pool_size = 2;
        let temp_dir = TempDir::new().unwrap();
        config.browser.chromium_path = Some(write_fake_browser_script(temp_dir.path()));
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().join("cache");
        let cache = Arc::new(Cache::new(&cache_config).unwrap());
        let fetcher = Fetcher::new(&config, cache).unwrap();
        assert!(fetcher.browser.as_ref().unwrap().is_available());

        // เนื้อหา HTTP ยาวเกิน 200 ตัวอักษร heuristic ปกติจึงไม่เรนเดอร์
        let long_text = "http ".repeat(100);
        let html = format!(
            "<html><body><main><article><h1>Http Heading</h1><p>{long_text}</p></article></main></body></html>"
        );
        let url = spawn_test_server(&html, "text/html");

        let plain = fetcher
            .fetch_with_options(
                &url,
                &FetchOptions {
                    max_chars: None,
                    force_browser: false,
                },
            )
            .await
            .unwrap();
        assert!(plain.content.contains("Http Heading"));
        assert_eq!(
            plain.metadata.get("extraction_method"),
            Some(&"reader_mode".to_string())
        );

        let forced = fetcher
            .fetch_with_options(
                &url,
                &FetchOptions {
                    max_chars: None,
                    force_browser: true,
                },
            )
            .await
            .unwrap();
        assert!(
            forced.content.contains("Rendered Heading"),
            "got: {}",
            forced.content
        );
        assert!(forced.content.contains("Browser rendered content wins."));
        assert_eq!(forced.title.as_deref(), Some("Rendered Title"));
        assert_eq!(
            forced.metadata.get("extraction_method"),
            Some(&"browser".to_string())
        );
    }

    #[tokio::test]
    async fn test_fetcher_image_png_reports_dimensions() {
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());
        let fetcher = Fetcher::new(&config, cache).unwrap();

        let bytes = png_header_bytes(800, 600);
        let url = spawn_test_server_bytes(&bytes, "image/png");
        let page = fetcher.fetch(&url).await.unwrap();
        assert_eq!(
            page.content,
            format!("Image: PNG, 800x600, {} bytes", bytes.len())
        );
        assert_eq!(page.metadata.get("image_format"), Some(&"PNG".to_string()));
        assert_eq!(page.metadata.get("image_width"), Some(&"800".to_string()));
        assert_eq!(page.metadata.get("image_height"), Some(&"600".to_string()));
    }

    #[tokio::test]
    async fn test_fetcher_corrupt_image_does_not_panic() {
        let config = test_config();
        let temp_dir = TempDir::new().unwrap();
        let mut cache_config = config.clone();
        cache_config.cache.cache_dir = temp_dir.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cache_config).unwrap());
        let fetcher = Fetcher::new(&config, cache).unwrap();

        let url = spawn_test_server_bytes(b"\x89PNG garbage", "image/png");
        let page = fetcher.fetch(&url).await.unwrap();
        assert!(page.content.starts_with("Image: PNG, unknown dimensions, "));
        assert_eq!(page.metadata.get("image_format"), Some(&"PNG".to_string()));
        assert!(!page.metadata.contains_key("image_width"));
    }
}
