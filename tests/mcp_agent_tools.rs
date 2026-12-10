//! Integration test: MCP `ask` tool (fully offline).
//!
//! Uses the same harness as `tests/mcp_fetch_tools.rs`. The `ask` tool is
//! validated without any real network access: the default backend is `off`,
//! so validation errors occur before any search/fetch.

use std::io::{BufRead, Read, Write};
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

fn assert_json_rpc_error(resp: &serde_json::Value, expected_code: i64) {
    assert!(
        resp["error"].is_object(),
        "expected a JSON-RPC error, got: {resp}"
    );
    let message = resp["error"]["message"].as_str().unwrap_or("");
    assert!(
        !message.is_empty(),
        "error message must not be empty: {resp}"
    );
    assert_eq!(
        resp["error"]["code"].as_i64(),
        Some(expected_code),
        "unexpected error code: {resp}"
    );
}

#[test]
fn mcp_agent_tools_list_includes_ask() {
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
        names.contains(&"ask".to_string()),
        "missing ask tool: {names:?} (stderr: {stderr})"
    );

    server.finish();
}

#[test]
fn mcp_ask_validation_errors() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(temp.path());

    // empty query
    let resp = server.call(3, "ask", serde_json::json!({ "query": "" }));
    assert_json_rpc_error(&resp, -32602);

    // max_results = 0 (out of 1..=5)
    let resp = server.call(
        4,
        "ask",
        serde_json::json!({ "query": "rust", "max_results": 0 }),
    );
    assert_json_rpc_error(&resp, -32602);

    // max_results = 6 (out of 1..=5)
    let resp = server.call(
        5,
        "ask",
        serde_json::json!({ "query": "rust", "max_results": 6 }),
    );
    assert_json_rpc_error(&resp, -32602);

    // unsupported format
    let resp = server.call(
        6,
        "ask",
        serde_json::json!({ "query": "rust", "format": "xml" }),
    );
    assert_json_rpc_error(&resp, -32602);

    server.finish();
}

#[test]
fn mcp_ask_backend_off_returns_error() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(temp.path());

    // Default backend is `off`: validation must fail before any search.
    let resp = server.call(7, "ask", serde_json::json!({ "query": "rust" }));
    let message = if resp["error"].is_object() {
        resp["error"]["message"].as_str().unwrap_or("").to_string()
    } else {
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    assert!(
        message.contains("agent backend is off"),
        "unexpected message: {message} (resp: {resp})"
    );

    server.finish();
}
