//! Integration test: `download` tool over stdio.
//!
//! Fully offline: a loopback HTTP server serves binary fixtures, the server
//! binary runs with `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS=true` (except for the
//! blocked-host case), and every download is written into a `TempDir`.

use sha2::{Digest, Sha256};
use std::io::{BufRead, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Bytes served by the loopback fixture server.
const PAYLOAD: &[u8] = b"rush-search download fixture\x00\x01\x02binary-tail";

/// Server-side download cap used for validation tests.
const CONFIG_MAX_BYTES: u64 = 1024;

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

/// Serve the same binary payload on every connection of a loopback listener.
/// Returns the base URL.
fn spawn_bytes_server(body: &'static [u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });
    format!("http://{addr}")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

struct TestDirs {
    _temp: tempfile::TempDir,
    cache: PathBuf,
    downloads: PathBuf,
}

fn test_dirs() -> TestDirs {
    let temp = tempfile::TempDir::new().expect("temp dir");
    let cache = temp.path().join("cache");
    let downloads = temp.path().join("downloads");
    TestDirs {
        _temp: temp,
        cache,
        downloads,
    }
}

struct ServerHandle {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    reader: std::io::BufReader<std::process::ChildStdout>,
    stderr_rx: mpsc::Receiver<String>,
}

impl ServerHandle {
    fn spawn(dirs: &TestDirs, allow_private_hosts: bool) -> Self {
        let bin = server_binary();
        let mut child = Command::new(bin.clone())
            .env(
                "RUSH_SEARCH_ALLOW_PRIVATE_HOSTS",
                allow_private_hosts.to_string(),
            )
            .env("RUSH_SEARCH_CACHE_DIR", &dirs.cache)
            .env("RUSH_SEARCH_DOWNLOAD_DIR", &dirs.downloads)
            .env(
                "RUSH_SEARCH_MAX_DOWNLOAD_BYTES",
                CONFIG_MAX_BYTES.to_string(),
            )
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

    fn call(&mut self, id: u64, arguments: serde_json::Value) -> serde_json::Value {
        send(
            &mut self.stdin,
            &json_rpc(
                id,
                "tools/call",
                Some(serde_json::json!({
                    "name": "download",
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

fn expect_success(resp: &serde_json::Value) -> serde_json::Value {
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected a successful download, got: {resp}"));
    serde_json::from_str(text).expect("download returns JSON")
}

fn expect_error(resp: &serde_json::Value) -> (i64, String) {
    assert!(
        resp["error"].is_object(),
        "expected a JSON-RPC error, got: {resp}"
    );
    let code = resp["error"]["code"]
        .as_i64()
        .unwrap_or_else(|| panic!("error without numeric code: {resp}"));
    let message = resp["error"]["message"].as_str().unwrap_or("").to_string();
    (code, message)
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|e| panic!("canonicalize {}: {e}", path.display()))
}

#[test]
fn mcp_download_tool_saves_file_with_sha256() {
    let dirs = test_dirs();
    let base = spawn_bytes_server(PAYLOAD);
    let url = format!("{base}/file.bin");
    let mut server = ServerHandle::spawn(&dirs, true);

    let result = expect_success(&server.call(2, serde_json::json!({ "url": url })));

    assert_eq!(result["url"], url);
    assert_eq!(result["filename"], "file.bin");
    assert_eq!(result["bytes"], PAYLOAD.len() as u64);
    assert_eq!(result["sha256"], sha256_hex(PAYLOAD));
    assert_eq!(result["content_type"], "application/octet-stream");

    let saved = PathBuf::from(
        result["path"]
            .as_str()
            .unwrap_or_else(|| panic!("missing path: {result}")),
    );
    assert!(saved.exists(), "downloaded file must exist: {result}");
    assert!(
        saved.starts_with(canonical(&dirs.downloads)),
        "file must live inside the download dir: {result}"
    );
    assert_eq!(std::fs::read(&saved).expect("read saved file"), PAYLOAD);

    server.finish();
}

#[test]
fn mcp_download_tool_sanitizes_traversal_filename() {
    let dirs = test_dirs();
    let base = spawn_bytes_server(PAYLOAD);
    let url = format!("{base}/payload.bin");
    let mut server = ServerHandle::spawn(&dirs, true);

    let result = expect_success(&server.call(
        3,
        serde_json::json!({ "url": url, "filename": "../evil.bin" }),
    ));

    assert_eq!(result["filename"], "evil.bin");
    let saved = PathBuf::from(result["path"].as_str().expect("path"));
    assert!(saved.starts_with(canonical(&dirs.downloads)));
    assert!(
        !dirs.downloads.parent().unwrap().join("evil.bin").exists(),
        "sanitized download must not escape the download dir"
    );

    server.finish();
}

#[test]
fn mcp_download_tool_rejects_body_over_max_bytes() {
    let dirs = test_dirs();
    let base = spawn_bytes_server(PAYLOAD);
    let url = format!("{base}/big.bin");
    let mut server = ServerHandle::spawn(&dirs, true);

    let (code, message) =
        expect_error(&server.call(4, serde_json::json!({ "url": url, "max_bytes": 1 })));
    assert_eq!(code, -32603, "message: {message}");
    assert!(
        message.contains("too large"),
        "unexpected error message: {message}"
    );

    server.finish();
}

#[test]
fn mcp_download_tool_rejects_zero_max_bytes() {
    let dirs = test_dirs();
    let base = spawn_bytes_server(PAYLOAD);
    let url = format!("{base}/file.bin");
    let mut server = ServerHandle::spawn(&dirs, true);

    let (code, message) =
        expect_error(&server.call(5, serde_json::json!({ "url": url, "max_bytes": 0 })));
    assert_eq!(code, -32602, "message: {message}");
    assert!(
        message.contains("at least 1"),
        "unexpected error message: {message}"
    );

    server.finish();
}

#[test]
fn mcp_download_tool_rejects_max_bytes_above_config() {
    let dirs = test_dirs();
    let base = spawn_bytes_server(PAYLOAD);
    let url = format!("{base}/file.bin");
    let mut server = ServerHandle::spawn(&dirs, true);

    let (code, message) = expect_error(&server.call(
        6,
        serde_json::json!({ "url": url, "max_bytes": CONFIG_MAX_BYTES + 1 }),
    ));
    assert_eq!(code, -32602, "message: {message}");
    assert!(
        message.contains("must not exceed"),
        "unexpected error message: {message}"
    );

    server.finish();
}

#[test]
fn mcp_download_tool_rejects_empty_url() {
    let dirs = test_dirs();
    let mut server = ServerHandle::spawn(&dirs, true);

    let (code, message) = expect_error(&server.call(7, serde_json::json!({ "url": "   " })));
    assert_eq!(code, -32602, "message: {message}");
    assert!(
        message.contains("url must not be empty"),
        "unexpected error message: {message}"
    );

    server.finish();
}

#[test]
fn mcp_download_tool_blocks_loopback_without_allow_private() {
    let dirs = test_dirs();
    let base = spawn_bytes_server(PAYLOAD);
    let url = format!("{base}/file.bin");
    let mut server = ServerHandle::spawn(&dirs, false);

    let (code, message) = expect_error(&server.call(8, serde_json::json!({ "url": url })));
    assert_eq!(code, -32603, "message: {message}");
    assert!(
        message.contains("unsafe URL") || message.contains("loopback"),
        "unexpected error message: {message}"
    );
    assert!(
        !dirs.downloads.exists(),
        "blocked download must not create the download dir"
    );

    server.finish();
}
