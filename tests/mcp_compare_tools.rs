//! Integration test: MCP `compare` tool over stdio (fully offline).
//!
//! A loopback HTTP server serves three fixtures (plus a 404 route), and the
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

/// Build a raw HTTP/1.1 200 response with an HTML body.
fn html_response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

/// Serve route-specific responses on a loopback listener, keyed by request path.
/// Unknown paths get a 404. Returns the base URL.
fn spawn_path_server(routes: Vec<(&'static str, String)>) -> String {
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
                .find(|(route, _)| *route == path)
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
                    "clientInfo": { "name": "compare-probe", "version": "1" }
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
fn result_text(resp: &serde_json::Value) -> String {
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content, got: {resp}"))
        .to_string()
}

/// Parse the JSON report returned by `compare`.
fn report_from(resp: &serde_json::Value) -> serde_json::Value {
    let text = result_text(resp);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("compare must return JSON: {text} ({e})"))
}

fn similarity_score(report: &serde_json::Value, a: u64, b: u64) -> f64 {
    report["similarities"]
        .as_array()
        .unwrap_or_else(|| panic!("similarities must be an array: {report}"))
        .iter()
        .find(|pair| pair["a"].as_u64() == Some(a) && pair["b"].as_u64() == Some(b))
        .unwrap_or_else(|| panic!("missing similarity pair ({a}, {b}): {report}"))["score"]
        .as_f64()
        .expect("similarity score must be a number")
}

const PAGE_A: &str = r#"<html>
<head><title>Alpha Page</title></head>
<body><main><article>
<h1>Rust async runtime alpha</h1>
<p>tokio executor scheduler runtime task future poll sharedone sharedtwo sharedthree</p>
<p>alphaalpha alphabeta commonword</p>
</article></main></body>
</html>"#;

const PAGE_B: &str = r#"<html>
<head><title>Beta Page</title></head>
<body><main><article>
<h1>Rust async runtime beta</h1>
<p>tokio executor scheduler runtime task future poll sharedone sharedtwo sharedthree</p>
<p>betaword betatwo commonword</p>
</article></main></body>
</html>"#;

const PAGE_C: &str = r#"<html>
<head><title>Charlie Page</title></head>
<body><main><article>
<h1>Cooking sourdough bread</h1>
<p>flour water yeast salt oven bake dough kitchen recipe delicious commonword</p>
</article></main></body>
</html>"#;

#[test]
fn mcp_compare_tool_reports_pages_similarity_and_terms() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_path_server(vec![
        ("/a", html_response(PAGE_A)),
        ("/b", html_response(PAGE_B)),
        ("/c", html_response(PAGE_C)),
    ]);
    let urls = vec![
        format!("{base}/a"),
        format!("{base}/b"),
        format!("{base}/c"),
    ];
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(3, "compare", serde_json::json!({ "urls": urls }));
    assert!(resp["error"].is_null(), "unexpected error: {resp}");
    let report = report_from(&resp);

    let pages = report["pages"].as_array().expect("pages array");
    assert_eq!(pages.len(), 3, "report: {report}");
    for (page, url) in pages.iter().zip(urls.iter()) {
        assert_eq!(page["url"], *url);
        assert_eq!(page["ok"], true, "page: {page}");
        assert!(page["chars"].as_u64().unwrap() > 0, "page: {page}");
        assert!(page["words"].as_u64().unwrap() > 0, "page: {page}");
        assert!(page["tokens"].as_u64().unwrap() > 0, "page: {page}");
    }

    let similarities = report["similarities"].as_array().expect("similarities");
    assert_eq!(similarities.len(), 3, "one entry per ok pair: {report}");
    let similar = similarity_score(&report, 0, 1);
    let different = similarity_score(&report, 0, 2);
    assert!(
        similar > different,
        "pages A and B should be more similar than A and C: {similar} vs {different}"
    );
    assert!(similar > 0.4, "expected a high A/B score, got {similar}");

    let shared = report["shared_terms"].as_array().expect("shared terms");
    assert!(
        shared.iter().any(|term| term == "commonword"),
        "shared terms: {shared:?}"
    );

    let unique = report["unique_terms"].as_array().expect("unique terms");
    let entry_b = unique
        .iter()
        .find(|entry| entry["url"] == urls[1])
        .expect("unique terms entry for page B");
    let terms_b: Vec<&str> = entry_b["terms"]
        .as_array()
        .expect("terms array")
        .iter()
        .map(|term| term.as_str().unwrap_or(""))
        .collect();
    assert!(
        terms_b.contains(&"betaword"),
        "B-only term missing: {terms_b:?}"
    );

    server.finish();
}

#[test]
fn mcp_compare_tool_markdown_format() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_path_server(vec![
        ("/a", html_response(PAGE_A)),
        ("/b", html_response(PAGE_B)),
    ]);
    let urls = vec![format!("{base}/a"), format!("{base}/b")];
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(
        4,
        "compare",
        serde_json::json!({ "urls": urls, "format": "markdown" }),
    );
    assert!(resp["error"].is_null(), "unexpected error: {resp}");
    let text = result_text(&resp);

    assert!(
        serde_json::from_str::<serde_json::Value>(&text).is_err(),
        "markdown output should not parse as JSON: {text}"
    );
    assert!(text.contains("# เปรียบเทียบ 2 หน้า"), "text: {text}");
    assert!(text.contains("## ความคล้าย (Jaccard)"), "text: {text}");
    assert!(text.contains("## คำที่พบร่วมกัน"), "text: {text}");
    assert!(text.contains("## คำเฉพาะของแต่ละหน้า"), "text: {text}");
    assert!(text.contains(&urls[0]), "text: {text}");

    server.finish();
}

#[test]
fn mcp_compare_tool_rejects_invalid_arguments() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_path_server(vec![
        ("/a", html_response(PAGE_A)),
        ("/b", html_response(PAGE_B)),
    ]);
    let url_a = format!("{base}/a");
    let url_b = format!("{base}/b");
    let mut server = ServerHandle::spawn(temp.path());

    let eleven_urls: Vec<String> = (0..11).map(|index| format!("{base}/p{index}")).collect();
    let cases = vec![
        ("empty urls", serde_json::json!({ "urls": [] })),
        ("single url", serde_json::json!({ "urls": [url_a] })),
        ("too many urls", serde_json::json!({ "urls": eleven_urls })),
        ("blank url", serde_json::json!({ "urls": [url_a, "   "] })),
        (
            "zero max_chars",
            serde_json::json!({ "urls": [url_a, url_b], "max_chars": 0 }),
        ),
    ];

    for (id, (label, arguments)) in (10..).zip(cases) {
        let resp = server.call(id, "compare", arguments);
        assert!(
            resp["error"].is_object(),
            "expected a JSON-RPC error for {label}, got: {resp}"
        );
        assert_eq!(
            resp["error"]["code"].as_i64(),
            Some(-32602),
            "expected -32602 for {label}: {resp}"
        );
        let message = resp["error"]["message"].as_str().unwrap_or("");
        assert!(
            !message.is_empty(),
            "error message must not be empty for {label}: {resp}"
        );
    }

    server.finish();
}

#[test]
fn mcp_compare_tool_tolerates_failed_page() {
    let temp = tempfile::TempDir::new().unwrap();
    let base = spawn_path_server(vec![
        ("/a", html_response(PAGE_A)),
        ("/b", html_response(PAGE_B)),
    ]);
    let urls = vec![
        format!("{base}/a"),
        format!("{base}/b"),
        format!("{base}/missing"),
    ];
    let mut server = ServerHandle::spawn(temp.path());

    let resp = server.call(5, "compare", serde_json::json!({ "urls": urls }));
    assert!(resp["error"].is_null(), "unexpected error: {resp}");
    let report = report_from(&resp);

    let pages = report["pages"].as_array().expect("pages array");
    assert_eq!(pages.len(), 3, "report: {report}");
    assert_eq!(pages[0]["ok"], true);
    assert_eq!(pages[1]["ok"], true);
    assert_eq!(pages[2]["ok"], false, "page: {}", pages[2]);
    assert_eq!(pages[2]["url"], urls[2]);
    assert!(pages[2]["error"].is_string(), "page: {}", pages[2]);
    let message = pages[2]["error"].as_str().unwrap_or("");
    assert!(
        message.contains("404"),
        "unexpected error message: {message}"
    );
    assert_eq!(pages[2]["chars"], 0);

    // Only the two ok pages are compared.
    let similarities = report["similarities"].as_array().expect("similarities");
    assert_eq!(similarities.len(), 1, "report: {report}");

    server.finish();
}
