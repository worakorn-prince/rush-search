//! Admin HTTP page — loopback-only status/config endpoint.
//!
//! Disabled by default (`RUSH_SEARCH_ADMIN_ENABLED=false`). When enabled it
//! binds to `RUSH_SEARCH_ADMIN_BIND` (default `127.0.0.1:7878`) and serves a
//! tiny HTML dashboard plus JSON status/config endpoints. No authentication,
//! no CORS, no external JS, loopback addresses only.

use crate::cache::Cache;
use crate::config::AppConfig;
use crate::error::AppError;
use serde_json::{Map, Value};
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;

const MAX_REQUEST_BYTES: usize = 8 * 1024;
const READ_TIMEOUT_SECS: u64 = 5;

/// Shared admin state.
pub struct AdminState {
    pub config: AppConfig,
    pub cache: Arc<Cache>,
    pub started_at: Instant,
}

/// Parsed HTTP response.
pub struct HttpResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
}

/// Parse a bind address, rejecting anything that is not a loopback address.
pub fn parse_admin_bind(raw: &str) -> Result<std::net::SocketAddr, AppError> {
    let addr: std::net::SocketAddr = raw
        .parse()
        .map_err(|e| AppError::ConfigError(format!("invalid admin bind address '{raw}': {e}")))?;

    if addr.ip().is_loopback() {
        Ok(addr)
    } else {
        Err(AppError::ConfigError(
            "admin bind must be a loopback address".to_string(),
        ))
    }
}

/// Return only safe, non-secret fields of the configuration as JSON.
pub fn redact_config(config: &AppConfig) -> Value {
    let mut m = Map::new();

    m.insert(
        "log_level".to_string(),
        Value::String(config.log_level.clone()),
    );

    m.insert(
        "cache".to_string(),
        Value::Object(Map::from_iter([
            (
                "dir".to_string(),
                Value::String(config.cache.cache_dir.to_string_lossy().to_string()),
            ),
            (
                "ttl_seconds".to_string(),
                Value::Number(config.cache.cache_ttl_seconds.into()),
            ),
            (
                "max_size_mb".to_string(),
                Value::Number(config.cache.cache_max_size_mb.into()),
            ),
        ])),
    );

    m.insert(
        "engines".to_string(),
        Value::Object(Map::from_iter([
            (
                "default".to_string(),
                Value::Array(
                    config
                        .engines
                        .default_engines
                        .iter()
                        .map(|e| Value::String(e.clone()))
                        .collect(),
                ),
            ),
            (
                "fallback".to_string(),
                Value::Array(
                    config
                        .engines
                        .fallback_engines
                        .iter()
                        .map(|e| Value::String(e.clone()))
                        .collect(),
                ),
            ),
        ])),
    );

    m.insert(
        "network".to_string(),
        Value::Object(Map::from_iter([
            (
                "request_timeout_seconds".to_string(),
                Value::Number(config.network.request_timeout_seconds.into()),
            ),
            (
                "max_concurrent_fetch".to_string(),
                Value::Number((config.network.max_concurrent_fetch as u64).into()),
            ),
            (
                "rate_limit_per_min".to_string(),
                Value::Number(config.network.rate_limit_per_min.into()),
            ),
        ])),
    );

    m.insert("browser".to_string(), Value::Bool(config.browser.enabled));

    m.insert(
        "safety".to_string(),
        Value::Object(Map::from_iter([
            (
                "allow_private_hosts".to_string(),
                Value::Bool(config.safety.allow_private_hosts),
            ),
            (
                "max_content_chars".to_string(),
                Value::Number((config.safety.max_content_chars as u64).into()),
            ),
        ])),
    );

    m.insert(
        "agent_backend".to_string(),
        Value::String(config.agent.agent_backend.clone()),
    );

    Value::Object(m)
}

/// Render a simple HTML dashboard (no external JS).
pub fn render_dashboard(state: &AdminState) -> String {
    let stats = state.cache.stats();
    let uptime = state.started_at.elapsed().as_secs();

    let engine_names: Vec<String> = state.config.engines.default_engines.to_vec();

    let (page_count, search_count, total_size) = match stats {
        Ok(s) => (s.page_count, s.search_count, s.total_size_bytes),
        Err(_) => (0, 0, 0),
    };

    let engines_html: String = engine_names
        .iter()
        .map(|e| format!("<li>{e}</li>"))
        .collect::<Vec<_>>()
        .join("");

    let body = format!(
        r#"<!DOCTYPE html>
<html lang="th">
<head>
<meta charset="utf-8">
<title>rush-search Admin</title>
<style>
body{{font-family:sans-serif;margin:2rem;}}
h1{{font-size:1.5rem;margin-bottom:0.5rem;}}
table{{border-collapse:collapse;width:100%;margin-top:1rem;}}
th,td{{border:1px solid #ccc;padding:0.4rem 0.6rem;text-align:left;}}
th{{background:#f5f5f5;}}
a{{color:#0066cc;text-decoration:none;}}
a:hover{{text-decoration:underline;}}
.muted{{color:#666;font-size:0.9rem;}}
</style>
</head>
<body>
<h1>rush-search Admin</h1>
<p><b>Version:</b> {version}</p>
<p><b>Uptime:</b> {uptime_seconds} วินาที</p>
<h2>Cache</h2>
<table>
<tr><th>หน้า (pages)</th><td>{pages}</td></tr>
<tr><th>ค้นหา (searches)</th><td>{searches}</td></tr>
<tr><th>ขนาด (bytes)</th><td>{size}</td></tr>
</table>
<h2>ค่าเริ่มต้นของเครื่องมือค้นหา (engines)</h2>
<ul>{engines}</ul>
<h2>Endpoints</h2>
<ul>
<li><a href="/api/status">/api/status</a> — สถานะแบบ JSON</li>
<li><a href="/api/config">/api/config</a> — การตั้งค่า (ซ่อนข้อมูลลับแล้ว)</li>
<li><a href="/healthz">/healthz</a> — health check</li>
</ul>
<p class="muted">เฉพาะ loopback เท่านั้น ไม่มีการตรวจสอบสิทธิ์</p>
</body>
</html>"#,
        version = crate::VERSION,
        uptime_seconds = uptime,
        pages = page_count,
        searches = search_count,
        size = total_size,
        engines = engines_html,
    );

    body
}

/// Build an HTTP/1.1 response string with the standard security headers.
fn http_response(resp: &HttpResponse) -> String {
    format!(
        "HTTP/1.1 {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\
         \r\n\
         {}",
        resp.status,
        resp.content_type,
        resp.body.len(),
        resp.body
    )
}

/// Route an HTTP request to a response.
pub fn handle_request(method: &str, path: &str, state: &AdminState) -> HttpResponse {
    let not_found = || HttpResponse {
        status: 404,
        content_type: "text/plain; charset=utf-8",
        body: "404 Not Found".to_string(),
    };

    let method_not_allowed = || HttpResponse {
        status: 405,
        content_type: "text/plain; charset=utf-8",
        body: "405 Method Not Allowed".to_string(),
    };

    if method != "GET" {
        return method_not_allowed();
    }

    match path {
        "/" => HttpResponse {
            status: 200,
            content_type: "text/html; charset=utf-8",
            body: render_dashboard(state),
        },
        "/api/status" => {
            let stats = state.cache.stats();
            let (page_count, search_count, total_size) = match stats {
                Ok(s) => (s.page_count, s.search_count, s.total_size_bytes),
                Err(_) => (0, 0, 0),
            };
            let engines: Vec<Value> = state
                .config
                .engines
                .default_engines
                .iter()
                .map(|e| Value::String(e.clone()))
                .collect();
            let body = serde_json::to_string(&serde_json::json!({
                "version": crate::VERSION,
                "uptime_seconds": state.started_at.elapsed().as_secs(),
                "cache": {
                    "pages": page_count,
                    "searches": search_count,
                    "size_bytes": total_size,
                },
                "engines": engines,
            }))
            .unwrap_or_else(|_| "{}".to_string());
            HttpResponse {
                status: 200,
                content_type: "application/json",
                body,
            }
        }
        "/api/config" => {
            let body = serde_json::to_string_pretty(&redact_config(&state.config))
                .unwrap_or_else(|_| "{}".to_string());
            HttpResponse {
                status: 200,
                content_type: "application/json",
                body,
            }
        }
        "/healthz" => HttpResponse {
            status: 200,
            content_type: "text/plain",
            body: "ok".to_string(),
        },
        _ => not_found(),
    }
}

/// Accept loop: bind, accept connections, read request, respond, close.
pub async fn start_admin(
    config: AppConfig,
    cache: Arc<Cache>,
    bind: std::net::SocketAddr,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), AppError> {
    let listener = TcpListener::bind(bind)
        .await
        .map_err(|e| AppError::ConfigError(format!("failed to bind admin address {bind}: {e}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| AppError::ConfigError(format!("failed to get admin local address: {e}")))?;

    let started_at = Instant::now();
    let handle = tokio::spawn(async move {
        loop {
            let (stream, _peer) = match listener.accept().await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(error = %e, "admin accept failed");
                    continue;
                }
            };

            let config = config.clone();
            let cache = Arc::clone(&cache);
            let started_at = started_at;

            tokio::spawn(async move {
                if let Err(e) = handle_connection(stream, &config, cache, started_at).await {
                    tracing::warn!(error = %e, "admin connection error");
                }
            });
        }
    });

    Ok((local_addr, handle))
}

async fn handle_connection(
    mut stream: tokio::net::TcpStream,
    config: &AppConfig,
    cache: Arc<Cache>,
    started_at: Instant,
) -> Result<(), AppError> {
    let mut buf = Vec::with_capacity(MAX_REQUEST_BYTES);

    // Read request line + headers, capped at 8 KiB, with a short timeout.
    let read_result = timeout(std::time::Duration::from_secs(READ_TIMEOUT_SECS), async {
        loop {
            let mut tmp = [0u8; 1024];
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.len() >= MAX_REQUEST_BYTES {
                break;
            }
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        Ok::<(), std::io::Error>(())
    })
    .await;

    match read_result {
        Err(_) => {
            let _ = stream
                .write_all(b"HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n\r\n")
                .await;
            return Ok(());
        }
        Ok(Err(e)) => {
            let _ = stream
                .write_all(
                    format!("HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n{e}\r\n")
                        .as_bytes(),
                )
                .await;
            return Ok(());
        }
        Ok(Ok(())) => {}
    }

    if buf.len() > MAX_REQUEST_BYTES {
        let resp = HttpResponse {
            status: 413,
            content_type: "text/plain",
            body: "413 Request Entity Too Large".to_string(),
        };
        let _ = stream.write_all(http_response(&resp).as_bytes()).await;
        return Ok(());
    }

    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    let request_line = match lines.next() {
        Some(l) => l,
        None => {
            let resp = HttpResponse {
                status: 400,
                content_type: "text/plain",
                body: "400 Bad Request".to_string(),
            };
            let _ = stream.write_all(http_response(&resp).as_bytes()).await;
            return Ok(());
        }
    };

    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        let resp = HttpResponse {
            status: 400,
            content_type: "text/plain",
            body: "400 Bad Request".to_string(),
        };
        let _ = stream.write_all(http_response(&resp).as_bytes()).await;
        return Ok(());
    }

    let method = parts[0];
    let path = parts[1];

    let state = AdminState {
        config: config.clone(),
        cache,
        started_at,
    };

    let resp = handle_request(method, path, &state);
    let bytes = http_response(&resp);
    let _ = stream.write_all(bytes.as_bytes()).await;
    let _ = stream.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    fn test_state() -> AdminState {
        let config = AppConfig::default();
        let temp = tempfile::TempDir::new().unwrap();
        let mut cfg = config;
        cfg.cache.cache_dir = temp.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cfg).unwrap());
        AdminState {
            config: cfg,
            cache,
            started_at: Instant::now(),
        }
    }

    #[test]
    fn test_parse_admin_bind_accepts_loopback() {
        assert!(parse_admin_bind("127.0.0.1:0").is_ok());
        assert!(parse_admin_bind("[::1]:0").is_ok());
        assert!(parse_admin_bind("127.0.0.1:7878").is_ok());
    }

    #[test]
    fn test_parse_admin_bind_rejects_public() {
        assert!(parse_admin_bind("0.0.0.0:8080").is_err());
        assert!(parse_admin_bind("192.168.1.10:80").is_err());
        assert!(parse_admin_bind("10.0.0.1:80").is_err());
        let err = parse_admin_bind("0.0.0.0:8080").unwrap_err();
        assert!(err.to_string().contains("loopback"));
    }

    #[test]
    fn test_redact_config_has_no_secrets() {
        let config = AppConfig::default();
        let json = redact_config(&config);
        let text = serde_json::to_string(&json).unwrap().to_lowercase();
        for word in ["token", "key", "password", "secret", "api_key"] {
            assert!(
                !text.contains(word),
                "found secret word '{word}' in redacted config"
            );
        }
    }

    #[test]
    fn test_handle_request_routes() {
        let state = test_state();

        // GET /
        let resp = handle_request("GET", "/", &state);
        assert_eq!(resp.status, 200);
        assert!(resp.body.contains("<html"));

        // GET /api/status
        let resp = handle_request("GET", "/api/status", &state);
        assert_eq!(resp.status, 200);
        assert!(resp.content_type == "application/json");
        let v: Value = serde_json::from_str(&resp.body).unwrap();
        assert!(v.get("version").is_some());
        assert!(v.get("uptime_seconds").is_some());
        assert!(v.get("cache").is_some());
        assert!(v.get("engines").is_some());

        // GET /api/config
        let resp = handle_request("GET", "/api/config", &state);
        assert_eq!(resp.status, 200);
        assert!(resp.content_type == "application/json");

        // GET /healthz
        let resp = handle_request("GET", "/healthz", &state);
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, "ok");

        // GET /nope -> 404
        let resp = handle_request("GET", "/nope", &state);
        assert_eq!(resp.status, 404);

        // POST / -> 405
        let resp = handle_request("POST", "/", &state);
        assert_eq!(resp.status, 405);
    }

    #[test]
    fn test_dashboard_contains_version_and_cache() {
        let state = test_state();
        let html = render_dashboard(&state);
        assert!(html.contains(crate::VERSION));
        assert!(html.contains("Cache"));
        assert!(html.contains("/api/status"));
        assert!(html.contains("/api/config"));
    }

    #[tokio::test]
    async fn test_healthz_over_tcp() {
        let config = AppConfig::default();
        let temp = tempfile::TempDir::new().unwrap();
        let mut cfg = config;
        cfg.cache.cache_dir = temp.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cfg).unwrap());
        let bind: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (addr, _handle) = start_admin(cfg, cache, bind).await.unwrap();

        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (mut rd, mut wr) = stream.into_split();
        let req = b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
        wr.write_all(req).await.unwrap();
        wr.shutdown().await.unwrap();

        let mut resp = String::new();
        rd.read_to_string(&mut resp).await.unwrap();
        assert!(resp.contains("HTTP/1.1 200"));
        assert!(resp.contains("ok"));
    }

    #[tokio::test]
    async fn test_api_status_over_tcp() {
        let config = AppConfig::default();
        let temp = tempfile::TempDir::new().unwrap();
        let mut cfg = config;
        cfg.cache.cache_dir = temp.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cfg).unwrap());
        let bind: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (addr, _handle) = start_admin(cfg, cache, bind).await.unwrap();

        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (mut rd, mut wr) = stream.into_split();
        let req = b"GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
        wr.write_all(req).await.unwrap();
        wr.shutdown().await.unwrap();

        let mut resp = String::new();
        rd.read_to_string(&mut resp).await.unwrap();
        assert!(resp.contains("HTTP/1.1 200"));
        let body_start = resp.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
        let body = &resp[body_start..];
        let v: Value = serde_json::from_str(body).unwrap();
        assert!(v.get("version").is_some());
        assert!(v.get("uptime_seconds").is_some());
    }

    #[tokio::test]
    async fn test_api_config_no_secrets() {
        let config = AppConfig::default();
        let temp = tempfile::TempDir::new().unwrap();
        let mut cfg = config;
        cfg.cache.cache_dir = temp.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cfg).unwrap());
        let bind: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (addr, _handle) = start_admin(cfg, cache, bind).await.unwrap();

        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (mut rd, mut wr) = stream.into_split();
        let req = b"GET /api/config HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
        wr.write_all(req).await.unwrap();
        wr.shutdown().await.unwrap();

        let mut resp = String::new();
        rd.read_to_string(&mut resp).await.unwrap();
        assert!(resp.contains("HTTP/1.1 200"));
        let text = resp.to_lowercase();
        for word in ["token", "key", "password", "secret"] {
            assert!(
                !text.contains(word),
                "secret word '{word}' leaked in /api/config"
            );
        }
    }

    #[tokio::test]
    async fn test_dashboard_contains_html() {
        let config = AppConfig::default();
        let temp = tempfile::TempDir::new().unwrap();
        let mut cfg = config;
        cfg.cache.cache_dir = temp.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cfg).unwrap());
        let bind: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (addr, _handle) = start_admin(cfg, cache, bind).await.unwrap();

        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (mut rd, mut wr) = stream.into_split();
        let req = b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
        wr.write_all(req).await.unwrap();
        wr.shutdown().await.unwrap();

        let mut resp = String::new();
        rd.read_to_string(&mut resp).await.unwrap();
        assert!(resp.contains("HTTP/1.1 200"));
        assert!(resp.contains("<html"));
    }

    #[test]
    fn test_parse_admin_bind_rejects_public_loopback_only() {
        // 0.0.0.0 is not loopback
        assert!(parse_admin_bind("0.0.0.0:8080").is_err());
        // 192.168.x is private but not loopback
        assert!(parse_admin_bind("192.168.1.10:80").is_err());
    }
}
