//! อ่านข้อความจากไฟล์ PDF / DOCX (ดึงจาก URL ผ่าน SSRF guard หรืออ่านไฟล์ใน sandbox)
//!
//! PDF ใช้ `lopdf` (อ่าน content stream แล้วแยกตัวอักษรจาก operators `Tj`, `TJ`, `'`, `"`)
//! DOCX ใช้ `zip` เปิด `word/document.xml` แล้ว `quick-xml` อ่าน `<w:t>` / `<w:p>` ฯลฯ

use crate::config::AppConfig;
use crate::error::AppError;
use crate::formatting::{OutputFormat, estimate_tokens};
use crate::httpfetch::HttpFetcher;
use crate::url_safety::is_safe_url;
use lopdf::content::Operation;
use lopdf::{Document, Object, StringFormat};
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::Serialize;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;
use zip::ZipArchive;

use content_decode::decode_content;

/// จำนวน bytes สูงสุดที่ยอมให้อ่านจาก `word/document.xml` ภายใน DOCX
/// (กัน zip bomb ขนาดเล็ก: อ่านได้สูงสุด `max_doc_bytes`)
const MAX_DOCX_XML_READ: usize = 4 * 1024 * 1024;

/// ชนิดเอกสารที่รองรับ
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    Pdf,
    Docx,
}

impl std::fmt::Display for DocKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DocKind::Pdf => write!(f, "pdf"),
            DocKind::Docx => write!(f, "docx"),
        }
    }
}

/// ตัวเลือกการอ่านเอกสาร
#[derive(Debug, Clone, Default)]
pub struct ReadDocOptions {
    /// จำนวนตัวอักษรสูงสุดที่จะคืน (None = ใช้ `config.safety.max_content_chars`)
    pub max_chars: Option<usize>,
}

/// ผลลัพธ์การอ่านเอกสาร
#[derive(Debug, Clone, Serialize)]
pub struct ReadDocResult {
    pub source: String, // URL หรือ path ที่อ่าน
    pub kind: String,   // "pdf" | "docx"
    pub title: Option<String>,
    pub text: String,
    pub chars: usize,
    pub tokens: usize,
    pub truncated: bool,
}

/// ตรวจชนิดเอกสารจาก magic bytes (PDF: `%PDF-`, DOCX: zip ที่มี `word/document.xml`)
pub fn detect_kind(bytes: &[u8]) -> Option<DocKind> {
    if bytes.starts_with(b"%PDF-") {
        return Some(DocKind::Pdf);
    }
    if bytes.starts_with(b"PK\x03\x04") {
        if let Ok(mut archive) = ZipArchive::new(Cursor::new(bytes)) {
            if archive.by_name("word/document.xml").is_ok() {
                return Some(DocKind::Docx);
            }
        }
    }
    None
}

/// ยุบช่องว่างทุกรูปแบบให้เหลือช่องว่างเดียวแล้วตัดหัวท้าย
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// ยุบ newline เกิน 2 บรรทัดติดให้เหลือ 2 บรรทัดแล้วตัดหัวท้าย
fn collapse_newlines(text: &str) -> String {
    let mut out = String::new();
    let mut blank_run = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            blank_run += 1;
            if blank_run <= 2 {
                out.push(ch);
            }
        } else {
            blank_run = 0;
            out.push(ch);
        }
    }
    collapse_whitespace(&out).trim().to_string()
}

/// ตัด `s` ให้เหลือไม่เกิน `max_chars` ตัวอักษร (ตัดที่ char boundary ปลอดภัยกับ UTF-8)
/// คืน (ข้อความที่ตัดแล้ว, ถูกตัดหรือไม่)
fn truncate_chars(s: &str, max_chars: usize) -> (String, bool) {
    let count = s.chars().count();
    if count <= max_chars {
        return (s.to_string(), false);
    }
    let truncated = s.chars().take(max_chars).collect::<String>();
    (truncated, true)
}

/// แปลง `Object` ของ lopdf เป็นสตริง (best-effort, ไม่ panic)
fn object_to_string(obj: &Object) -> String {
    match obj {
        Object::Null => String::new(),
        Object::Boolean(b) => b.to_string(),
        Object::Integer(i) => i.to_string(),
        Object::Real(r) => r.to_string(),
        Object::Name(n) => String::from_utf8_lossy(n).to_string(),
        Object::String(s, _) => String::from_utf8_lossy(s).to_string(),
        Object::Stream(stream) => String::from_utf8_lossy(&stream.content).to_string(),
        Object::Array(arr) => arr
            .iter()
            .map(object_to_string)
            .collect::<Vec<_>>()
            .join(" "),
        Object::Dictionary(dict) => dict
            .iter()
            .map(|(k, v)| format!("{}:{}", String::from_utf8_lossy(k), object_to_string(v)))
            .collect::<Vec<_>>()
            .join(" "),
        Object::Reference(_id) => String::new(),
    }
}

/// ดึงข้อความ text layer จาก PDF ด้วย lopdf (เวอร์ชัน 0.42: เดิน content stream เองเพราะไม่มี extract_text)
///
/// เวอร์ชัน synchronous นี้คืน error เดิม (`no extractable text in PDF`) เมื่อไม่มี text
/// layer — การ OCR fallback รันเฉพาะในเส้นทาง async [`extract_pdf_text_async`] เท่านั้น
pub fn extract_pdf_text(bytes: &[u8]) -> Result<String, AppError> {
    let doc = Document::load_mem(bytes)
        .map_err(|e| AppError::FetchError(format!("pdf load failed: {e}")))?;

    let mut texts: Vec<String> = Vec::new();
    let mut in_text = false;

    for page_id in doc.page_iter() {
        let content_bytes = match doc.get_page_content(page_id) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        let operations = decode_content(&content_bytes);
        for operation in operations {
            match operation.operator.as_str() {
                "BT" => in_text = true,
                "ET" => in_text = false,
                "Tj" | "'" | "\"" => {
                    if in_text {
                        for operand in &operation.operands {
                            if matches!(operand, Object::String(..)) {
                                let text = object_to_string(operand);
                                if !text.is_empty() {
                                    texts.push(text);
                                    texts.push(" ".to_string());
                                }
                            }
                        }
                    }
                }
                "TJ" if in_text => {
                    if let Some(Object::Array(arr)) = operation.operands.first() {
                        for item in arr {
                            if let Object::String(s, _) = item {
                                if let Ok(text) = String::from_utf8(s.clone()) {
                                    texts.push(text);
                                    texts.push(" ".to_string());
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let text = collapse_whitespace(&texts.join(""));
    if text.is_empty() {
        return Err(AppError::FetchError(
            "no extractable text in PDF".to_string(),
        ));
    }
    Ok(text)
}

/// ดึงข้อความจาก PDF แบบ async: parse synchronous (lopdf) รันใน `spawn_blocking`
/// และถ้าไม่มี text layer ให้ OCR ภายนอกด้วย `tokio::process` พร้อม timeout
/// (error เดิมทุกกรณีที่ OCR ใช้ไม่ได้/พัง/ว่าง)
pub async fn extract_pdf_text_async(
    bytes: &[u8],
    ocr_timeout: Duration,
) -> Result<String, AppError> {
    let owned = bytes.to_vec();
    let layer_result = tokio::task::spawn_blocking(move || extract_pdf_text(&owned))
        .await
        .map_err(|e| AppError::FetchError(format!("pdf parse task failed: {e}")))?;
    match layer_result {
        Ok(text) => Ok(text),
        Err(AppError::FetchError(message)) if message == NO_PDF_TEXT_MESSAGE => {
            if let Some(tools) = find_ocr_tools() {
                if let Ok(ocr_text) = ocr_pdf_text_async(bytes, &tools, ocr_timeout).await {
                    let ocr_text = collapse_whitespace(&ocr_text);
                    if !ocr_text.is_empty() {
                        return Ok(ocr_text);
                    }
                }
            }
            Err(AppError::FetchError(message))
        }
        other => other,
    }
}

/// จำนวนหน้าแรกสุดที่ OCR (แปลงเป็นภาพ) สำหรับ PDF ไม่มีข้อความ
const OCR_MAX_PAGES: usize = 3;

/// ข้อความ error เดิมเมื่อ PDF อ่านข้อความไม่ได้ (รวมกรณี OCR ใช้ไม่ได้/พัง)
const NO_PDF_TEXT_MESSAGE: &str = "no extractable text in PDF";

/// เครื่องมือภายนอกสำหรับ OCR ที่หาเจอใน PATH
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrTools {
    pub pdftoppm: PathBuf,
    pub tesseract: PathBuf,
}

/// หาไฟล์ชื่อ `name` ใน PATH ที่กำหนด (แยก unit test ได้โดยไม่แตะ env จริง)
fn find_in_path(name: &str, path_value: &str) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_value) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        for extension in ["exe", "cmd", "bat"] {
            let with_extension = candidate.with_extension(extension);
            if with_extension.is_file() {
                return Some(with_extension);
            }
        }
    }
    None
}

/// หา `pdftoppm` + `tesseract` ครบทั้งคู่ใน PATH ที่กำหนด
fn find_ocr_tools_in_path(path_value: &str) -> Option<OcrTools> {
    Some(OcrTools {
        pdftoppm: find_in_path("pdftoppm", path_value)?,
        tesseract: find_in_path("tesseract", path_value)?,
    })
}

/// หาเครื่องมือ OCR ใน PATH ของระบบปัจจุบัน
fn find_ocr_tools() -> Option<OcrTools> {
    let path_value = std::env::var("PATH").unwrap_or_default();
    find_ocr_tools_in_path(&path_value)
}

/// ประกอบอาร์กิวเมนต์ `pdftoppm`: แปลงไม่เกิน [`OCR_MAX_PAGES`] หน้าแรกเป็น PNG
fn build_pdftoppm_args(pdf_path: &Path, prefix: &Path) -> Vec<String> {
    vec![
        "-png".to_string(),
        "-f".to_string(),
        "1".to_string(),
        "-l".to_string(),
        OCR_MAX_PAGES.to_string(),
        pdf_path.to_string_lossy().into_owned(),
        prefix.to_string_lossy().into_owned(),
    ]
}

/// ประกอบอาร์กิวเมนต์ `tesseract`: อ่านภาพแล้วพิมพ์ข้อความออก stdout
fn build_tesseract_args(image_path: &Path) -> Vec<String> {
    vec![
        image_path.to_string_lossy().into_owned(),
        "stdout".to_string(),
    ]
}

/// ตัวนับสำหรับตั้งชื่อโฟลเดอร์ temp ของ OCR ให้ไม่ชนกัน
static OCR_TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// รันคำสั่งภายนอกโดย stdout เขียนลงไฟล์ `stdout_path` (เลี่ยง pipe buffer ตันและ
/// ไม่ต้องอ่าน stdout พร้อมรอ) ภายใต้ `timeout`: หมดเวลาให้ฆ่าโปรเซสลูกและรอเก็บ
/// ศพโปรเซสนั้นให้เสร็จก่อนคืน error เดิม — ไม่มีโปรเซสค้างเหลือ
async fn run_command_with_timeout<F>(
    make_command: F,
    stdout_path: &Path,
    timeout: Duration,
) -> Result<std::process::Output, AppError>
where
    F: FnOnce(std::fs::File) -> tokio::process::Command,
{
    let no_text = || AppError::FetchError(NO_PDF_TEXT_MESSAGE.to_string());
    let stdout_file = std::fs::File::create(stdout_path).map_err(|_| no_text())?;
    let mut command = make_command(stdout_file);
    command.kill_on_drop(true);
    let mut child = command.spawn().map_err(|_| no_text())?;
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let stdout = std::fs::read(stdout_path).unwrap_or_default();
            Ok(std::process::Output {
                status,
                stdout,
                stderr: Vec::new(),
            })
        }
        Ok(Err(_)) => Err(no_text()),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(no_text())
        }
    }
}

/// รันเครื่องมือ OCR ตัวเดียวด้วย `tokio::process` + timeout ตามที่กำหนด
async fn run_ocr_command(
    program: &Path,
    args: &[String],
    stdout_path: &Path,
    timeout: Duration,
) -> Result<std::process::Output, AppError> {
    let program = program.to_path_buf();
    let args: Vec<String> = args.to_vec();
    run_command_with_timeout(
        move |stdout_file| {
            let mut command = tokio::process::Command::new(&program);
            command
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .stdout(std::process::Stdio::from(stdout_file));
            command
        },
        stdout_path,
        timeout,
    )
    .await
}

/// OCR PDF จาก bytes โดยสร้างโฟลเดอร์ temp ชั่วคราวใหม่และลบเสมอเมื่อเสร็จ
async fn ocr_pdf_text_async(
    bytes: &[u8],
    tools: &OcrTools,
    timeout: Duration,
) -> Result<String, AppError> {
    let counter = OCR_TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let work_dir = std::env::temp_dir().join(format!(
        "rush-search-ocr-{}-{nanos}-{counter}",
        std::process::id()
    ));
    ocr_pdf_text_in_dir_async(bytes, tools, &work_dir, timeout).await
}

/// OCR PDF ในโฟลเดอร์ `work_dir` ที่กำหนด โดยลบโฟลเดอร์ทิ้งเสมอทุก path
/// (สำเร็จหรือล้มเหลว) และแปลงทุกความล้มเหลวเป็น error เดิมของ PDF ว่างข้อความ
async fn ocr_pdf_text_in_dir_async(
    bytes: &[u8],
    tools: &OcrTools,
    work_dir: &Path,
    timeout: Duration,
) -> Result<String, AppError> {
    let result = ocr_pdf_text_in_dir_inner(bytes, tools, work_dir, timeout).await;
    let _ = std::fs::remove_dir_all(work_dir);
    result
}

async fn ocr_pdf_text_in_dir_inner(
    bytes: &[u8],
    tools: &OcrTools,
    work_dir: &Path,
    timeout: Duration,
) -> Result<String, AppError> {
    let no_text = || AppError::FetchError(NO_PDF_TEXT_MESSAGE.to_string());
    std::fs::create_dir_all(work_dir).map_err(|_| no_text())?;
    let pdf_path = work_dir.join("input.pdf");
    std::fs::write(&pdf_path, bytes).map_err(|_| no_text())?;
    let prefix = work_dir.join("page");

    let convert_stdout = work_dir.join("pdftoppm.stdout");
    let convert = run_ocr_command(
        &tools.pdftoppm,
        &build_pdftoppm_args(&pdf_path, &prefix),
        &convert_stdout,
        timeout,
    )
    .await?;
    if !convert.status.success() {
        return Err(no_text());
    }

    let mut images: Vec<PathBuf> = Vec::new();
    let entries = std::fs::read_dir(work_dir).map_err(|_| no_text())?;
    for entry in entries {
        let entry = entry.map_err(|_| no_text())?;
        let path = entry.path();
        let is_png = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("png"));
        if is_png {
            images.push(path);
        }
    }
    images.sort();
    if images.is_empty() {
        return Err(no_text());
    }

    let mut texts: Vec<String> = Vec::new();
    for (index, image) in images.iter().take(OCR_MAX_PAGES).enumerate() {
        let tesseract_stdout = work_dir.join(format!("tesseract-{index}.stdout"));
        let output = run_ocr_command(
            &tools.tesseract,
            &build_tesseract_args(image),
            &tesseract_stdout,
            timeout,
        )
        .await?;
        if !output.status.success() {
            return Err(no_text());
        }
        texts.push(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let text = texts.join("\n");
    if text.trim().is_empty() {
        return Err(no_text());
    }
    Ok(text)
}

/// ดึงข้อความจาก DOCX (`zip` + `word/document.xml` ผ่าน `quick-xml`)
pub fn extract_docx_text(bytes: &[u8]) -> Result<String, AppError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| AppError::FetchError(format!("docx zip open failed: {e}")))?;
    let doc = archive
        .by_name("word/document.xml")
        .map_err(|_| AppError::FetchError("docx missing word/document.xml".to_string()))?;
    // อ่านจำกัดขนาดกัน zip bomb
    let mut xml = Vec::new();
    use std::io::Read;
    let limit = MAX_DOCX_XML_READ.min(doc.size() as usize + 1);
    doc.take(limit as u64)
        .read_to_end(&mut xml)
        .map_err(AppError::IoError)?;

    let mut reader = Reader::from_reader(&xml[..]);
    let mut buf = Vec::new();
    let mut out = String::new();
    let mut in_text = false;

    loop {
        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(e) => return Err(AppError::FetchError(format!("docx xml parse failed: {e}"))),
        };
        match event {
            Event::Start(e) if e.name().as_ref() == b"w:t" => {
                in_text = true;
            }
            Event::End(e) if e.name().as_ref() == b"w:t" => {
                in_text = false;
            }
            Event::Text(e) if in_text => {
                if let Ok(text) = e.decode() {
                    out.push_str(&text);
                    out.push(' ');
                }
            }
            Event::Start(e) if e.name().as_ref() == b"w:p" => {
                out.push('\n');
            }
            Event::Start(e) if e.name().as_ref() == b"w:tab" => {
                out.push('\t');
            }
            Event::Start(e) if e.name().as_ref() == b"w:br" || e.name().as_ref() == b"w:cr" => {
                out.push('\n');
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }

    let text = collapse_newlines(&out);
    if text.is_empty() {
        return Err(AppError::FetchError(
            "no extractable text in DOCX".to_string(),
        ));
    }
    Ok(text)
}

fn finish_read_doc(
    source: &str,
    kind: DocKind,
    text: String,
    config: &AppConfig,
    options: &ReadDocOptions,
) -> ReadDocResult {
    let max_chars = options.max_chars.unwrap_or(config.safety.max_content_chars);
    let (text, truncated) = truncate_chars(&text, max_chars);
    let chars = text.chars().count();
    ReadDocResult {
        source: source.to_string(),
        kind: kind.to_string(),
        title: None,
        tokens: estimate_tokens(&text),
        text,
        chars,
        truncated,
    }
}

/// อ่านเอกสารจาก bytes (สำหรับทดสอบโดยไม่ต้องมี HTTP)
pub fn read_doc_bytes(
    source: &str,
    kind: DocKind,
    bytes: &[u8],
    config: &AppConfig,
    options: &ReadDocOptions,
) -> Result<ReadDocResult, AppError> {
    let text = match kind {
        DocKind::Pdf => extract_pdf_text(bytes)?,
        DocKind::Docx => extract_docx_text(bytes)?,
    };

    Ok(finish_read_doc(source, kind, text, config, options))
}

/// อ่านเอกสารจาก bytes แบบ async: งาน parse แบบ synchronous (PDF ผ่าน lopdf,
/// DOCX ผ่าน zip/XML) รันใน `spawn_blocking` และ PDF ที่ไม่มี text layer ใช้
/// OCR ภายนอกพร้อม timeout — ไม่ยึดเธรด async runtime
pub async fn read_doc_bytes_async(
    source: &str,
    kind: DocKind,
    bytes: &[u8],
    config: &AppConfig,
    options: &ReadDocOptions,
) -> Result<ReadDocResult, AppError> {
    let text = match kind {
        DocKind::Pdf => {
            extract_pdf_text_async(
                bytes,
                Duration::from_secs(config.safety.doc_ocr_timeout_seconds),
            )
            .await?
        }
        DocKind::Docx => {
            let owned = bytes.to_vec();
            let result = tokio::task::spawn_blocking(move || extract_docx_text(&owned))
                .await
                .map_err(|e| AppError::FetchError(format!("docx parse task failed: {e}")))?;
            result?
        }
    };

    Ok(finish_read_doc(source, kind, text, config, options))
}

fn read_local_doc_file(
    source: &str,
    sandbox: &Path,
    max_doc_bytes: u64,
) -> Result<Vec<u8>, AppError> {
    let path = PathBuf::from(source);
    let canonical_file = path
        .canonicalize()
        .map_err(|_| AppError::FetchError(format!("cannot read local file: {}", source)))?;
    let canonical_sandbox = sandbox.canonicalize().map_err(AppError::IoError)?;
    if !canonical_file.starts_with(&canonical_sandbox) {
        return Err(AppError::FetchError(format!(
            "file outside sandbox: {}",
            source
        )));
    }
    let metadata = std::fs::metadata(&path)?;
    if metadata.len() > max_doc_bytes {
        return Err(AppError::FetchError(format!(
            "file too large: {} bytes > {}",
            metadata.len(),
            max_doc_bytes
        )));
    }
    Ok(std::fs::read(&path)?)
}

/// อ่านเอกสารจาก URL (ผ่าน SSRF guard) หรือ path ใน sandbox
pub async fn read_doc(
    http: &HttpFetcher,
    config: &AppConfig,
    source: &str,
    options: &ReadDocOptions,
) -> Result<ReadDocResult, AppError> {
    let bytes = if source.starts_with("http://") || source.starts_with("https://") {
        is_safe_url(source, config)?;
        let (b, _content_type) = http
            .fetch_bytes_with_type(source, config.safety.max_doc_bytes as usize)
            .await?;
        b
    } else {
        let sandbox = config.safety.doc_sandbox_dir.clone().ok_or_else(|| {
            AppError::ConfigError(
                "local document reading is disabled; set RUSH_SEARCH_DOC_SANDBOX_DIR".to_string(),
            )
        })?;
        let source_owned = source.to_string();
        let max_doc_bytes = config.safety.max_doc_bytes;
        let result = tokio::task::spawn_blocking(move || {
            read_local_doc_file(&source_owned, &sandbox, max_doc_bytes)
        })
        .await
        .map_err(|e| AppError::FetchError(format!("local file read task failed: {e}")))?;
        result?
    };

    let kind = detect_kind(&bytes)
        .ok_or_else(|| AppError::FetchError("not a PDF or DOCX document".to_string()))?;
    read_doc_bytes_async(source, kind, &bytes, config, options).await
}

/// จัดรูปแบบผลลัพธ์เป็น JSON หรือ Markdown
pub fn format_read_doc(result: &ReadDocResult, format: OutputFormat) -> String {
    match format {
        OutputFormat::Json => serde_json::to_string_pretty(result)
            .unwrap_or_else(|_| "{\"error\":\"serialization failed\"}".to_string()),
        OutputFormat::Markdown => {
            let mut s = String::new();
            s.push_str(&format!("# {}\n", result.source));
            if let Some(t) = &result.title {
                s.push_str(&format!("**{}**\n", t));
            }
            s.push_str(&format!(
                "ประเภท: {}\nขนาด: {} ตัวอักษร (ประมาณ {} โทเค็น)\n",
                result.kind, result.chars, result.tokens
            ));
            if result.truncated {
                s.push_str("\n*ถูกตัดให้เหลือไม่เกินตัวอักษรตามที่กำหนด*\n\n");
            }
            s.push_str(&result.text);
            s
        }
    }
}

/// ใช้สำหรับ decode content stream ของ PDF (เวอร์ชัน 0.42 ไม่มี Content::decode สาธารณะ)
mod content_decode {
    use super::*;

    /// ตัวอักษรที่เป็นส่วนหนึ่งของชื่อโอเปอเรเตอร์ PDF: ตัวอักษรภาษาอังกฤษ
    /// บวกสัญลักษณ์เฉพาะของโอเปอเรเตอร์แสดงข้อความ/ตัดเส้นแบบมีรูปดาว
    /// (`'`, `"`, `*` เช่น `T*`, `f*`, `W*`, `B*`)
    fn is_operator_char(ch: u8) -> bool {
        ch.is_ascii_alphabetic() || ch == b'\'' || ch == b'"' || ch == b'*'
    }

    /// แปลง content stream bytes เป็น `Vec<Operation>` แบบกัน panic
    ///
    /// การรับประกันการยุติของลูป: ลูปนี้เป็นลูปเดียวและแต่ละรอบต้องขยับ `i`
    /// อย่างน้อย 1 ไบต์เสมอ ตรวจทุก branch ดังนี้
    /// - whitespace: ขยับข้ามช่องว่างต่อเนื่องตั้งแต่ 1 ตัว (ตัวปัจจุบันเป็นช่องว่าง)
    /// - comment (`%`): ขยับข้าม `%` ไปจนถึงขึ้นบรรทัดใหม่หรือหมดข้อมูล
    /// - โอเปอเรเตอร์ (ตัวอักษร/`'`/`"`/`*`): ขยับข้ามลำดับตัวอักษรโอเปอเรเตอร์
    ///   ตั้งแต่ 1 ตัว แล้วออก operation
    /// - อ็อบเจกต์ PDF (`(`, `<`, `/`, `[`, ตัวเลข): `parse_pdf_object` คืน
    ///   `next_i > i` เสมอเมื่อสำเร็จ — ถ้าไม่สำเร็จ (รูปแบบไม่รู้จัก/ไม่สมบูรณ์)
    ///   ข้าม 1 ไบต์แล้ววนต่อแทนการหยุดอยู่กับที่
    /// - อื่น ๆ (ตัวคั่น/สัญลักษณ์ไม่รู้จัก เช่น `>`, `]`, `{`): ข้าม 1 ไบต์
    ///   ตัวเลข `i` จึงเพิ่มอย่างน้อย 1 ทุกรอบและมีเพดาน `bytes_len` — ลูปจบเสมอ
    pub(crate) fn decode_content(bytes: &[u8]) -> Vec<Operation> {
        let s = match std::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let bytes = s.as_bytes();
        let bytes_len = bytes.len();
        let mut ops: Vec<Operation> = Vec::new();
        let mut operands: Vec<Object> = Vec::new();
        let mut i = 0;
        while i < bytes_len {
            let start = i;
            let ch = bytes[i];
            if ch.is_ascii_whitespace() {
                while i < bytes_len && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
            } else if ch == b'%' {
                while i < bytes_len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            } else if is_operator_char(ch) {
                let op_start = i;
                while i < bytes_len && is_operator_char(bytes[i]) {
                    i += 1;
                }
                ops.push(Operation::new(
                    &s[op_start..i],
                    std::mem::take(&mut operands),
                ));
            } else if matches!(
                ch,
                b'(' | b'<' | b'/' | b'[' | b'+' | b'-' | b'.' | b'0'..=b'9'
            ) {
                if let Some((obj, next_i)) = parse_pdf_object(s, i) {
                    operands.push(obj);
                    i = next_i;
                } else {
                    i += 1;
                }
            } else {
                i += 1;
            }
            debug_assert!(i > start);
            if i == start {
                i += 1;
            }
        }
        ops
    }

    fn parse_pdf_object(s: &str, i: usize) -> Option<(Object, usize)> {
        let bytes = s.as_bytes();
        let ch = bytes[i];
        match ch {
            b'(' => {
                let mut depth = 1usize;
                let mut j = i + 1;
                while j < bytes.len() && depth > 0 {
                    match bytes[j] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        b'\\' => j += 1,
                        _ => {}
                    }
                    j += 1;
                }
                if depth == 0 {
                    let inner = &s[i + 1..j - 1];
                    return Some((
                        Object::String(inner.as_bytes().to_vec(), StringFormat::Literal),
                        j,
                    ));
                }
                None
            }
            b'<' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'<' {
                    let mut depth = 2i32;
                    let mut j = i + 2;
                    while j < bytes.len() && depth > 0 {
                        match bytes[j] {
                            b'<' => depth += 1,
                            b'>' => depth -= 1,
                            _ => {}
                        }
                        j += 1;
                    }
                    if depth == 0 {
                        return Some((Object::Dictionary(lopdf::Dictionary::new()), j));
                    }
                    None
                } else {
                    let mut j = i + 1;
                    while j < bytes.len() && bytes[j] != b'>' {
                        j += 1;
                    }
                    if j < bytes.len() {
                        let hex = &s[i + 1..j];
                        let mut raw = Vec::new();
                        let mut ok = true;
                        for pair in hex.as_bytes().chunks(2) {
                            if pair.len() == 2 {
                                let hi = pair[0];
                                let lo = pair[1];
                                let val = (hex_val(hi) << 4) | hex_val(lo);
                                raw.push(val);
                            } else {
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            return Some((Object::String(raw, StringFormat::Hexadecimal), j + 1));
                        }
                    }
                    None
                }
            }
            b'/' => {
                let mut j = i + 1;
                while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'#') {
                    j += 1;
                }
                if j > i + 1 {
                    return Some((Object::Name(s.as_bytes()[i + 1..j].to_vec()), j));
                }
                None
            }
            b'[' => {
                let mut depth = 1i32;
                let mut j = i + 1;
                let mut items: Vec<Object> = Vec::new();
                while j < bytes.len() && depth > 0 {
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j >= bytes.len() {
                        break;
                    }
                    if bytes[j] == b']' {
                        depth -= 1;
                        j += 1;
                        break;
                    }
                    if bytes[j] == b'[' {
                        depth += 1;
                        j += 1;
                        continue;
                    }
                    if let Some((obj, next_i)) = parse_pdf_object(s, j) {
                        items.push(obj);
                        j = next_i;
                    } else {
                        break;
                    }
                }
                if depth == 0 {
                    return Some((Object::Array(items), j));
                }
                None
            }
            b'+' | b'-' | b'0'..=b'9' | b'.' => {
                let mut j = i;
                while j < bytes.len()
                    && (bytes[j] == b'+'
                        || bytes[j] == b'-'
                        || bytes[j] == b'.'
                        || bytes[j].is_ascii_digit())
                {
                    j += 1;
                }
                let num_str = &s[i..j];
                if let Ok(n) = num_str.parse::<i64>() {
                    return Some((Object::Integer(n), j));
                }
                if let Ok(r) = num_str.parse::<f32>() {
                    return Some((Object::Real(r), j));
                }
                None
            }
            _ => None,
        }
    }

    fn hex_val(b: u8) -> u8 {
        match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_find_ocr_tools_in_path_requires_both_tools() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let dir = temp.path();
        let path_value = dir.to_string_lossy().into_owned();

        // ไม่มีเครื่องมือเลย -> None
        assert!(find_ocr_tools_in_path(&path_value).is_none());
        assert!(find_in_path("tesseract", &path_value).is_none());

        // มีตัวเดียว -> ยัง None
        std::fs::write(dir.join("tesseract"), b"fake").expect("write fake tesseract");
        assert!(find_ocr_tools_in_path(&path_value).is_none());
        assert!(find_in_path("tesseract", &path_value).is_some());

        // มีครบทั้งคู่ (ไฟล์เปล่า ไม่ต้องรันจริง) -> Some ชี้ไฟล์ถูกต้อง
        std::fs::write(dir.join("pdftoppm"), b"fake").expect("write fake pdftoppm");
        let tools = find_ocr_tools_in_path(&path_value).expect("both tools found");
        assert_eq!(tools.pdftoppm, dir.join("pdftoppm"));
        assert_eq!(tools.tesseract, dir.join("tesseract"));
    }

    #[test]
    fn test_build_ocr_command_args() {
        let pdf = Path::new("work/input.pdf");
        let prefix = Path::new("work/page");
        let args = build_pdftoppm_args(pdf, prefix);
        assert!(args.iter().any(|arg| arg == "-png"));
        assert_eq!(args[args.len() - 4], "-l");
        assert_eq!(args[args.len() - 3], "3");
        assert!(args.iter().any(|arg| arg.contains("input.pdf")));
        assert!(args.iter().any(|arg| arg.ends_with("page")));

        let tesseract_args = build_tesseract_args(Path::new("work/page-1.png"));
        assert_eq!(tesseract_args.len(), 2);
        assert!(tesseract_args[0].contains("page-1.png"));
        assert_eq!(tesseract_args[1], "stdout");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_ocr_pdf_text_in_dir_cleans_up_after_failure() {
        // ชี้เครื่องมือไปที่ path ที่ไม่มีจริง: spawn ต้องล้มแบบปลอดภัย
        // และโฟลเดอร์ทำงานต้องถูกลบเสมอแม้ล้มเหลว
        let temp = tempfile::TempDir::new().expect("temp dir");
        let work_dir = temp.path().join("ocr-work");
        let tools = OcrTools {
            pdftoppm: temp.path().join("no-such-pdftoppm"),
            tesseract: temp.path().join("no-such-tesseract"),
        };
        let result =
            ocr_pdf_text_in_dir_async(b"%PDF-1.4 fake", &tools, &work_dir, Duration::from_secs(5))
                .await;
        match result {
            Err(AppError::FetchError(message)) => {
                assert_eq!(message, "no extractable text in PDF");
            }
            other => panic!("expected original no-text error, got {other:?}"),
        }
        assert!(!work_dir.exists(), "OCR temp dir must always be removed");
    }

    #[test]
    fn test_decode_content_star_and_quote_operators() {
        let content = b"BT /F1 24 Tf 100 700 Td T* (Hello) Tj T* (World) Tj \
            (Said) ' 1 2 (Quoted) \" 0 0 10 10 re W* n f* ET";
        let ops = decode_content(content);
        let operators: Vec<&str> = ops.iter().map(|op| op.operator.as_str()).collect();
        for expected in ["T*", "'", "\"", "W*", "f*", "Tj"] {
            assert!(
                operators.contains(&expected),
                "missing operator {expected:?} in {operators:?}"
            );
        }
        let shown_texts: Vec<String> = ops
            .iter()
            .filter(|op| matches!(op.operator.as_str(), "Tj" | "'" | "\""))
            .flat_map(|op| {
                op.operands.iter().filter_map(|operand| match operand {
                    Object::String(s, _) => Some(String::from_utf8_lossy(s).into_owned()),
                    _ => None,
                })
            })
            .collect();
        assert_eq!(shown_texts, ["Hello", "World", "Said", "Quoted"]);
    }

    #[test]
    fn test_decode_content_terminates_on_pathological_inputs() {
        let cases: &[&[u8]] = &[
            b"T*",
            b"f*",
            b"W*",
            b"'",
            b"\"",
            b"T*'*\"f*W*",
            b"((((",
            b"<<< abc",
            b"[/",
            b"%%%% comment tail",
            b"(unclosed string",
            b"<deadbeef-no-end",
            b"+-.",
            b"] } > ) * ' \"",
        ];
        for case in cases {
            let _ = decode_content(case);
        }
    }

    #[test]
    fn test_decode_content_terminates_on_seeded_random_inputs() {
        struct Rng(u64);
        impl Rng {
            fn next_u64(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x.wrapping_mul(0x2545_F491_4F6C_DD1D)
            }
        }

        const ALPHABET: &[u8] = b"BTETj()<>[]/%*'\"Wf\n\r 0123456789.+-aZz";
        let mut rng = Rng(0x853c_49e6_748f_ea9b);
        for _ in 0..600 {
            let len = (rng.next_u64() % 96) as usize;
            let mut input = Vec::with_capacity(len);
            for _ in 0..len {
                if rng.next_u64() % 8 == 0 {
                    input.push((rng.next_u64() % 256) as u8);
                } else {
                    let index = (rng.next_u64() as usize) % ALPHABET.len();
                    input.push(ALPHABET[index]);
                }
            }
            let _ = decode_content(&input);
        }
    }

    fn build_pdf_with_content(content: &str) -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, object));
        }
        let xref_pos = pdf.len();
        pdf.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
        pdf.push_str("0000000000 65535 f \n");
        for offset in &offsets {
            pdf.push_str(&format!("{offset:010} 00000 n \n"));
        }
        pdf.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref_pos
        ));
        pdf.into_bytes()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_read_doc_pdf_with_star_operators_from_loopback() {
        use std::io::{Read, Write};
        let content = "W* n f* BT /F1 24 Tf 100 700 Td T* (Hello) Tj T* (World) Tj \
            (Said) ' 1 2 (Quoted) \" ET";
        let pdf_bytes = build_pdf_with_content(content);
        let pdf_bytes_static: &'static [u8] = Box::leak(pdf_bytes.clone().into_boxed_slice());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("loopback addr");
        std::thread::spawn(move || {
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

        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = true;
        let fetcher = HttpFetcher::from_config(&config).expect("fetcher builds");
        let url = format!("http://{addr}/doc.pdf");
        let result = read_doc(&fetcher, &config, &url, &ReadDocOptions::default())
            .await
            .expect("pdf with T*/quote operators should decode");
        assert_eq!(result.text, "Hello World Said Quoted");
    }

    #[test]
    fn fake_sleeper_child_entry() {
        if std::env::var_os("RUSH_SEARCH_TEST_FAKE_SLEEPER").is_some() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_run_command_with_timeout_kills_sleeper() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let stdout_path = temp.path().join("sleeper.stdout");
        let exe = std::env::current_exe().expect("current exe");
        let started = std::time::Instant::now();
        let result = run_command_with_timeout(
            move |stdout_file| {
                let mut command = tokio::process::Command::new(&exe);
                command
                    .arg("fake_sleeper_child_entry")
                    .arg("--nocapture")
                    .env("RUSH_SEARCH_TEST_FAKE_SLEEPER", "1")
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .stdout(std::process::Stdio::from(stdout_file));
                command
            },
            &stdout_path,
            Duration::from_millis(300),
        )
        .await;
        let elapsed = started.elapsed();
        match result {
            Err(AppError::FetchError(message)) => {
                assert_eq!(message, "no extractable text in PDF");
            }
            other => panic!("expected timeout no-text error, got {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(10),
            "timeout should return well before the 30s sleeper ends, took {elapsed:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_run_command_with_timeout_returns_fast_command_output() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let stdout_path = temp.path().join("fast.stdout");
        let exe = std::env::current_exe().expect("current exe");
        let output = run_command_with_timeout(
            move |stdout_file| {
                let mut command = tokio::process::Command::new(&exe);
                command
                    .arg("fake_sleeper_child_entry")
                    .arg("--nocapture")
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .stdout(std::process::Stdio::from(stdout_file));
                command
            },
            &stdout_path,
            Duration::from_secs(10),
        )
        .await
        .expect("fast child should succeed");
        assert!(output.status.success());
    }

    #[test]
    fn test_find_ocr_tools_in_empty_path_is_none() {
        assert!(find_ocr_tools_in_path("").is_none());
    }
}
