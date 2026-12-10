//! Plain HTTP fetching for search engines.
//!
//! `HttpFetcher` wraps a shared `reqwest::Client` that does **not** follow
//! redirects automatically: every hop is validated against the SSRF guard and
//! followed manually (max 5 hops). The response content type is validated, the
//! body is decoded using the charset declared by the server (via `encoding_rs`)
//! and truncated to the configured character budget.

use crate::config::AppConfig;
use crate::error::AppError;
use crate::url_safety::{is_safe_url, validate_resolved_ips};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

/// Maximum number of redirect hops followed for a single fetch.
const MAX_REDIRECTS: usize = 5;

/// Content types that are safe to interpret as text.
const TEXT_CONTENT_TYPES: [&str; 5] = [
    "application/xhtml+xml",
    "application/xml",
    "application/json",
    "application/rss+xml",
    "application/atom+xml",
];

/// TTL (seconds) for a pinned reqwest client before it is re-resolved.
const PINNED_CLIENT_TTL_SECONDS: i64 = 300;

/// Cached pinned reqwest client with an expiry timestamp.
#[derive(Debug)]
struct PinnedClientEntry {
    client: reqwest::Client,
    expires_at: i64,
}

/// Current time in seconds since the Unix epoch.
fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Default port for a URL scheme.
fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

/// Cache keyed by host+port+ip holding a pinned reqwest client with TTL.
type PinnedClientCache = Arc<Mutex<HashMap<(String, u16, IpAddr), PinnedClientEntry>>>;

/// True when a response with this `Content-Type` may be decoded as text.
/// A missing header is treated as text (lenient); binary types are rejected.
pub fn is_text_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return true;
    };
    let mime = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime.starts_with("text/") {
        return true;
    }
    if mime.is_empty() {
        return true;
    }
    TEXT_CONTENT_TYPES.contains(&mime.as_str())
}

/// Extract the `charset=` label from a `Content-Type` header value.
fn parse_charset(content_type: Option<&str>) -> Option<String> {
    let ct = content_type?;
    for part in ct.split(';').skip(1) {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("charset=") {
            let label = value.trim().trim_matches('"');
            if !label.is_empty() {
                return Some(label.to_string());
            }
        }
    }
    None
}

/// Decode response bytes to a `String`, honouring the declared charset.
pub fn decode_body(bytes: &[u8], content_type: Option<&str>) -> String {
    if let Some(label) = parse_charset(content_type) {
        if let Some(encoding) = encoding_rs::Encoding::for_label(label.as_bytes()) {
            let (decoded, _, _) = encoding.decode(bytes);
            return decoded.into_owned();
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Truncate a string to at most `max_chars` characters (not bytes).
fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect()
}

/// Fetches HTML/text pages for the search engines.
#[derive(Debug, Clone)]
pub struct HttpFetcher {
    client: reqwest::Client,
    max_content_chars: usize,
    config: AppConfig,
    pinned_clients: PinnedClientCache,
}

impl HttpFetcher {
    /// Build a fetcher from application configuration
    /// (user agent, request timeout and `max_content_chars`).
    ///
    /// The built client never follows redirects on its own; `HttpFetcher`
    /// validates and follows them manually so every hop passes the SSRF guard.
    pub fn from_config(config: &AppConfig) -> Result<Self, AppError> {
        let client = reqwest::Client::builder()
            .user_agent(config.network.user_agent.clone())
            .timeout(Duration::from_secs(config.network.request_timeout_seconds))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| AppError::ConfigError(format!("failed to build HTTP client: {e}")))?;
        Ok(Self::new(client, config))
    }

    /// Build a fetcher from an existing client and the application configuration.
    ///
    /// The caller is responsible for building a client with
    /// `redirect::Policy::none()`; otherwise redirects are followed by `reqwest`
    /// before the guard can inspect the intermediate hops.
    pub fn new(client: reqwest::Client, config: &AppConfig) -> Self {
        Self {
            client,
            max_content_chars: config.safety.max_content_chars,
            config: config.clone(),
            pinned_clients: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Validate and follow redirects manually, returning the final response.
    ///
    /// Every hop (including the first request) is checked with
    /// [`is_safe_url`] before a request is sent. Up to [`MAX_REDIRECTS`]
    /// redirects are followed; relative `Location` values are resolved with
    /// [`Url::join`]. A 3xx response without a `Location` header is returned
    /// as-is so the caller reports it as an HTTP error.
    async fn send_with_redirects(&self, url: &str) -> Result<reqwest::Response, AppError> {
        self.send_redirects_inner(url, None).await
    }

    /// Validate and follow redirects manually, optionally attaching headers to
    /// every hop. Every hop is checked with [`is_safe_url`] before a request
    /// is sent. When a redirect crosses to a different host/port,
    /// `authorization` and `cookie` headers are dropped for the next hop to
    /// avoid leaking credentials.
    async fn send_redirects_inner(
        &self,
        url: &str,
        headers: Option<&[(&str, &str)]>,
    ) -> Result<reqwest::Response, AppError> {
        let initial_headers = match headers {
            Some(h) => Some(Self::build_header_map(h)?),
            None => None,
        };
        let mut current = url.to_string();
        let mut current_headers = initial_headers.clone();
        for _ in 0..=MAX_REDIRECTS {
            // Guard every hop before sending anything and pick the client to use.
            let parsed = Url::parse(&current)
                .map_err(|e| AppError::FetchError(format!("invalid URL '{current}': {e}")))?;
            let client = self.resolve_client_for(&parsed).await?;
            let mut request = client.get(&current);
            if let Some(ref hm) = current_headers {
                request = request.headers(hm.clone());
            }
            let response = request.send().await?;
            let status = response.status();
            let is_redirect = matches!(
                status,
                reqwest::StatusCode::MOVED_PERMANENTLY
                    | reqwest::StatusCode::FOUND
                    | reqwest::StatusCode::SEE_OTHER
                    | reqwest::StatusCode::TEMPORARY_REDIRECT
                    | reqwest::StatusCode::PERMANENT_REDIRECT
            );
            if !is_redirect {
                return Ok(response);
            }
            let Some(location) = response.headers().get(reqwest::header::LOCATION) else {
                return Ok(response);
            };
            let location = location.to_str().map_err(|e| {
                AppError::FetchError(format!("invalid redirect location for {current}: {e}"))
            })?;
            let next = parsed.join(location).map_err(|e| {
                AppError::FetchError(format!(
                    "invalid redirect target '{location}' from '{current}': {e}"
                ))
            })?;
            // Drop credential headers on cross-host/port redirects (TASK-017).
            let cross_host = parsed.host_str() != next.host_str() || parsed.port() != next.port();
            if cross_host {
                if let Some(hm) = &mut current_headers {
                    hm.retain(|name, _| {
                        let n = name.as_str().to_ascii_lowercase();
                        n != "authorization" && n != "cookie"
                    });
                }
            }
            tracing::debug!(from = %current, to = %next, cross_host, "following redirect");
            current = next.to_string();
        }
        Err(AppError::FetchError(format!(
            "too many redirects (> {MAX_REDIRECTS}) for {url}"
        )))
    }

    /// Resolve the HTTP client to use for `url`.
    ///
    /// For IP literals the SSRF guard runs via [`is_safe_url`] and the default
    /// (unpinned) client is used. For domains the resolved IPs are validated
    /// (fail closed) and a pinned client bound to the first resolved IP is
    /// returned, cached per host+port+ip with a TTL.
    async fn resolve_client_for(&self, url: &Url) -> Result<reqwest::Client, AppError> {
        let host = url
            .host_str()
            .ok_or_else(|| AppError::FetchError(format!("URL has no host: {url}")))?;
        let port = url
            .port()
            .or_else(|| default_port(url.scheme()))
            .ok_or_else(|| AppError::FetchError(format!("unsupported scheme for {url}")))?;

        // IP literal: validate with the SSRF guard, no DNS lookup, default client.
        if matches!(
            url.host(),
            Some(url::Host::Ipv4(_)) | Some(url::Host::Ipv6(_))
        ) {
            is_safe_url(url.as_str(), &self.config)?;
            return Ok(self.client.clone());
        }

        // Domain: domain-level guard (metadata domain block).
        is_safe_url(url.as_str(), &self.config)?;

        // Resolve via DNS and validate every resolved IP (fail closed).
        let addrs = tokio::net::lookup_host((host, port)).await.map_err(|e| {
            AppError::FetchError(format!("DNS lookup failed for {host}:{port}: {e}"))
        })?;
        let ips: Vec<IpAddr> = addrs.map(|addr| addr.ip()).collect();
        validate_resolved_ips(host, &ips, &self.config)?;

        let ip = ips[0];
        let cache_key = (host.to_string(), port, ip);

        // Return cached pinned client if still within TTL.
        let now = now_seconds();
        {
            let cache = self
                .pinned_clients
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.get(&cache_key) {
                if entry.expires_at > now {
                    return Ok(entry.client.clone());
                }
            }
        }

        // Build a new pinned client bound to the resolved IP so the system
        // resolver is never consulted again for this hop.
        let client = reqwest::Client::builder()
            .user_agent(self.config.network.user_agent.clone())
            .timeout(Duration::from_secs(
                self.config.network.request_timeout_seconds,
            ))
            .redirect(reqwest::redirect::Policy::none())
            .resolve(host, SocketAddr::new(ip, port))
            .build()
            .map_err(|e| {
                AppError::ConfigError(format!("failed to build pinned HTTP client: {e}"))
            })?;

        let entry = PinnedClientEntry {
            client: client.clone(),
            expires_at: now + PINNED_CLIENT_TTL_SECONDS,
        };
        {
            let mut cache = self
                .pinned_clients
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.insert(cache_key, entry);
        }

        Ok(client)
    }

    /// Build a [`HeaderMap`] from a list of `(name, value)` pairs.
    fn build_header_map(headers: &[(&str, &str)]) -> Result<HeaderMap, AppError> {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| AppError::FetchError(format!("invalid header name '{name}': {e}")))?;
            let value = HeaderValue::from_str(value).map_err(|e| {
                AppError::FetchError(format!("invalid header value '{value}': {e}"))
            })?;
            map.insert(name, value);
        }
        Ok(map)
    }

    /// Process a successful text response: status check, content-type guard,
    /// charset decode and truncation.
    async fn process_text_response(
        &self,
        response: reqwest::Response,
        url: &str,
    ) -> Result<String, AppError> {
        let status = response.status();
        if !status.is_success() {
            return Err(AppError::FetchError(format!("HTTP {status} for {url}")));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        if !is_text_content_type(content_type.as_deref()) {
            return Err(AppError::FetchError(format!(
                "unsupported content-type {:?} for {url}",
                content_type.as_deref().unwrap_or("(none)")
            )));
        }
        let bytes = response.bytes().await?;
        let text = decode_body(&bytes, content_type.as_deref());
        let text = truncate_chars(&text, self.max_content_chars);
        tracing::debug!(
            url,
            bytes = bytes.len(),
            chars = text.chars().count(),
            "fetch_text: done"
        );
        Ok(text)
    }

    /// Fetch `url` as text.
    ///
    /// Rejects non-success statuses and non-text content types, decodes the
    /// body according to the declared charset and truncates the result to
    /// `max_content_chars` characters.
    pub async fn fetch_text(&self, url: &str) -> Result<String, AppError> {
        tracing::debug!(url, "fetch_text: requesting");
        let response = self.send_redirects_inner(url, None).await?;
        self.process_text_response(response, url).await
    }

    /// Fetch `url` as text with custom headers attached to every redirect hop.
    ///
    /// Uses the same manual redirect loop as [`send_with_redirects`], so every
    /// hop is validated by the SSRF guard. Headers such as `Authorization` and
    /// `Accept` are forwarded on same-host hops; when a redirect crosses to a
    /// different host or port, `authorization` and `cookie` headers are
    /// stripped for the next hop to avoid leaking credentials.
    pub async fn fetch_text_with_headers(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<String, AppError> {
        tracing::debug!(url, "fetch_text_with_headers: requesting");
        let response = self.send_redirects_inner(url, Some(headers)).await?;
        self.process_text_response(response, url).await
    }

    /// Fetch `url` as text, returning the decoded body and the declared content type.
    ///
    /// Unlike [`HttpFetcher::fetch_text`] the body is **not** truncated here: the
    /// caller decides how much of the extracted content it wants to keep. Bodies
    /// larger than `max_bytes` are rejected to avoid unbounded downloads.
    pub async fn fetch_text_with_type(
        &self,
        url: &str,
        max_bytes: usize,
    ) -> Result<(String, Option<String>), AppError> {
        tracing::debug!(url, max_bytes, "fetch_text_with_type: requesting");
        let response = self.send_with_redirects(url).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(AppError::FetchError(format!("HTTP {status} for {url}")));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        if !is_text_content_type(content_type.as_deref()) {
            return Err(AppError::FetchError(format!(
                "unsupported content-type {:?} for {url}",
                content_type.as_deref().unwrap_or("(none)")
            )));
        }
        if let Some(length) = response.content_length() {
            if length as usize > max_bytes {
                return Err(AppError::FetchError(format!(
                    "content too large: {length} bytes > {max_bytes} for {url}"
                )));
            }
        }
        let bytes = response.bytes().await?;
        if bytes.len() > max_bytes {
            return Err(AppError::FetchError(format!(
                "content too large: {} bytes > {max_bytes} for {url}",
                bytes.len()
            )));
        }
        let text = decode_body(&bytes, content_type.as_deref());
        tracing::debug!(
            url,
            bytes = bytes.len(),
            chars = text.chars().count(),
            "fetch_text_with_type: done"
        );
        Ok((text, content_type))
    }

    /// Access the underlying reqwest client (for advanced use cases).
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Fetch `url` as raw bytes, refusing bodies larger than `max_bytes`.
    /// Used by the cache layer in later tasks.
    pub async fn fetch_bytes(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>, AppError> {
        tracing::debug!(url, max_bytes, "fetch_bytes: requesting");
        let response = self.send_with_redirects(url).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(AppError::FetchError(format!("HTTP {status} for {url}")));
        }
        if let Some(length) = response.content_length() {
            if length as usize > max_bytes {
                return Err(AppError::FetchError(format!(
                    "content too large: {length} bytes > {max_bytes} for {url}"
                )));
            }
        }
        let bytes = response.bytes().await?;
        if bytes.len() > max_bytes {
            return Err(AppError::FetchError(format!(
                "content too large: {} bytes > {max_bytes} for {url}",
                bytes.len()
            )));
        }
        tracing::debug!(url, bytes = bytes.len(), "fetch_bytes: done");
        Ok(bytes.to_vec())
    }

    /// Fetch `url` as raw bytes and return them together with the declared
    /// content type, refusing bodies larger than `max_bytes`.
    ///
    /// Uses the same manual redirect loop as [`HttpFetcher::fetch_bytes`], so
    /// every hop is validated by the SSRF guard before a request is sent.
    pub async fn fetch_bytes_with_type(
        &self,
        url: &str,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, Option<String>), AppError> {
        tracing::debug!(url, max_bytes, "fetch_bytes_with_type: requesting");
        let response = self.send_with_redirects(url).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(AppError::FetchError(format!("HTTP {status} for {url}")));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        if let Some(length) = response.content_length() {
            if length as usize > max_bytes {
                return Err(AppError::FetchError(format!(
                    "content too large: {length} bytes > {max_bytes} for {url}"
                )));
            }
        }
        let bytes = response.bytes().await?;
        if bytes.len() > max_bytes {
            return Err(AppError::FetchError(format!(
                "content too large: {} bytes > {max_bytes} for {url}",
                bytes.len()
            )));
        }
        tracing::debug!(url, bytes = bytes.len(), "fetch_bytes_with_type: done");
        Ok((bytes.to_vec(), content_type))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // ---------- pure helper tests ----------

    #[test]
    fn test_is_text_content_type() {
        assert!(is_text_content_type(Some("text/html; charset=utf-8")));
        assert!(is_text_content_type(Some("text/plain")));
        assert!(is_text_content_type(Some("Application/JSON")));
        assert!(is_text_content_type(Some("application/xhtml+xml")));
        assert!(is_text_content_type(None));
        assert!(!is_text_content_type(Some("application/octet-stream")));
        assert!(!is_text_content_type(Some("image/png")));
    }

    #[test]
    fn test_parse_charset() {
        assert_eq!(
            parse_charset(Some("text/html; charset=windows-874")),
            Some("windows-874".to_string())
        );
        assert_eq!(
            parse_charset(Some("text/html;charset=\"utf-8\"")),
            Some("utf-8".to_string())
        );
        assert_eq!(parse_charset(Some("text/html")), None);
        assert_eq!(parse_charset(None), None);
    }

    #[test]
    fn test_decode_body_uses_declared_charset() {
        let original = "สวัสดี rust";
        let (bytes, _, _) = encoding_rs::WINDOWS_874.encode(original);
        let decoded = decode_body(&bytes, Some("text/html; charset=windows-874"));
        assert_eq!(decoded, original);
    }

    #[test]
    fn test_decode_body_defaults_to_utf8_lossy() {
        let bytes = "กาก".as_bytes().to_vec();
        assert_eq!(decode_body(&bytes, None), "กาก");
        let invalid = vec![0xff, 0xfe];
        let decoded = decode_body(&invalid, Some("text/html"));
        assert!(!decoded.is_empty());
    }

    #[test]
    fn test_truncate_chars_counts_chars_not_bytes() {
        let thai = "กขคงจฉชซฌญ";
        assert_eq!(truncate_chars(thai, 3), "กขค");
        assert_eq!(truncate_chars("abcdef", 10), "abcdef");
        assert_eq!(truncate_chars("", 5), "");
    }

    // ---------- HTTP tests against a local loopback server ----------

    /// Serve one raw HTTP response on a random loopback port, return the URL.
    fn spawn_one_shot_server(status_line: &str, headers: &[&str], body: &[u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        // Own the data to move into the thread (fixes E0521)
        let status_line = status_line.to_string();
        let headers: Vec<String> = headers.iter().map(|h| h.to_string()).collect();
        let body = body.to_vec();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let mut response = format!("{status_line}\r\nConnection: close\r\n");
                for header in &headers {
                    response.push_str(header);
                    response.push_str("\r\n");
                }
                response.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/page")
    }

    fn test_fetcher(max_chars: usize) -> HttpFetcher {
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = true;
        config.safety.max_content_chars = max_chars;
        test_fetcher_with_config(&config)
    }

    fn test_fetcher_with_config(config: &AppConfig) -> HttpFetcher {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client builds");
        HttpFetcher::new(client, config)
    }

    /// One raw HTTP response served by [`spawn_sequence_server`].
    struct RawResponse {
        status_line: String,
        headers: Vec<String>,
        body: Vec<u8>,
    }

    /// Serve one response per connection, in order, on a random loopback port.
    /// Returns the first request URL (`http://addr/page`).
    fn spawn_sequence_server(responses: Vec<RawResponse>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            for spec in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let mut response = format!("{}\r\nConnection: close\r\n", spec.status_line);
                for header in &spec.headers {
                    response.push_str(header);
                    response.push_str("\r\n");
                }
                response.push_str(&format!("Content-Length: {}\r\n\r\n", spec.body.len()));
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(&spec.body);
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/page")
    }

    #[tokio::test]
    async fn test_fetch_text_decodes_charset_and_truncates() {
        let body = "สวัสดีชาวโลกhello".repeat(50);
        let (encoded, _, _) = encoding_rs::WINDOWS_874.encode(&body);
        let url = spawn_one_shot_server(
            "HTTP/1.1 200 OK",
            &["Content-Type: text/html; charset=windows-874"],
            &encoded,
        );
        let fetcher = test_fetcher(30);
        let text = fetcher.fetch_text(&url).await.expect("fetch succeeds");
        assert_eq!(text.chars().count(), 30);
        assert!(text.starts_with("สวัสดี"));
    }

    #[tokio::test]
    async fn test_fetch_text_rejects_binary_content_type() {
        let url = spawn_one_shot_server(
            "HTTP/1.1 200 OK",
            &["Content-Type: application/octet-stream"],
            b"\x00\x01\x02",
        );
        let result = test_fetcher(100).fetch_text(&url).await;
        match result {
            Err(AppError::FetchError(message)) => {
                assert!(message.contains("content-type"), "got: {message}");
            }
            other => panic!("expected FetchError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_fetch_text_reports_http_error_status() {
        let url = spawn_one_shot_server(
            "HTTP/1.1 404 Not Found",
            &["Content-Type: text/plain"],
            b"nope",
        );
        let result = test_fetcher(100).fetch_text(&url).await;
        match result {
            Err(AppError::FetchError(message)) => {
                assert!(message.contains("404"), "got: {message}");
            }
            other => panic!("expected FetchError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_fetch_text_utf8_roundtrip() {
        let body = "<html><body>การค้นหา rust ง่ายดาย</body></html>";
        let url = spawn_one_shot_server(
            "HTTP/1.1 200 OK",
            &["Content-Type: text/html; charset=utf-8"],
            body.as_bytes(),
        );
        let text = test_fetcher(1000)
            .fetch_text(&url)
            .await
            .expect("fetch succeeds");
        assert_eq!(text, body);
    }

    #[tokio::test]
    async fn test_fetch_bytes_within_limit() {
        let body = b"binary-\x00\x01-bytes";
        let url = spawn_one_shot_server(
            "HTTP/1.1 200 OK",
            &["Content-Type: application/octet-stream"],
            body,
        );
        let got = test_fetcher(100)
            .fetch_bytes(&url, 1024)
            .await
            .expect("fetch bytes succeeds");
        assert_eq!(got, body);
    }

    #[tokio::test]
    async fn test_fetch_bytes_rejects_oversized_body() {
        let body = vec![7u8; 4096];
        let url = spawn_one_shot_server(
            "HTTP/1.1 200 OK",
            &["Content-Type: application/octet-stream"],
            &body,
        );
        let result = test_fetcher(100).fetch_bytes(&url, 1024).await;
        match result {
            Err(AppError::FetchError(message)) => {
                assert!(message.contains("too large"), "got: {message}");
            }
            other => panic!("expected FetchError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_fetch_bytes_with_type_returns_content_type() {
        let body = b"binary-\x00\x01-bytes";
        let url = spawn_one_shot_server(
            "HTTP/1.1 200 OK",
            &["Content-Type: application/octet-stream"],
            body,
        );
        let (got, content_type) = test_fetcher(100)
            .fetch_bytes_with_type(&url, 1024)
            .await
            .expect("fetch bytes with type succeeds");
        assert_eq!(got, body);
        assert_eq!(content_type.as_deref(), Some("application/octet-stream"));
    }

    #[tokio::test]
    async fn test_fetch_bytes_with_type_rejects_oversized_body() {
        let body = vec![7u8; 4096];
        let url = spawn_one_shot_server(
            "HTTP/1.1 200 OK",
            &["Content-Type: application/octet-stream"],
            &body,
        );
        let result = test_fetcher(100).fetch_bytes_with_type(&url, 1024).await;
        match result {
            Err(AppError::FetchError(message)) => {
                assert!(message.contains("too large"), "got: {message}");
            }
            other => panic!("expected FetchError, got {other:?}"),
        }
    }

    #[test]
    fn test_from_config_applies_limits() {
        let config = AppConfig::default();
        let fetcher = HttpFetcher::from_config(&config).expect("fetcher builds");
        assert_eq!(fetcher.max_content_chars, config.safety.max_content_chars);
    }

    #[tokio::test]
    async fn test_direct_fetch_blocks_loopback_without_allow_private() {
        let config = AppConfig::default();
        assert!(!config.safety.allow_private_hosts);
        let fetcher = test_fetcher_with_config(&config);
        let result = fetcher.fetch_text("http://127.0.0.1:9/").await;
        match result {
            Err(AppError::UnsafeURLError(message)) => {
                assert!(message.contains("loopback"), "got: {message}");
            }
            other => panic!("expected UnsafeURLError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_redirect_to_metadata_is_blocked_before_request() {
        // First hop is a loopback URL (allowed), the redirect target is the
        // cloud metadata endpoint, which must always be rejected. Only one
        // response is served, so a second request could never succeed: an
        // SSRF error proves the guard fired before the redirect was followed.
        let url = spawn_sequence_server(vec![RawResponse {
            status_line: "HTTP/1.1 302 Found".to_string(),
            headers: vec!["Location: http://169.254.169.254/latest/meta-data/".to_string()],
            body: Vec::new(),
        }]);
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = true;
        let fetcher = test_fetcher_with_config(&config);

        let result = fetcher.fetch_text(&url).await;
        match result {
            Err(AppError::UnsafeURLError(message)) => {
                assert!(message.contains("metadata"), "got: {message}");
            }
            other => panic!("expected UnsafeURLError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_follows_two_relative_redirects() {
        let url = spawn_sequence_server(vec![
            RawResponse {
                status_line: "HTTP/1.1 302 Found".to_string(),
                headers: vec!["Location: /hop2".to_string()],
                body: Vec::new(),
            },
            RawResponse {
                status_line: "HTTP/1.1 307 Temporary Redirect".to_string(),
                headers: vec!["Location: hop3".to_string()],
                body: Vec::new(),
            },
            RawResponse {
                status_line: "HTTP/1.1 200 OK".to_string(),
                headers: vec!["Content-Type: text/plain; charset=utf-8".to_string()],
                body: b"final body".to_vec(),
            },
        ]);

        let text = test_fetcher(1000)
            .fetch_text(&url)
            .await
            .expect("redirect chain succeeds");
        assert_eq!(text, "final body");
    }

    #[tokio::test]
    async fn test_rejects_too_many_redirects() {
        let redirect = || RawResponse {
            status_line: "HTTP/1.1 301 Moved Permanently".to_string(),
            headers: vec!["Location: /loop".to_string()],
            body: Vec::new(),
        };
        let url = spawn_sequence_server(vec![
            redirect(),
            redirect(),
            redirect(),
            redirect(),
            redirect(),
            redirect(),
        ]);

        let result = test_fetcher(1000).fetch_text(&url).await;
        match result {
            Err(AppError::FetchError(message)) => {
                assert!(message.contains("too many redirects"), "got: {message}");
            }
            other => panic!("expected FetchError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_headers_forwarded_same_host() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let has_auth = String::from_utf8_lossy(&buf)
                    .to_ascii_lowercase()
                    .contains("authorization");
                let body = if has_auth { b"auth:yes" } else { b"auth:no " };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });
        let url = format!("http://{addr}/page");
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = true;
        let fetcher = test_fetcher_with_config(&config);
        let text = fetcher
            .fetch_text_with_headers(&url, &[("Authorization", "Bearer test-token")])
            .await
            .expect("fetch succeeds");
        assert_eq!(text, "auth:yes");
    }

    #[tokio::test]
    async fn test_authorization_dropped_on_cross_host_redirect() {
        // Server B on port 2: echoes whether Authorization was received.
        let listener_b = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr_b = listener_b.local_addr().expect("local addr");
        let target_b = format!("http://{addr_b}/page");
        // Server A on port 1: 302 redirects to B (different port => cross-host).
        let listener_a = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr_a = listener_a.local_addr().expect("local addr");
        let location_b = target_b.clone();

        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener_b.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let has_auth = String::from_utf8_lossy(&buf)
                    .to_ascii_lowercase()
                    .contains("authorization");
                let body = if has_auth { b"auth:yes" } else { b"auth:no " };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener_a.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location_b}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });

        let url = format!("http://{addr_a}/page");
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = true;
        let fetcher = test_fetcher_with_config(&config);
        let text = fetcher
            .fetch_text_with_headers(&url, &[("Authorization", "Bearer secret")])
            .await
            .expect("fetch succeeds");
        assert_eq!(text.trim(), "auth:no");
    }
}
