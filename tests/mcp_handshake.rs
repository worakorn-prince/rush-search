//! Integration test: real MCP handshake + tool call over stdio (offline).
//! Spawns the built binary and speaks raw JSON-RPC lines to it.
//! stderr is captured and attached to any panic so server crashes are visible.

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

/// Send one JSON-RPC message as a single line, then flush.
fn send(w: &mut impl Write, value: &serde_json::Value) {
    writeln!(w, "{}", serde_json::to_string(value).unwrap()).unwrap();
    w.flush().unwrap();
}

/// Read exactly one non-empty line from stdout.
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

/// Parse one JSON-RPC response line and return the parsed value.
fn read_response(reader: &mut impl BufRead, stderr: &str) -> serde_json::Value {
    let line = read_line(reader, stderr);
    serde_json::from_str(&line)
        .unwrap_or_else(|e| panic!("invalid JSON from server: {line} ({e}) (stderr: {stderr})"))
}

/// Drain anything available on the stderr channel right now (non-blocking).
fn drain_stderr(rx: &mpsc::Receiver<String>) -> String {
    let mut out = String::new();
    while let Ok(chunk) = rx.try_recv() {
        out.push_str(&chunk);
    }
    out
}

/// Wait for the child to exit, up to `timeout`. Panics on timeout or non-zero exit.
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

#[test]
fn mcp_handshake_and_ping() {
    let bin = match std::env::var("CARGO_BIN_EXE_rush-search")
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
    };
    let mut child = Command::new(bin.clone())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn '{}': {e}", bin));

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

    // 1. initialize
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
    let resp = read_response(&mut reader, &stderr);
    assert_eq!(resp["id"], 1, "stderr: {stderr}");
    assert_eq!(
        resp["result"]["serverInfo"]["name"], "rush-search",
        "stderr: {stderr}"
    );
    assert!(
        resp["result"]["capabilities"]["tools"].is_object(),
        "stderr: {stderr}"
    );

    // 2. initialized notification
    send(&mut stdin, &notification("notifications/initialized"));

    // 3. tools/list
    send(&mut stdin, &json_rpc(2, "tools/list", None));
    let stderr = drain_stderr(&stderr_rx);
    let resp = read_response(&mut reader, &stderr);
    assert_eq!(resp["id"], 2, "stderr: {stderr}");
    let names: Vec<String> = resp["result"]["tools"]
        .as_array()
        .expect("tools is array (stderr: {stderr})")
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        names.contains(&"ping".to_string()),
        "missing ping tool: {names:?} (stderr: {stderr})"
    );
    assert!(
        names.contains(&"server_info".to_string()),
        "missing server_info tool: {names:?} (stderr: {stderr})"
    );

    // 4. tools/call ping with echo
    send(
        &mut stdin,
        &json_rpc(
            3,
            "tools/call",
            Some(serde_json::json!({
                "name": "ping",
                "arguments": { "echo": "hello" }
            })),
        ),
    );
    let stderr = drain_stderr(&stderr_rx);
    let resp = read_response(&mut reader, &stderr);
    assert_eq!(resp["id"], 3, "stderr: {stderr}");
    let content = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        content.contains("pong: hello"),
        "unexpected ping response: {content} (stderr: {stderr})"
    );
    assert!(
        content.contains("uptime_ms="),
        "missing uptime_ms: {content} (stderr: {stderr})"
    );

    // 5. tools/call server_info (no args)
    send(
        &mut stdin,
        &json_rpc(
            4,
            "tools/call",
            Some(serde_json::json!({
                "name": "server_info",
                "arguments": {}
            })),
        ),
    );
    let stderr = drain_stderr(&stderr_rx);
    let resp = read_response(&mut reader, &stderr);
    assert_eq!(resp["id"], 4, "stderr: {stderr}");
    let info_text = resp["result"]["content"][0]["text"].as_str().unwrap();
    let info: serde_json::Value = serde_json::from_str(info_text).unwrap();
    assert_eq!(info["name"], "rush-search", "stderr: {stderr}");

    // 6. close stdin -> server exits 0
    drop(stdin);
    wait_exit(child, Duration::from_secs(10), &stderr_rx);
}
