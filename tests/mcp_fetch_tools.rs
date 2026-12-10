//! Integration test: MCP handshake + `fetch` / `fetch_batch` tool calls over stdio.
//!
//! Fully offline: a local loopback HTTP server serves the fixtures, and the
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

/// Serve `body` on every connection of a loopback listener; returns the base URL.
fn spawn_html_server(body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    format!("http://{addr}")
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

const ARTICLE: &str = r#"<html>
<head><title>Fetch Fixture</title></head>
<body>
  <nav>Navigation junk</nav>
  <main>
    <article>
      <h1>Fixture Heading</h1>
      <p>Paragraph with <strong>bold</strong> text and a <a href="https://example.com/x">link</a>.</p>
      <ul><li>First item</li><li>Second item</li></ul>
    </article>
  </main>
  <footer>Footer junk</footer>
</body>
</html>"#;

#[test]
fn mcp_tools_list_includes_fetch_tools() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(temp.path());

    send(&mut server.stdin, &json_rpc(2, "tools/list", None));
    let stderr = drain_stderr(&server.stderr_rx);
    let resp = read_response(&mut server.reader, &stderr);
    assert_eq!(resp["id"], 2, "stderr: {stderr}");

    let names: Vec<String> = resp["result"]["tools"]
        .as_array()
        .expect("tools is array (stderr: {stderr})")
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();

    assert!(
        names.contains(&"fetch".to_string()),
        "missing fetch tool: {names:?} (stderr: {stderr})"
    );
    assert!(
        names.contains(&"fetch_batch".to_string()),
        "missing fetch_batch tool: {names:?} (stderr: {stderr})"
    );

    server.finish();
}

#[test]
fn mcp_fetch_tool_returns_extracted_markdown() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_html_server(ARTICLE);
    let url = format!("{base}/page");
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(3, "fetch", serde_json::json!({ "url": url }));
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content, got: {resp}"));
    let page: serde_json::Value = serde_json::from_str(text).expect("fetch returns JSON");

    assert_eq!(page["url"], url);
    assert_eq!(page["title"], "Fetch Fixture");
    assert_eq!(page["content_type"], "text/html; charset=utf-8");
    let content = page["content"].as_str().unwrap();
    assert!(content.contains("# Fixture Heading"), "content: {content}");
    assert!(content.contains("**bold**"), "content: {content}");
    assert!(
        content.contains("[link](https://example.com/x)"),
        "content: {content}"
    );
    assert!(content.contains("- First item"), "content: {content}");
    assert!(!content.contains("Navigation junk"), "content: {content}");
    assert!(!content.contains("Footer junk"), "content: {content}");

    let hash = page["hash"].as_str().unwrap();
    assert_eq!(hash.len(), 64, "expected SHA-256 hex hash, got: {hash}");

    server.finish();
}

#[test]
fn mcp_fetch_tool_honours_max_chars() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_html_server(ARTICLE);
    let url = format!("{base}/page");
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(
        4,
        "fetch",
        serde_json::json!({ "url": url, "max_chars": 25 }),
    );
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content, got: {resp}"));
    let page: serde_json::Value = serde_json::from_str(text).expect("fetch returns JSON");

    let content = page["content"].as_str().unwrap();
    assert_eq!(content.chars().count(), 25, "content: {content}");

    server.finish();
}

#[test]
fn mcp_fetch_batch_tool_returns_one_entry_per_url() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_html_server(ARTICLE);
    let urls = vec![format!("{base}/a"), format!("{base}/b")];
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(
        5,
        "fetch_batch",
        serde_json::json!({ "urls": urls, "max_chars": 40 }),
    );
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content, got: {resp}"));
    let pages: Vec<serde_json::Value> =
        serde_json::from_str(text).expect("fetch_batch returns JSON array");

    assert_eq!(pages.len(), 2);
    for (page, url) in pages.iter().zip(urls.iter()) {
        assert_eq!(page["url"], *url);
        assert!(page["error"].is_null(), "unexpected error: {page}");
        let content = page["content"].as_str().unwrap();
        assert_eq!(content.chars().count(), 40, "content: {content}");
    }

    server.finish();
}

#[test]
fn mcp_fetch_batch_tool_rejects_empty_url_list() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(6, "fetch_batch", serde_json::json!({ "urls": [] }));
    assert!(
        resp["error"].is_object(),
        "expected a JSON-RPC error for empty urls, got: {resp}"
    );
    let message = resp["error"]["message"].as_str().unwrap_or("");
    assert!(
        message.contains("must not be empty"),
        "unexpected error message: {message}"
    );

    server.finish();
}

#[test]
fn mcp_fetch_tool_blocks_private_hosts_when_guard_enabled() {
    let temp = tempfile::TempDir::new().unwrap();
    let bin = server_binary();
    let mut child = Command::new(bin)
        .env("RUSH_SEARCH_ALLOW_PRIVATE_HOSTS", "false")
        .env("RUSH_SEARCH_CACHE_DIR", temp.path())
        .env("RUSH_SEARCH_LOG_LEVEL", "warn")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn server");

    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut stderr = child.stderr.take().expect("stderr");
    let (stderr_tx, stderr_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        let _ = stderr_tx.send(s);
    });
    let mut reader = std::io::BufReader::new(stdout);

    send(
        &mut stdin,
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
    let stderr = drain_stderr(&stderr_rx);
    read_response(&mut reader, &stderr);
    send(&mut stdin, &notification("notifications/initialized"));

    send(
        &mut stdin,
        &json_rpc(
            2,
            "tools/call",
            Some(serde_json::json!({
                "name": "fetch",
                "arguments": { "url": "http://127.0.0.1:1/page" }
            })),
        ),
    );
    let stderr = drain_stderr(&stderr_rx);
    let resp = read_response(&mut reader, &stderr);
    assert_eq!(resp["id"], 2, "stderr: {stderr}");
    assert!(
        resp["error"].is_object(),
        "expected JSON-RPC error for blocked URL, got: {resp}"
    );
    let message = resp["error"]["message"].as_str().unwrap_or("");
    assert!(
        message.contains("unsafe URL") || message.contains("loopback"),
        "unexpected error message: {message}"
    );

    drop(stdin);
    wait_exit(child, Duration::from_secs(10), &stderr_rx);
}

#[test]
fn redirect_to_metadata_endpoint_is_blocked() {
    let temp = tempfile::TempDir::new().unwrap();
    let metadata_url = "http://169.254.169.254/latest/meta-data/";
    let routes = vec![(
        "/start".to_string(),
        raw_http_response(
            "HTTP/1.1 302 Found",
            &[format!("Location: {metadata_url}")],
            "",
        ),
    )];
    let base = spawn_path_server(routes);
    let url = format!("{base}/start");
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(20, "fetch", serde_json::json!({ "url": url }));

    let is_error =
        resp["error"].is_object() || resp["result"]["isError"].as_bool().unwrap_or(false);
    assert!(
        is_error,
        "expected an error for metadata redirect, got: {resp}"
    );
    let message = resp["error"]["message"]
        .as_str()
        .or_else(|| resp["result"]["content"][0]["text"].as_str())
        .unwrap_or("");
    assert!(
        message.contains("unsafe URL")
            || message.contains("unsafe")
            || message.contains("metadata"),
        "unexpected error message: {message}"
    );
    // No page content may be returned for a blocked redirect.
    let returned_content = resp["result"]["content"].as_array();
    assert!(
        returned_content
            .map(|items| items.is_empty())
            .unwrap_or(true),
        "blocked redirect must not return content: {resp}"
    );

    server.finish();
}

#[test]
fn redirect_chain_to_local_page_succeeds() {
    let temp = tempfile::TempDir::new().unwrap();
    let routes = vec![
        (
            "/start".to_string(),
            raw_http_response("HTTP/1.1 302 Found", &["Location: /final".to_string()], ""),
        ),
        (
            "/final".to_string(),
            raw_http_response(
                "HTTP/1.1 200 OK",
                &["Content-Type: text/html; charset=utf-8".to_string()],
                ARTICLE,
            ),
        ),
    ];
    let base = spawn_path_server(routes);
    let url = format!("{base}/start");
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(21, "fetch", serde_json::json!({ "url": url }));
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content, got: {resp}"));
    let page: serde_json::Value = serde_json::from_str(text).expect("fetch returns JSON");

    assert_eq!(page["url"], url);
    let content = page["content"].as_str().unwrap();
    assert!(content.contains("# Fixture Heading"), "content: {content}");

    server.finish();
}
