//! End-to-end MCP smoke test (fully offline).
//!
//! Spawns the built binary, performs the MCP handshake over stdio, checks the
//! complete tool inventory, exercises the basic roundtrip tools, fetches pages
//! from a local loopback HTTP server (with `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS=true`),
//! and verifies the argument validation errors.
//!
//! No real network traffic: `search`/`research` are never invoked with payloads
//! that would fan out to the real engines.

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
    match std::env::var("CARGO_BIN_EXE_rush-search") {
        Ok(b) => b,
        Err(_) => {
            let manifest_dir =
                std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
            std::path::Path::new(&manifest_dir)
                .join("target")
                .join("debug")
                .join("rush-search.exe")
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
                    "clientInfo": { "name": "e2e-probe", "version": "1" }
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
        assert!(
            resp["result"]["capabilities"]["tools"].is_object(),
            "missing tools capability (stderr: {stderr})"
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

fn assert_json_rpc_error(resp: &serde_json::Value, expected_code: Option<i64>) {
    assert!(
        resp["error"].is_object(),
        "expected a JSON-RPC error, got: {resp}"
    );
    let message = resp["error"]["message"].as_str().unwrap_or("");
    assert!(
        !message.is_empty(),
        "error message must not be empty: {resp}"
    );
    if let Some(code) = expected_code {
        assert_eq!(
            resp["error"]["code"].as_i64(),
            Some(code),
            "unexpected error code: {resp}"
        );
    }
}

/// Collect the error message of a failed tool call, whether the server reported
/// it as a JSON-RPC error or as a tool result with `isError: true`.
fn tool_error_message(resp: &serde_json::Value) -> String {
    if resp["error"].is_object() {
        return resp["error"]["message"].as_str().unwrap_or("").to_string();
    }
    let is_error = resp["result"]["isError"].as_bool().unwrap_or(false);
    assert!(is_error, "expected an error, got: {resp}");
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

const E2E_ARTICLE: &str = r#"<html>
<head><title>E2E Fixture</title></head>
<body>
  <nav>Navigation junk</nav>
  <main>
    <article>
      <h1>E2E Heading</h1>
      <p>Paragraph with <strong>bold</strong> text and a <a href="https://example.com/x">link</a>.</p>
      <ul><li>First item</li><li>Second item</li></ul>
    </article>
  </main>
  <footer>Footer junk</footer>
</body>
</html>"#;

const EXPECTED_TOOLS: [&str; 14] = [
    "ping",
    "server_info",
    "engines",
    "search",
    "fetch",
    "fetch_batch",
    "research",
    "cache_search",
    "extract_structured",
    "compare",
    "download",
    "read_doc",
    "paper_graph",
    "ask",
];

#[test]
fn e2e_handshake_and_full_tool_inventory() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(temp.path());

    send(&mut server.stdin, &json_rpc(2, "tools/list", None));
    let stderr = drain_stderr(&server.stderr_rx);
    let resp = read_response(&mut server.reader, &stderr);
    assert_eq!(resp["id"], 2, "stderr: {stderr}");

    let tools = resp["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools must be an array: {resp} (stderr: {stderr})"));

    let names: Vec<String> = tools
        .iter()
        .map(|t| {
            t["name"]
                .as_str()
                .unwrap_or_else(|| panic!("tool without a name: {t}"))
                .to_string()
        })
        .collect();

    assert_eq!(
        names.len(),
        EXPECTED_TOOLS.len(),
        "expected exactly {} tools, got {names:?} (stderr: {stderr})",
        EXPECTED_TOOLS.len()
    );
    for expected in EXPECTED_TOOLS {
        assert!(
            names.contains(&expected.to_string()),
            "missing tool '{expected}': {names:?} (stderr: {stderr})"
        );
    }

    for tool in tools {
        // Descriptions must be present and non-empty.
        let description = tool["description"].as_str().unwrap_or("");
        assert!(
            !description.trim().is_empty(),
            "tool '{}' has an empty description: {tool}",
            tool["name"]
        );
        // Every tool must advertise an input schema object.
        assert!(
            tool["inputSchema"].is_object(),
            "tool '{}' has no inputSchema: {tool}",
            tool["name"]
        );
    }

    server.finish();
}

#[test]
fn e2e_ping_and_server_info_roundtrip() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(temp.path());

    // ping without echo
    let resp = server.call(3, "ping", serde_json::json!({}));
    let stderr = drain_stderr(&server.stderr_rx);
    let text = result_text(&resp, &stderr);
    assert!(text.starts_with("pong"), "unexpected ping response: {text}");
    assert!(text.contains("uptime_ms="), "missing uptime_ms: {text}");

    // ping with echo
    let resp = server.call(4, "ping", serde_json::json!({ "echo": "e2e" }));
    let stderr = drain_stderr(&server.stderr_rx);
    let text = result_text(&resp, &stderr);
    assert!(
        text.contains("pong: e2e"),
        "unexpected ping echo response: {text}"
    );

    // server_info
    let resp = server.call(5, "server_info", serde_json::json!({}));
    let stderr = drain_stderr(&server.stderr_rx);
    let info: serde_json::Value =
        serde_json::from_str(result_text(&resp, &stderr)).expect("server_info returns JSON");
    assert_eq!(info["name"], "rush-search");
    assert_eq!(
        info["version"],
        env!("CARGO_PKG_VERSION"),
        "version must match the crate version"
    );

    server.finish();
}

#[test]
fn e2e_fetch_json_offline() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_html_server(E2E_ARTICLE);
    let url = format!("{base}/page");
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(6, "fetch", serde_json::json!({ "url": url }));
    let stderr = drain_stderr(&server.stderr_rx);
    assert!(
        resp["error"].is_null(),
        "unexpected error: {resp} (stderr: {stderr})"
    );

    let page: serde_json::Value =
        serde_json::from_str(result_text(&resp, &stderr)).expect("fetch returns JSON");
    assert_eq!(page["url"], url);
    assert_eq!(page["title"], "E2E Fixture");
    let content_type = page["content_type"].as_str().unwrap_or("");
    assert!(
        content_type.contains("text/html"),
        "unexpected content_type: {content_type}"
    );

    let content = page["content"].as_str().unwrap();
    assert!(content.contains("# E2E Heading"), "content: {content}");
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
fn e2e_fetch_markdown_offline() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_html_server(E2E_ARTICLE);
    let url = format!("{base}/page");
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(
        7,
        "fetch",
        serde_json::json!({ "url": url, "format": "markdown" }),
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
    assert!(text.contains("# E2E Fixture"), "text: {text}");
    assert!(text.contains(&format!("URL: {url}")), "text: {text}");
    assert!(text.contains("# E2E Heading"), "text: {text}");
    assert!(text.contains("**bold**"), "text: {text}");
    assert!(!text.contains("Navigation junk"), "text: {text}");
    assert!(!text.contains("Footer junk"), "text: {text}");

    server.finish();
}

#[test]
fn e2e_validation_errors() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(temp.path());

    // fetch without `url` (rejected during argument deserialization)
    let resp = server.call(8, "fetch", serde_json::json!({}));
    let message = tool_error_message(&resp);
    assert!(
        message.contains("url"),
        "unexpected message: {message} ({resp})"
    );

    // fetch_batch with an empty urls list
    let resp = server.call(9, "fetch_batch", serde_json::json!({ "urls": [] }));
    assert_json_rpc_error(&resp, Some(-32602));
    assert!(
        resp["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("must not be empty"),
        "unexpected message: {resp}"
    );

    // research with a blank query
    let resp = server.call(10, "research", serde_json::json!({ "query": "   " }));
    assert_json_rpc_error(&resp, Some(-32602));
    assert!(
        resp["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("query"),
        "unexpected message: {resp}"
    );

    // research with max_results = 0
    let resp = server.call(
        11,
        "research",
        serde_json::json!({ "query": "rust", "max_results": 0 }),
    );
    assert_json_rpc_error(&resp, Some(-32602));
    assert!(
        resp["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("max_results"),
        "unexpected message: {resp}"
    );

    // fetch with an unsupported format (rejected before any network access)
    let resp = server.call(
        12,
        "fetch",
        serde_json::json!({ "url": "http://127.0.0.1:1/page", "format": "xml" }),
    );
    assert_json_rpc_error(&resp, Some(-32602));
    let message = resp["error"]["message"].as_str().unwrap_or("");
    assert!(message.contains("json"), "unexpected message: {message}");
    assert!(
        message.contains("markdown"),
        "unexpected message: {message}"
    );

    server.finish();
}
