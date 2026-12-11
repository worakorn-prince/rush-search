//! Admin HTTP page — loopback-only status/config endpoint.
//!
//! Disabled by default (`RUSH_SEARCH_ADMIN_ENABLED=false`). When enabled it
//! binds to `RUSH_SEARCH_ADMIN_BIND` (default `127.0.0.1:7878`) and serves a
//! tiny HTML dashboard plus JSON status/config endpoints. Loopback addresses
//! only, no CORS, no external JS. When `RUSH_SEARCH_ADMIN_TOKEN` is set,
//! every route except `GET /healthz` requires that token via the
//! `Authorization: Bearer` or `X-Admin-Token` header; without a configured
//! token the original loopback-only, no-authentication behaviour is kept.

use crate::aggregator::{Aggregator, EngineStat, EngineStats};
use crate::cache::Cache;
use crate::config::AppConfig;
use crate::error::AppError;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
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
    pub engine_stats: Arc<EngineStats>,
    /// Live aggregator whose circuit-breaker snapshots back the
    /// `circuit_state`/`consecutive_failures` fields. `None` (the default
    /// for the older constructors) reports every engine as `closed` with
    /// zero consecutive failures.
    pub aggregator: Option<Arc<Aggregator>>,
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

/// Effective admin token, if one is configured. Blank values count as unset
/// (mirroring the env parsing in `config`).
fn required_admin_token(config: &AppConfig) -> Option<&str> {
    config
        .admin
        .token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

/// Compare two byte strings without exiting early on the first differing
/// byte: differences are accumulated over the longer input (zero-padded)
/// plus the length difference, so the work does not depend on where (or
/// whether) the inputs differ.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff: usize = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let x = if i < a.len() { a[i] } else { 0 };
        let y = if i < b.len() { b[i] } else { 0 };
        diff |= (x ^ y) as usize;
    }
    diff == 0
}

/// True when any `Authorization: Bearer <token>` or `X-Admin-Token: <token>`
/// header matches `expected`. Header names and the Bearer scheme are
/// case-insensitive; comparisons are constant-time.
fn is_authorized(headers: &[(String, String)], expected: &str) -> bool {
    let mut authorized = false;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("authorization") {
            let trimmed = value.trim();
            let bytes = trimmed.as_bytes();
            if bytes.len() > 6
                && trimmed[..6].eq_ignore_ascii_case("bearer")
                && (bytes[6] == b' ' || bytes[6] == b'\t')
            {
                let candidate = trimmed[7..].trim();
                if constant_time_eq(candidate.as_bytes(), expected.as_bytes()) {
                    authorized = true;
                }
            }
        } else if name.eq_ignore_ascii_case("x-admin-token") {
            let candidate = value.trim();
            if constant_time_eq(candidate.as_bytes(), expected.as_bytes()) {
                authorized = true;
            }
        }
    }
    authorized
}

/// First `Host` header value, if any (header names are case-insensitive).
fn host_header(headers: &[(String, String)]) -> Option<&str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("host"))
        .map(|(_, value)| value.as_str())
}

/// True when a `Host` header value names a loopback destination:
/// `localhost` (any case, optional port), an IPv4 address in 127.0.0.0/8
/// (optional port), or `[::1]` (optional port). Empty or malformed values
/// are not loopback.
fn is_loopback_host(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    if let Some(rest) = value.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return false;
        };
        let after = &rest[end + 1..];
        if !after.is_empty() {
            let Some(port) = after.strip_prefix(':') else {
                return false;
            };
            if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
                return false;
            }
        }
        return rest[..end]
            .parse::<std::net::Ipv6Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    }
    let (host_part, port_ok) = match value.split_once(':') {
        Some((host, port)) => (
            host,
            !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()),
        ),
        None => (value, true),
    };
    if !port_ok {
        return false;
    }
    let host = host_part.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost"
        || host
            .parse::<std::net::Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// Response for a non-loopback `Host` on the tokenless admin page.
fn forbidden_host_response() -> HttpResponse {
    HttpResponse {
        status: 403,
        content_type: "application/json",
        body: "{\"error\":\"forbidden_host\"}".to_string(),
    }
}

/// Per-engine stats for display: the configured default engines first (with
/// zero counters when nothing was recorded yet), then any other recorded
/// engines in name order.
fn merged_engine_stats(state: &AdminState) -> Vec<EngineStat> {
    let snapshot = state.engine_stats.snapshot();
    let mut merged: Vec<EngineStat> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for name in &state.config.engines.default_engines {
        if seen.insert(name.clone()) {
            let stat = snapshot
                .iter()
                .find(|stat| &stat.name == name)
                .cloned()
                .unwrap_or_else(|| EngineStat {
                    name: name.clone(),
                    successes: 0,
                    failures: 0,
                    last_error: None,
                });
            merged.push(stat);
        }
    }
    for stat in snapshot {
        if seen.insert(stat.name.clone()) {
            merged.push(stat);
        }
    }
    if let Some(aggregator) = &state.aggregator {
        for (name, _, _) in aggregator.circuit_snapshots() {
            if seen.insert(name.clone()) {
                merged.push(EngineStat {
                    name,
                    successes: 0,
                    failures: 0,
                    last_error: None,
                });
            }
        }
    }
    merged
}

/// Circuit snapshot lookup by engine name: `(state_label, consecutive_failures)`.
/// Engines without a wired aggregator (or without a breaker) report
/// `("closed", 0)`.
fn circuit_map(state: &AdminState) -> HashMap<String, (String, u32)> {
    let mut map: HashMap<String, (String, u32)> = HashMap::new();
    if let Some(aggregator) = &state.aggregator {
        for (name, circuit_state, consecutive_failures) in aggregator.circuit_snapshots() {
            map.insert(
                name,
                (circuit_state.as_str().to_string(), consecutive_failures),
            );
        }
    }
    map
}

fn circuit_for(circuits: &HashMap<String, (String, u32)>, name: &str) -> (String, u32) {
    circuits
        .get(name)
        .cloned()
        .unwrap_or_else(|| ("closed".to_string(), 0))
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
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

    let engine_stats = merged_engine_stats(state);

    let (page_count, search_count, total_size) = match stats {
        Ok(s) => (s.page_count, s.search_count, s.total_size_bytes),
        Err(_) => (0, 0, 0),
    };

    let circuits = circuit_map(state);
    let engines_html: String = engine_stats
        .iter()
        .map(|stat| {
            let last_error = match &stat.last_error {
                Some(message) => format!(" · last_error: {}", escape_html(message)),
                None => String::new(),
            };
            let (circuit_state, consecutive_failures) = circuit_for(&circuits, &stat.name);
            format!(
                "<li>{} — successes: {}, failures: {}, circuit: {} (consecutive failures: {}){}</li>",
                escape_html(&stat.name),
                stat.successes,
                stat.failures,
                escape_html(&circuit_state),
                consecutive_failures,
                last_error
            )
        })
        .collect::<Vec<_>>()
        .join("");

    let auth_note = if required_admin_token(&state.config).is_some() {
        "เฉพาะ loopback เท่านั้น · ต้องส่ง header ยืนยันตัวตน (ยกเว้น /healthz)"
    } else {
        "เฉพาะ loopback เท่านั้น ไม่มีการตรวจสอบสิทธิ์"
    };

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
<p class="muted">{auth_note}</p>
</body>
</html>"#,
        version = crate::VERSION,
        uptime_seconds = uptime,
        pages = page_count,
        searches = search_count,
        size = total_size,
        engines = engines_html,
        auth_note = auth_note,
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
///
/// Kept for backwards compatibility: it forwards with no headers, so when
/// an admin token is configured this entry point is always unauthenticated
/// (except `GET /healthz`). Use [`handle_request_with_headers`] for real
/// requests.
pub fn handle_request(method: &str, path: &str, state: &AdminState) -> HttpResponse {
    handle_request_with_headers(method, path, state, &[])
}

/// Route an HTTP request with its headers to a response.
///
/// When an admin token is configured, every route except `GET /healthz`
/// requires a matching `Authorization: Bearer` or `X-Admin-Token` header
/// and otherwise returns `401 {"error":"unauthorized"}` — including the
/// dashboard at `/`. Without a configured token the original routing is
/// unchanged.
pub fn handle_request_with_headers(
    method: &str,
    path: &str,
    state: &AdminState,
    headers: &[(String, String)],
) -> HttpResponse {
    // Without a configured token, a present Host header must name a
    // loopback destination — checked before routing, so it covers every
    // route including /healthz (DNS-rebinding style requests carrying a
    // foreign Host are refused). With a token configured the token alone
    // decides, exactly as before. Callers that pass no headers at all
    // (the direct `handle_request` path) carry no Host to check and keep
    // the original behaviour; the real connection layer additionally
    // rejects requests whose Host header is missing entirely.
    if required_admin_token(&state.config).is_none() {
        if let Some(host) = host_header(headers) {
            if !is_loopback_host(host) {
                return forbidden_host_response();
            }
        }
    }
    if let Some(expected) = required_admin_token(&state.config) {
        let exempt_healthz = method == "GET" && path == "/healthz";
        if !exempt_healthz && !is_authorized(headers, expected) {
            return HttpResponse {
                status: 401,
                content_type: "application/json",
                body: "{\"error\":\"unauthorized\"}".to_string(),
            };
        }
    }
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
            let circuits = circuit_map(state);
            let engines: Vec<Value> = merged_engine_stats(state)
                .iter()
                .map(|stat| {
                    let (circuit_state, consecutive_failures) = circuit_for(&circuits, &stat.name);
                    serde_json::json!({
                        "name": stat.name,
                        "successes": stat.successes,
                        "failures": stat.failures,
                        "last_error": stat.last_error,
                        "circuit_state": circuit_state,
                        "consecutive_failures": consecutive_failures,
                    })
                })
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
///
/// Backwards-compatible entry point: starts the admin page with a fresh,
/// empty [`EngineStats`]. Prefer [`start_admin_with_engine_stats`] when the
/// caller owns the shared per-engine statistics (e.g. `AppServer`) so that
/// `/api/status` reports live counters.
pub async fn start_admin(
    config: AppConfig,
    cache: Arc<Cache>,
    bind: std::net::SocketAddr,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), AppError> {
    start_admin_with_engine_stats(config, cache, bind, Arc::new(EngineStats::new())).await
}

/// Accept loop like [`start_admin`], but reports the shared `engine_stats`
/// on `/api/status` and the dashboard.
pub async fn start_admin_with_engine_stats(
    config: AppConfig,
    cache: Arc<Cache>,
    bind: std::net::SocketAddr,
    engine_stats: Arc<EngineStats>,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), AppError> {
    start_admin_inner(config, cache, bind, engine_stats, None).await
}

/// Accept loop like [`start_admin_with_engine_stats`], additionally wired
/// to the live aggregator so `/api/status` and the dashboard report each
/// engine's circuit-breaker state.
pub async fn start_admin_with_aggregator(
    config: AppConfig,
    cache: Arc<Cache>,
    bind: std::net::SocketAddr,
    engine_stats: Arc<EngineStats>,
    aggregator: Arc<Aggregator>,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), AppError> {
    start_admin_inner(config, cache, bind, engine_stats, Some(aggregator)).await
}

async fn start_admin_inner(
    config: AppConfig,
    cache: Arc<Cache>,
    bind: std::net::SocketAddr,
    engine_stats: Arc<EngineStats>,
    aggregator: Option<Arc<Aggregator>>,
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
            let engine_stats = Arc::clone(&engine_stats);
            let aggregator = aggregator.clone();
            let started_at = started_at;

            tokio::spawn(async move {
                if let Err(e) =
                    handle_connection(stream, &config, cache, engine_stats, aggregator, started_at)
                        .await
                {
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
    engine_stats: Arc<EngineStats>,
    aggregator: Option<Arc<Aggregator>>,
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

    // Remaining lines up to the blank line are `Name: value` headers. Header
    // values are never logged (they may carry the admin token).
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    // Connection-layer Host policy: on the tokenless admin page a real
    // HTTP request must carry a loopback Host header. A missing Host is
    // rejected here (before routing, /healthz included); with a token
    // configured the token check in routing decides instead.
    if required_admin_token(config).is_none() {
        let host_ok = host_header(&headers).is_some_and(is_loopback_host);
        if !host_ok {
            let resp = forbidden_host_response();
            let _ = stream.write_all(http_response(&resp).as_bytes()).await;
            let _ = stream.shutdown().await;
            return Ok(());
        }
    }

    let state = AdminState {
        config: config.clone(),
        cache,
        started_at,
        engine_stats,
        aggregator,
    };

    let resp = handle_request_with_headers(method, path, &state, &headers);
    let bytes = http_response(&resp);
    let _ = stream.write_all(bytes.as_bytes()).await;
    let _ = stream.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    const TEST_TOKEN: &str = "test-admin-token-037";

    fn test_state() -> AdminState {
        test_state_with_token(None)
    }

    fn test_state_with_token(token: Option<&str>) -> AdminState {
        let config = AppConfig::default();
        let temp = tempfile::TempDir::new().unwrap();
        let mut cfg = config;
        cfg.cache.cache_dir = temp.path().to_path_buf();
        cfg.admin.token = token.map(str::to_string);
        let cache = Arc::new(Cache::new(&cfg).unwrap());
        AdminState {
            config: cfg,
            cache,
            started_at: Instant::now(),
            engine_stats: Arc::new(EngineStats::new()),
            aggregator: None,
        }
    }

    fn bearer_headers(token: &str) -> Vec<(String, String)> {
        vec![("Authorization".to_string(), format!("Bearer {token}"))]
    }

    fn x_admin_headers(token: &str) -> Vec<(String, String)> {
        vec![("X-Admin-Token".to_string(), token.to_string())]
    }

    async fn tcp_request(addr: std::net::SocketAddr, request: &str) -> String {
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (mut rd, mut wr) = stream.into_split();
        wr.write_all(request.as_bytes()).await.unwrap();
        wr.shutdown().await.unwrap();
        let mut resp = String::new();
        rd.read_to_string(&mut resp).await.unwrap();
        resp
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

    #[test]
    fn test_admin_token_missing_or_wrong_returns_401_json() {
        let state = test_state_with_token(Some(TEST_TOKEN));

        for path in ["/", "/api/status", "/api/config"] {
            let resp = handle_request_with_headers("GET", path, &state, &[]);
            assert_eq!(resp.status, 401, "path {path} without header");
            assert_eq!(resp.content_type, "application/json");
            assert_eq!(resp.body, "{\"error\":\"unauthorized\"}");
        }

        let wrong_bearer = bearer_headers("wrong-token");
        let resp = handle_request_with_headers("GET", "/api/status", &state, &wrong_bearer);
        assert_eq!(resp.status, 401);
        assert_eq!(resp.body, "{\"error\":\"unauthorized\"}");

        let wrong_x = x_admin_headers("wrong-token");
        let resp = handle_request_with_headers("GET", "/", &state, &wrong_x);
        assert_eq!(resp.status, 401);

        // The header-less wrapper is likewise unauthenticated when a token
        // is configured (healthz aside, covered separately).
        let resp = handle_request("GET", "/api/status", &state);
        assert_eq!(resp.status, 401);
    }

    #[test]
    fn test_admin_token_bearer_and_x_admin_token_accepted() {
        let state = test_state_with_token(Some(TEST_TOKEN));

        let resp =
            handle_request_with_headers("GET", "/api/status", &state, &bearer_headers(TEST_TOKEN));
        assert_eq!(resp.status, 200);

        let resp =
            handle_request_with_headers("GET", "/api/config", &state, &x_admin_headers(TEST_TOKEN));
        assert_eq!(resp.status, 200);

        let resp = handle_request_with_headers("GET", "/", &state, &bearer_headers(TEST_TOKEN));
        assert_eq!(resp.status, 200);
        assert!(resp.body.contains("<html"));

        // Header names and the Bearer scheme are case-insensitive.
        let mixed = vec![("aUtHoRiZaTiOn".to_string(), format!("bearer {TEST_TOKEN}"))];
        let resp = handle_request_with_headers("GET", "/api/status", &state, &mixed);
        assert_eq!(resp.status, 200);

        let mixed_x = vec![("x-admin-token".to_string(), TEST_TOKEN.to_string())];
        let resp = handle_request_with_headers("GET", "/api/status", &state, &mixed_x);
        assert_eq!(resp.status, 200);
    }

    #[test]
    fn test_admin_token_healthz_always_open() {
        let state = test_state_with_token(Some(TEST_TOKEN));

        let resp = handle_request_with_headers("GET", "/healthz", &state, &[]);
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, "ok");

        let resp =
            handle_request_with_headers("GET", "/healthz", &state, &bearer_headers("wrong-token"));
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, "ok");
    }

    fn host_headers(value: &str) -> Vec<(String, String)> {
        vec![("Host".to_string(), value.to_string())]
    }

    #[test]
    fn test_tokenless_nonloopback_host_forbidden_everywhere() {
        let state = test_state();
        for path in ["/", "/healthz", "/api/status", "/api/config"] {
            let resp =
                handle_request_with_headers("GET", path, &state, &host_headers("evil.example"));
            assert_eq!(resp.status, 403, "path {path} with foreign Host");
            assert_eq!(resp.body, "{\"error\":\"forbidden_host\"}");
        }
        // Empty Host value and non-loopback IPs are refused too.
        for bad in ["", "192.168.1.10", "example.com:7878", "[2001:db8::1]"] {
            let resp = handle_request_with_headers("GET", "/healthz", &state, &host_headers(bad));
            assert_eq!(resp.status, 403, "Host {bad:?}");
        }
        // The direct header-less entry point carries no Host to check and
        // keeps its original routing behaviour by design.
        let resp = handle_request("GET", "/healthz", &state);
        assert_eq!(resp.status, 200);
    }

    #[test]
    fn test_tokenless_loopback_hosts_pass() {
        let state = test_state();
        for good in [
            "localhost",
            "LOCALHOST",
            "localhost:7878",
            "LocalHost:7878",
            "127.0.0.1",
            "127.0.0.2",
            "127.0.0.1:7878",
            "[::1]",
            "[::1]:7878",
        ] {
            let resp = handle_request_with_headers("GET", "/healthz", &state, &host_headers(good));
            assert_eq!(resp.status, 200, "Host {good:?} must pass");
            assert_eq!(resp.body, "ok");
        }
    }

    #[test]
    fn test_token_mode_ignores_host() {
        let state = test_state_with_token(Some(TEST_TOKEN));
        let mut headers = host_headers("evil.example");
        headers.extend(bearer_headers(TEST_TOKEN));
        let resp = handle_request_with_headers("GET", "/api/status", &state, &headers);
        assert_eq!(
            resp.status, 200,
            "valid token decides, Host is not enforced"
        );

        let resp = handle_request_with_headers(
            "GET",
            "/api/status",
            &state,
            &host_headers("evil.example"),
        );
        assert_eq!(
            resp.status, 401,
            "bad/missing token still decides in token mode"
        );
    }

    #[tokio::test]
    async fn test_admin_host_policy_over_tcp() {
        // Tokenless: missing Host and foreign Host are both connection-
        // layer 403s, loopback Host passes.
        let temp = tempfile::TempDir::new().unwrap();
        let mut cfg = AppConfig::default();
        cfg.cache.cache_dir = temp.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cfg).unwrap());
        let bind: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (addr, _handle) = start_admin(cfg, cache, bind).await.unwrap();

        let no_host = tcp_request(addr, "GET /healthz HTTP/1.1\r\nConnection: close\r\n\r\n").await;
        assert!(no_host.contains("HTTP/1.1 403"), "resp: {no_host}");

        let evil = tcp_request(
            addr,
            "GET /healthz HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(evil.contains("HTTP/1.1 403"), "resp: {evil}");

        let loopback = tcp_request(
            addr,
            "GET /healthz HTTP/1.1\r\nHost: localhost:7878\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(loopback.contains("HTTP/1.1 200"), "resp: {loopback}");

        // With a token, a request without any Host header is governed by
        // the token alone (original behaviour).
        let temp2 = tempfile::TempDir::new().unwrap();
        let mut cfg2 = AppConfig::default();
        cfg2.cache.cache_dir = temp2.path().to_path_buf();
        cfg2.admin.token = Some(TEST_TOKEN.to_string());
        let cache2 = Arc::new(Cache::new(&cfg2).unwrap());
        let (addr2, _handle2) = start_admin(cfg2, cache2, "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let token_no_host = tcp_request(
            addr2,
            &format!(
                "GET /api/status HTTP/1.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert!(
            token_no_host.contains("HTTP/1.1 200"),
            "resp: {token_no_host}"
        );
    }

    #[test]
    fn test_admin_token_not_leaked_in_config_dashboard_status() {
        let state = test_state_with_token(Some(TEST_TOKEN));
        let auth = bearer_headers(TEST_TOKEN);

        for path in ["/", "/api/status", "/api/config"] {
            let resp = handle_request_with_headers("GET", path, &state, &auth);
            assert_eq!(resp.status, 200, "path {path}");
            assert!(
                !resp.body.contains(TEST_TOKEN),
                "admin token leaked in body for {path}"
            );
        }

        let config_text = handle_request_with_headers("GET", "/api/config", &state, &auth).body;
        assert!(!config_text.to_lowercase().contains("token"));
    }

    #[test]
    fn test_redact_config_hides_admin_token_value() {
        let mut config = AppConfig::default();
        config.admin.token = Some(TEST_TOKEN.to_string());
        let text = serde_json::to_string(&redact_config(&config)).unwrap();
        assert!(!text.contains(TEST_TOKEN));
        assert!(!text.to_lowercase().contains("token"));
    }

    #[test]
    fn test_constant_time_eq_behaviour() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(!constant_time_eq(b"ab", b"abc"));
        assert!(!constant_time_eq(b"", b"x"));
    }

    #[test]
    fn test_engine_status_objects_and_dashboard_show_counters() {
        let state = test_state();
        state.engine_stats.record_success("duckduckgo");
        state.engine_stats.record_success("duckduckgo");
        state.engine_stats.record_failure("bing", "boom");
        state.engine_stats.record_success("extra_engine");

        let resp = handle_request("GET", "/api/status", &state);
        assert_eq!(resp.status, 200);
        let v: Value = serde_json::from_str(&resp.body).unwrap();
        let engines = v
            .get("engines")
            .and_then(Value::as_array)
            .expect("engines array");
        let by_name = |name: &str| {
            engines
                .iter()
                .find(|e| e.get("name").and_then(Value::as_str) == Some(name))
                .unwrap_or_else(|| panic!("engine {name} missing in {engines:?}"))
                .clone()
        };

        let ddg = by_name("duckduckgo");
        assert_eq!(ddg.get("successes").and_then(Value::as_u64), Some(2));
        assert_eq!(ddg.get("failures").and_then(Value::as_u64), Some(0));
        assert!(ddg.get("last_error").is_some_and(Value::is_null));

        let bing = by_name("bing");
        assert_eq!(bing.get("successes").and_then(Value::as_u64), Some(0));
        assert_eq!(bing.get("failures").and_then(Value::as_u64), Some(1));
        assert_eq!(bing.get("last_error").and_then(Value::as_str), Some("boom"));

        let mojeek = by_name("mojeek");
        assert_eq!(mojeek.get("successes").and_then(Value::as_u64), Some(0));
        assert_eq!(mojeek.get("failures").and_then(Value::as_u64), Some(0));
        assert!(mojeek.get("last_error").is_some_and(Value::is_null));

        let extra = by_name("extra_engine");
        assert_eq!(extra.get("successes").and_then(Value::as_u64), Some(1));

        // Default engines come first and in config order.
        assert_eq!(
            engines
                .first()
                .and_then(|e| e.get("name"))
                .and_then(Value::as_str),
            Some("duckduckgo")
        );

        let html = render_dashboard(&state);
        assert!(
            html.contains("duckduckgo — successes: 2, failures: 0"),
            "html: {html}"
        );
        assert!(
            html.contains("bing — successes: 0, failures: 1"),
            "html: {html}"
        );
        assert!(html.contains("boom"), "html: {html}");
    }

    #[tokio::test]
    async fn test_admin_token_over_tcp() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut cfg = AppConfig::default();
        cfg.cache.cache_dir = temp.path().to_path_buf();
        cfg.admin.token = Some(TEST_TOKEN.to_string());
        let cache = Arc::new(Cache::new(&cfg).unwrap());
        let bind: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (addr, _handle) = start_admin(cfg, cache, bind).await.unwrap();

        let no_header = tcp_request(
            addr,
            "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(no_header.contains("HTTP/1.1 401"), "resp: {no_header}");
        assert!(no_header.contains("{\"error\":\"unauthorized\"}"));

        let wrong = tcp_request(
            addr,
            "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer wrong\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(wrong.contains("HTTP/1.1 401"), "resp: {wrong}");
        assert!(!wrong.contains(TEST_TOKEN));

        let bearer = tcp_request(
            addr,
            &format!(
                "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nauthorization: Bearer {TEST_TOKEN}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert!(bearer.contains("HTTP/1.1 200"), "resp: {bearer}");
        assert!(!bearer.contains(TEST_TOKEN));

        let x_admin = tcp_request(
            addr,
            &format!(
                "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nx-admin-token: {TEST_TOKEN}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert!(x_admin.contains("HTTP/1.1 200"), "resp: {x_admin}");
        assert!(x_admin.contains("<html"));
        assert!(!x_admin.contains(TEST_TOKEN));

        let healthz = tcp_request(
            addr,
            "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(healthz.contains("HTTP/1.1 200"), "resp: {healthz}");
        assert!(healthz.contains("ok"));
    }

    #[tokio::test]
    async fn test_engine_stats_over_tcp_with_start_admin_with_engine_stats() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut cfg = AppConfig::default();
        cfg.cache.cache_dir = temp.path().to_path_buf();
        let cache = Arc::new(Cache::new(&cfg).unwrap());
        let stats = Arc::new(EngineStats::new());
        stats.record_success("duckduckgo");
        stats.record_failure("bing", "boom");
        let bind: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (addr, _handle) = start_admin_with_engine_stats(cfg, cache, bind, Arc::clone(&stats))
            .await
            .unwrap();

        let resp = tcp_request(
            addr,
            "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.contains("HTTP/1.1 200"), "resp: {resp}");
        let body_start = resp.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
        let v: Value = serde_json::from_str(&resp[body_start..]).unwrap();
        let engines = v
            .get("engines")
            .and_then(Value::as_array)
            .expect("engines array");
        let ddg = engines
            .iter()
            .find(|e| e.get("name").and_then(Value::as_str) == Some("duckduckgo"))
            .expect("duckduckgo entry");
        assert_eq!(ddg.get("successes").and_then(Value::as_u64), Some(1));
        let bing = engines
            .iter()
            .find(|e| e.get("name").and_then(Value::as_str) == Some("bing"))
            .expect("bing entry");
        assert_eq!(bing.get("failures").and_then(Value::as_u64), Some(1));
        assert_eq!(bing.get("last_error").and_then(Value::as_str), Some("boom"));
    }

    #[test]
    fn test_api_status_includes_circuit_state_defaults() {
        let state = test_state();
        let resp = handle_request("GET", "/api/status", &state);
        assert_eq!(resp.status, 200);
        let v: Value = serde_json::from_str(&resp.body).unwrap();
        let engines = v
            .get("engines")
            .and_then(Value::as_array)
            .expect("engines array");
        assert!(!engines.is_empty());
        for engine in engines {
            assert_eq!(
                engine.get("circuit_state").and_then(Value::as_str),
                Some("closed"),
                "engine {engine:?}"
            );
            assert_eq!(
                engine.get("consecutive_failures").and_then(Value::as_u64),
                Some(0),
                "engine {engine:?}"
            );
        }
        let html = render_dashboard(&state);
        assert!(html.contains("circuit: closed"), "html: {html}");
    }

    #[tokio::test]
    async fn test_api_status_reports_open_circuit_from_live_aggregator() {
        use crate::aggregator::AggregatorOptions;
        use crate::categories::{SearchCategory, SearchFilters};
        use crate::config::HealthConfig;
        use crate::engines::{Engine, EngineRegistry, SearchResult};
        use crate::ratelimit::TokenBucket;
        use futures::future::BoxFuture;

        struct FailingEngine;

        impl Engine for FailingEngine {
            fn name(&self) -> &str {
                "bad"
            }

            fn categories(&self) -> Vec<SearchCategory> {
                vec![SearchCategory::Web]
            }

            fn description(&self) -> &str {
                "offline failing engine for admin circuit test"
            }

            fn build_url(
                &self,
                query: &str,
                _max_results: usize,
                _filters: Option<&SearchFilters>,
            ) -> String {
                format!("https://fake.test/?q={query}")
            }

            fn parse(&self, _html: &str) -> Result<Vec<SearchResult>, AppError> {
                Ok(Vec::new())
            }

            fn search<'a>(
                &'a self,
                _query: &'a str,
                _max_results: usize,
                _filters: Option<&'a SearchFilters>,
            ) -> BoxFuture<'a, Result<Vec<SearchResult>, AppError>> {
                Box::pin(async move {
                    Err(AppError::EngineError {
                        engine: "bad".to_string(),
                        message: "boom".to_string(),
                    })
                })
            }
        }

        let mut registry = EngineRegistry::new();
        registry.register(Arc::new(FailingEngine));
        let stats = Arc::new(EngineStats::new());
        let health = HealthConfig {
            engine_cooldown_seconds: 300,
            engine_failure_threshold: 1,
        };
        let aggregator = Arc::new(Aggregator::new_with_engine_stats(
            Arc::new(registry),
            Arc::new(TokenBucket::new(1000)),
            &health,
            AggregatorOptions::default(),
            Arc::clone(&stats),
        ));

        // The only engine fails, so the search itself now errors
        // (all-engines-failed) instead of returning Ok(empty); the
        // failure is still recorded for the status report below.
        let results = aggregator.search("test query").await;
        assert!(results.is_err());

        let mut state = test_state();
        state.engine_stats = Arc::clone(&stats);
        state.aggregator = Some(Arc::clone(&aggregator));

        let resp = handle_request("GET", "/api/status", &state);
        assert_eq!(resp.status, 200);
        let v: Value = serde_json::from_str(&resp.body).unwrap();
        let engines = v
            .get("engines")
            .and_then(Value::as_array)
            .expect("engines array");
        let bad = engines
            .iter()
            .find(|e| e.get("name").and_then(Value::as_str) == Some("bad"))
            .expect("bad entry");
        assert_eq!(
            bad.get("circuit_state").and_then(Value::as_str),
            Some("open")
        );
        assert_eq!(
            bad.get("consecutive_failures").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(bad.get("failures").and_then(Value::as_u64), Some(1));

        let html = render_dashboard(&state);
        assert!(html.contains("circuit: open"), "html: {html}");
    }
}
