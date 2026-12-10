//! Integration test: MCP handshake + `extract_structured` tool calls over stdio.
//!
//! Fully offline: a local loopback HTTP server serves HTML/PDF fixtures, and the
//! server binary is started with `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS=true` so the
//! SSRF guard permits the loopback address.

use std::io::{BufRead, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

fn json_rpc(id: u64, method: &str, params: Option<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

fn notification(method: &str) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": method,
    })
}

fn send(w: &mut impl Write, value: &serde_json::Value) {
    writeln!(w, "{}", serde_json::to_string(value).unwrap()).unwrap();
    w.flush().unwrap();
}

fn read_line(reader: &mut impl BufRead, stderr: &str) -> String {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .unwrap_or_else(|_| panic!("server closed stdout unexpectedly (stderr: {stderr})"));
        assert!(
            n > 0,
            "server closed stdout unexpectedly (stderr: {stderr})"
        );
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
}

fn read_response(reader: &mut impl BufRead, stderr: &str) -> serde_json::Value {
    let line = read_line(reader, stderr);
    serde_json::from_str(&line)
        .unwrap_or_else(|e| panic!("invalid JSON from server: {line} ({e}) (stderr: {stderr})"))
}

fn drain_stderr(rx: &mpsc::Receiver<String>) -> String {
    let mut out = String::new();
    while let Ok(chunk) = rx.try_recv() {
        out.push_str(&chunk);
    }
    out
}

fn wait_exit(mut child: std::process::Child, timeout: Duration, rx: &mpsc::Receiver<String>) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("failed to wait for child") {
            let stderr = drain_stderr(rx);
            assert_eq!(
                status.code(),
                Some(0),
                "server exited with non-zero code: {status:?} (stderr: {stderr})"
            );
            return;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let stderr = drain_stderr(rx);
            panic!("server did not exit within {timeout:?} (stderr: {stderr})");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Locate the built binary.
fn server_binary() -> String {
    match std::env::var("CARGO_BIN_EXE_rush-search")
        .or_else(|_| std::env::var("CARGO_BIN_EXE_RUSH_SEARCH"))
    {
        Ok(b) => b,
        Err(_) => {
            let manifest_dir =
                std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
            std::path::Path::new(&manifest_dir)
                .join("target")
                .join("debug")
                .join(if cfg!(windows) {
                    "rush-search.exe"
                } else {
                    "rush-search"
                })
                .to_string_lossy()
                .into_owned()
        }
    }
}

/// Build a raw HTTP/1.1 response string (connection closes after one response).
fn raw_http_response(status_line: &str, headers: &[String], body: &str) -> String {
    let mut response = format!("{status_line}\r\nConnection: close\r\n");
    for header in headers {
        response.push_str(header);
        response.push_str("\r\n");
    }
    response.push_str(&format!("Content-Length: {}\r\n\r\n{}", body.len(), body));
    response
}

/// Serve route-specific responses on a loopback listener, keyed by request path.
/// Returns the base URL. Unknown paths get a 404.
fn spawn_path_server(routes: Vec<(String, String)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]);
            let path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/");
            let response = routes
                .iter()
                .find(|(route, _)| route == path)
                .map(|(_, response)| response.clone())
                .unwrap_or_else(|| {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                });
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    format!("http://{addr}")
}

struct ServerHandle {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    reader: std::io::BufReader<std::process::ChildStdout>,
    stderr_rx: mpsc::Receiver<String>,
}

impl ServerHandle {
    fn spawn(cache_dir: &std::path::Path) -> Self {
        let bin = server_binary();
        let mut child = Command::new(bin.clone())
            .env("RUSH_SEARCH_ALLOW_PRIVATE_HOSTS", "true")
            .env("RUSH_SEARCH_CACHE_DIR", cache_dir)
            .env("RUSH_SEARCH_LOG_LEVEL", "warn")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("failed to spawn '{}': {e}", bin));

        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let mut stderr = child.stderr.take().expect("stderr");

        let (stderr_tx, stderr_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            let _ = stderr_tx.send(s);
        });

        let reader = std::io::BufReader::new(stdout);

        let mut handle = Self {
            child,
            stdin,
            reader,
            stderr_rx,
        };

        // initialize
        send(
            &mut handle.stdin,
            &json_rpc(
                1,
                "initialize",
                Some(serde_json::json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "probe", "version": "1" }
                })),
            ),
        );
        let stderr = drain_stderr(&handle.stderr_rx);
        let resp = read_response(&mut handle.reader, &stderr);
        assert_eq!(resp["id"], 1, "stderr: {stderr}");
        assert_eq!(
            resp["result"]["serverInfo"]["name"], "rush-search",
            "stderr: {stderr}"
        );

        // initialized notification
        send(
            &mut handle.stdin,
            &notification("notifications/initialized"),
        );

        handle
    }

    fn call(&mut self, id: u64, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        send(
            &mut self.stdin,
            &json_rpc(
                id,
                "tools/call",
                Some(serde_json::json!({
                    "name": name,
                    "arguments": arguments
                })),
            ),
        );
        let stderr = drain_stderr(&self.stderr_rx);
        let resp = read_response(&mut self.reader, &stderr);
        assert_eq!(resp["id"], id, "stderr: {stderr}");
        resp
    }

    fn finish(self) {
        drop(self.stdin);
        wait_exit(self.child, Duration::from_secs(10), &self.stderr_rx);
    }
}

const STRUCTURED_HTML: &str = r#"<html>
<head>
  <title>Structured  Fixture</title>
  <link rel="canonical" href="https://example.com/canonical">
  <meta property="og:title" content="OG Title">
  <meta property="og:type" content="article">
  <meta property="article:published_time" content="2026-01-01T00:00:00Z">
  <meta name="twitter:card" content="summary_large_image">
  <meta name="twitter:site" content="@example">
  <meta name="description" content="A fixture description">
  <script type="application/ld+json">{"@context":"https://schema.org","@type":"Article","headline":"JSON-LD Headline"}</script>
</head>
<body>
  <div itemscope itemtype="https://schema.org/Article">
    <span itemprop="headline">Microdata Headline</span>
    <a itemprop="url" href="https://example.com/a">link text</a>
    <meta itemprop="datePublished" content="2026-02-02">
  </div>
</body>
</html>"#;

fn html_route(path: &str, body: &str) -> (String, String) {
    (
        path.to_string(),
        raw_http_response(
            "HTTP/1.1 200 OK",
            &["Content-Type: text/html; charset=utf-8".to_string()],
            body,
        ),
    )
}

#[test]
fn mcp_extract_structured_returns_all_sections() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_path_server(vec![html_route("/page", STRUCTURED_HTML)]);
    let url = format!("{base}/page");
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(2, "extract_structured", serde_json::json!({ "url": url }));
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content, got: {resp}"));
    let data: serde_json::Value = serde_json::from_str(text).expect("extract_structured JSON");

    assert_eq!(data["url"], url);
    assert_eq!(data["title"], "Structured Fixture");
    assert_eq!(data["canonical"], "https://example.com/canonical");
    assert_eq!(data["open_graph"]["og:title"], "OG Title");
    assert_eq!(data["open_graph"]["og:type"], "article");
    assert_eq!(
        data["open_graph"]["article:published_time"],
        "2026-01-01T00:00:00Z"
    );
    assert_eq!(data["twitter"]["twitter:card"], "summary_large_image");
    assert_eq!(data["twitter"]["twitter:site"], "@example");
    assert_eq!(data["meta"]["description"], "A fixture description");
    assert_eq!(data["invalid_json_ld"], 0);
    assert_eq!(data["json_ld"][0]["headline"], "JSON-LD Headline");
    assert_eq!(
        data["microdata"][0]["item_type"][0],
        "https://schema.org/Article"
    );
    assert_eq!(
        data["microdata"][0]["properties"]["headline"][0],
        "Microdata Headline"
    );
    assert_eq!(
        data["microdata"][0]["properties"]["url"][0],
        "https://example.com/a"
    );

    server.finish();
}

#[test]
fn mcp_extract_structured_markdown_output() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_path_server(vec![html_route("/page", STRUCTURED_HTML)]);
    let url = format!("{base}/page");
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(
        3,
        "extract_structured",
        serde_json::json!({ "url": url, "format": "markdown" }),
    );
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content, got: {resp}"));

    assert!(
        serde_json::from_str::<serde_json::Value>(text).is_err(),
        "markdown output should not parse as JSON: {text}"
    );
    assert!(text.contains("# Structured Data"), "text: {text}");
    assert!(text.contains("## Open Graph"), "text: {text}");
    assert!(text.contains("## Twitter Card"), "text: {text}");
    assert!(text.contains("## JSON-LD"), "text: {text}");
    assert!(text.contains("## Microdata"), "text: {text}");
    assert!(text.contains("Microdata Headline"), "text: {text}");

    server.finish();
}

#[test]
fn mcp_extract_structured_rejects_invalid_arguments() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(4, "extract_structured", serde_json::json!({ "url": "   " }));
    assert!(resp["error"].is_object(), "expected error, got: {resp}");
    assert_eq!(resp["error"]["code"].as_i64(), Some(-32602), "resp: {resp}");
    assert!(
        resp["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("url"),
        "resp: {resp}"
    );

    let resp = server.call(
        5,
        "extract_structured",
        serde_json::json!({ "url": "http://127.0.0.1:1/page", "format": "xml" }),
    );
    assert!(resp["error"].is_object(), "expected error, got: {resp}");
    assert_eq!(resp["error"]["code"].as_i64(), Some(-32602), "resp: {resp}");
    let message = resp["error"]["message"].as_str().unwrap_or("");
    assert!(message.contains("json"), "unexpected message: {message}");
    assert!(
        message.contains("markdown"),
        "unexpected message: {message}"
    );

    server.finish();
}

#[test]
fn mcp_extract_structured_rejects_non_html_content_type() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_path_server(vec![(
        "/doc".to_string(),
        raw_http_response(
            "HTTP/1.1 200 OK",
            &["Content-Type: application/pdf".to_string()],
            "%PDF-1.4 fake pdf body",
        ),
    )]);
    let url = format!("{base}/doc");
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(6, "extract_structured", serde_json::json!({ "url": url }));
    assert!(resp["error"].is_object(), "expected error, got: {resp}");
    assert_eq!(resp["error"]["code"].as_i64(), Some(-32603), "resp: {resp}");
    let message = resp["error"]["message"].as_str().unwrap_or("");
    assert!(
        message.contains("content-type"),
        "unexpected message: {message}"
    );

    server.finish();
}
