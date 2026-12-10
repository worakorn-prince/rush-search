//! Integration test: MCP `cache_search` tool over stdio (fully offline).
//!
//! A local loopback HTTP server serves a fixture page which is fetched (and thus
//! cached) by the server binary before `cache_search` runs. The server starts
//! with `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS=true` so the SSRF guard permits the
//! loopback address, and with a temporary cache directory. No real network
//! traffic and no search engine is ever contacted.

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

/// Locate the built binary. The binary name contains a hyphen, so the
/// `CARGO_BIN_EXE_*` variable has to be read at runtime.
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
                    "clientInfo": { "name": "cache-probe", "version": "1" }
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

/// Text of the first content block of a successful tool result.
fn result_text<'a>(resp: &'a serde_json::Value, stderr: &str) -> &'a str {
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content, got: {resp} (stderr: {stderr})"))
}

const CACHE_ARTICLE: &str = r#"<html>
<head><title>Cache Fixture</title></head>
<body>
  <nav>Navigation junk</nav>
  <main>
    <article>
      <h1>Cache Fixture Heading</h1>
      <p>The quick brown zorblax jumps over the lazy dog.</p>
    </article>
  </main>
</body>
</html>"#;

/// Fetch the loopback fixture so the page lands in the cache.
fn fetch_fixture(server: &mut ServerHandle, id: u64, url: &str) {
    let resp = server.call(id, "fetch", serde_json::json!({ "url": url }));
    assert!(
        resp["error"].is_null(),
        "fetch failed, cannot seed the cache: {resp}"
    );
}

#[test]
fn mcp_tools_list_includes_cache_search() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(temp.path());

    send(&mut server.stdin, &json_rpc(2, "tools/list", None));
    let stderr = drain_stderr(&server.stderr_rx);
    let resp = read_response(&mut server.reader, &stderr);
    assert_eq!(resp["id"], 2, "stderr: {stderr}");

    let names: Vec<String> = resp["result"]["tools"]
        .as_array()
        .expect("tools is array")
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();

    assert!(
        names.contains(&"cache_search".to_string()),
        "missing cache_search tool: {names:?} (stderr: {stderr})"
    );

    server.finish();
}

#[test]
fn mcp_cache_search_finds_fetched_page() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_html_server(CACHE_ARTICLE);
    let url = format!("{base}/page");
    let mut server = ServerHandle::spawn(temp.path());
    fetch_fixture(&mut server, 3, &url);

    let resp = server.call(4, "cache_search", serde_json::json!({ "query": "zorblax" }));
    let stderr = drain_stderr(&server.stderr_rx);
    assert!(
        resp["error"].is_null(),
        "unexpected error: {resp} (stderr: {stderr})"
    );
    let body: serde_json::Value =
        serde_json::from_str(result_text(&resp, &stderr)).expect("cache_search returns JSON");

    assert_eq!(body["query"], "zorblax");
    assert_eq!(body["total"], 1);
    let results = body["results"].as_array().expect("results is an array");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["url"], url);
    assert_eq!(results[0]["title"], "Cache Fixture");
    let snippet = results[0]["snippet"].as_str().unwrap_or("");
    assert!(snippet.contains("zorblax"), "snippet: {snippet}");
    let hash = results[0]["hash"].as_str().unwrap_or("");
    assert_eq!(hash.len(), 64, "expected SHA-256 hex hash, got: {hash}");
    assert!(results[0]["fetched_at"].as_i64().unwrap_or(0) > 0);
    assert!(results[0]["expires_at"].as_i64().unwrap_or(0) > 0);

    server.finish();
}

#[test]
fn mcp_cache_search_unknown_term_returns_empty() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_html_server(CACHE_ARTICLE);
    let url = format!("{base}/page");
    let mut server = ServerHandle::spawn(temp.path());
    fetch_fixture(&mut server, 5, &url);

    let resp = server.call(
        6,
        "cache_search",
        serde_json::json!({ "query": "nonexistentterm" }),
    );
    let stderr = drain_stderr(&server.stderr_rx);
    assert!(
        resp["error"].is_null(),
        "unexpected error: {resp} (stderr: {stderr})"
    );
    let body: serde_json::Value =
        serde_json::from_str(result_text(&resp, &stderr)).expect("cache_search returns JSON");

    assert_eq!(body["total"], 0);
    assert_eq!(body["results"].as_array().expect("results").len(), 0);

    server.finish();
}

#[test]
fn mcp_cache_search_markdown_output() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_html_server(CACHE_ARTICLE);
    let url = format!("{base}/page");
    let mut server = ServerHandle::spawn(temp.path());
    fetch_fixture(&mut server, 7, &url);

    let resp = server.call(
        8,
        "cache_search",
        serde_json::json!({ "query": "zorblax", "format": "markdown" }),
    );
    let stderr = drain_stderr(&server.stderr_rx);
    assert!(
        resp["error"].is_null(),
        "unexpected error: {resp} (stderr: {stderr})"
    );
    let text = result_text(&resp, &stderr);

    assert!(
        serde_json::from_str::<serde_json::Value>(text).is_err(),
        "markdown output should not parse as JSON: {text}"
    );
    assert!(text.contains("# ผลการค้นหาในแคช: zorblax"), "text: {text}");
    assert!(text.contains("## Cache Fixture"), "text: {text}");
    assert!(text.contains(&format!("URL: {url}")), "text: {text}");
    assert!(text.contains("zorblax"), "text: {text}");
    assert!(text.contains("content_type: text/html"), "text: {text}");

    server.finish();
}

#[test]
fn mcp_cache_search_validates_arguments() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(temp.path());

    let cases = [
        (9u64, serde_json::json!({ "query": "   " }), "query"),
        (
            10,
            serde_json::json!({ "query": "rust", "limit": 0 }),
            "limit",
        ),
        (
            11,
            serde_json::json!({ "query": "rust", "limit": 51 }),
            "limit",
        ),
    ];

    for (id, arguments, expected) in cases {
        let resp = server.call(id, "cache_search", arguments.clone());
        assert!(
            resp["error"].is_object(),
            "expected a JSON-RPC error for {arguments}, got: {resp}"
        );
        assert_eq!(
            resp["error"]["code"].as_i64(),
            Some(-32602),
            "unexpected error code: {resp}"
        );
        let message = resp["error"]["message"].as_str().unwrap_or("");
        assert!(
            message.contains(expected),
            "unexpected error message: {message}"
        );
    }

    server.finish();
}
