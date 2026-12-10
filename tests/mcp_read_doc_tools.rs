//! Integration test: MCP handshake + `read_doc` tool calls over stdio.
//!
//! Fully offline: a local loopback HTTP server serves PDF/DOCX fixtures, and
//! local file access is exercised through `RUSH_SEARCH_DOC_SANDBOX_DIR`.

use std::io::{BufRead, Cursor, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use zip::ZipWriter;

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

fn spawn_pdf_server(pdf_bytes: &[u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let pdf_bytes_static: &'static [u8] = Box::leak(pdf_bytes.to_vec().into_boxed_slice());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/pdf\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                pdf_bytes_static.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(pdf_bytes_static);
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
    fn spawn(sandbox_dir: Option<&std::path::Path>) -> Self {
        let bin = server_binary();
        let mut cmd = Command::new(bin.clone());
        cmd.env("RUSH_SEARCH_ALLOW_PRIVATE_HOSTS", "true");
        cmd.env("RUSH_SEARCH_LOG_LEVEL", "warn");
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        if let Some(dir) = sandbox_dir {
            cmd.env("RUSH_SEARCH_DOC_SANDBOX_DIR", dir);
        }

        let mut child = cmd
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
        read_response(&mut self.reader, &stderr)
    }

    fn list_tools(&mut self, id: u64) -> serde_json::Value {
        send(&mut self.stdin, &json_rpc(id, "tools/list", None));
        let stderr = drain_stderr(&self.stderr_rx);
        read_response(&mut self.reader, &stderr)
    }

    fn finish(self) {
        drop(self.stdin);
        wait_exit(self.child, Duration::from_secs(10), &self.stderr_rx);
    }
}

/// Build a minimal DOCX in memory (`word/document.xml` with "Rush Search DOCX").
fn build_docx() -> Vec<u8> {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Rush Search DOCX</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
    let core_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
                   xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>Sample DOCX Fixture</dc:title>
</cp:coreProperties>"#;
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
</Types>"#;
    let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/main" Target="word/document.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
</Relationships>"#;

    let mut cursor: Cursor<Vec<u8>> = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(&mut cursor);
    zip.start_file::<&str, ()>("[Content_Types].xml", zip::write::FileOptions::default())
        .unwrap();
    zip.write_all(content_types.as_bytes()).unwrap();
    zip.start_file::<&str, ()>("_rels/.rels", zip::write::FileOptions::default())
        .unwrap();
    zip.write_all(rels.as_bytes()).unwrap();
    zip.start_file::<&str, ()>("word/document.xml", zip::write::FileOptions::default())
        .unwrap();
    zip.write_all(doc_xml.as_bytes()).unwrap();
    zip.start_file::<&str, ()>("docProps/core.xml", zip::write::FileOptions::default())
        .unwrap();
    zip.write_all(core_xml.as_bytes()).unwrap();
    zip.finish().unwrap();
    cursor.into_inner()
}

fn extract_text_content(resp: &serde_json::Value) -> String {
    if let Some(text) = resp["result"]["text"].as_str() {
        return text.to_string();
    }
    if let Some(blocks) = resp["result"]["content"].as_array() {
        for block in blocks {
            if block["type"] == "text" {
                if let Some(t) = block["text"].as_str() {
                    return t.to_string();
                }
                if let Some(t) = block["text"]["text"].as_str() {
                    return t.to_string();
                }
            }
        }
    }
    resp.to_string()
}

#[test]
fn mcp_read_doc_pdf_from_loopback() -> Result<(), String> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let pdf_path = std::path::Path::new(&manifest_dir).join("tests/fixtures/docs/sample.pdf");
    let pdf_bytes = std::fs::read(&pdf_path).map_err(|e| format!("read fixture: {e}"))?;
    let url = spawn_pdf_server(&pdf_bytes);

    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(Some(temp.path()));

    let call_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        server.call(1, "read_doc", serde_json::json!({ "source": url }))
    }));
    let resp = match call_result {
        Ok(r) => r,
        Err(p) => return Err(format!("server.call panicked: {:?}", p)),
    };
    if !resp["error"].is_null() {
        return Err(format!(
            "pdf call error: {}",
            serde_json::to_string(&resp).unwrap_or_default()
        ));
    }
    let text = extract_text_content(&resp);
    if !text.contains("Rush Search PDF") {
        return Err(format!(
            "expected 'Rush Search PDF', got: {text} (resp: {})",
            serde_json::to_string(&resp).unwrap_or_default()
        ));
    }

    server.finish();
    Ok(())
}

#[test]
fn mcp_read_doc_docx_from_loopback() {
    let docx_bytes = build_docx();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let docx_bytes_static: &'static [u8] = Box::leak(docx_bytes.into_boxed_slice());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.openxmlformats-officedocument.wordprocessingml.document\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                docx_bytes_static.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(docx_bytes_static);
            let _ = stream.flush();
        }
    });
    let url = format!("http://{addr}");

    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(Some(temp.path()));

    let resp = server.call(2, "read_doc", serde_json::json!({ "source": url }));
    assert!(
        resp["error"].is_null(),
        "expected success, got error: {:?}",
        resp["error"]
    );
    let text = extract_text_content(&resp);
    assert!(
        text.contains("Rush Search DOCX"),
        "expected 'Rush Search DOCX' in extracted text, got: {text}"
    );

    server.finish();
}

#[test]
fn mcp_read_doc_local_file_outside_sandbox() {
    let temp = tempfile::TempDir::new().unwrap();
    let outside = temp.path().join("outside.txt");
    std::fs::write(&outside, b"secret outside content").unwrap();

    let sandbox = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(Some(sandbox.path()));

    let resp = server.call(
        4,
        "read_doc",
        serde_json::json!({ "source": outside.to_string_lossy() }),
    );
    assert_eq!(resp["error"]["code"], -32603);
    assert!(
        resp["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("outside sandbox"),
        "expected 'outside sandbox' in error message, got: {:?}",
        resp["error"]
    );

    server.finish();
}

#[test]
fn mcp_read_doc_local_file_without_sandbox_disabled() {
    let mut server = ServerHandle::spawn(None);

    let resp = server.call(5, "read_doc", serde_json::json!({ "source": "/etc/hosts" }));
    assert_eq!(resp["error"]["code"], -32603);
    assert!(
        resp["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("disabled"),
        "expected 'disabled' in error message, got: {:?}",
        resp["error"]
    );

    server.finish();
}

#[test]
fn mcp_read_doc_validation_errors() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(Some(temp.path()));

    let resp = server.call(6, "read_doc", serde_json::json!({ "source": "" }));
    assert_eq!(resp["error"]["code"], -32602);

    let resp = server.call(
        7,
        "read_doc",
        serde_json::json!({ "source": "http://127.0.0.1:1/x.pdf", "max_chars": 0 }),
    );
    assert_eq!(resp["error"]["code"], -32602);

    let resp = server.call(
        8,
        "read_doc",
        serde_json::json!({ "source": "http://127.0.0.1:1/x.pdf", "format": "xml" }),
    );
    assert_eq!(resp["error"]["code"], -32602);

    server.finish();
}

#[test]
fn mcp_read_doc_non_pdf_docx_from_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let response = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello world";
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    let url = format!("http://{addr}");

    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(Some(temp.path()));

    let resp = server.call(9, "read_doc", serde_json::json!({ "source": url }));
    assert_eq!(resp["error"]["code"], -32603);

    server.finish();
}

#[test]
fn mcp_tools_list_includes_read_doc() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut server = ServerHandle::spawn(Some(temp.path()));

    let resp = server.list_tools(10);
    assert!(
        resp["error"].is_null(),
        "expected success, got error: {:?}",
        resp["error"]
    );
    let tools = resp["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(
        names.contains(&"read_doc"),
        "read_doc not in tools list: {names:?}"
    );

    server.finish();
}
