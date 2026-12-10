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
use std::path::PathBuf;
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

/// ดึงข้อความจาก PDF ด้วย lopdf (เวอร์ชัน 0.42: เดิน content stream เองเพราะไม่มี extract_text)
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
                            let text = object_to_string(operand);
                            if !text.is_empty() {
                                texts.push(text);
                                texts.push(" ".to_string());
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

    let max_chars = options.max_chars.unwrap_or(config.safety.max_content_chars);
    let (text, truncated) = truncate_chars(&text, max_chars);

    let kind_name = kind.to_string();
    let chars = text.chars().count();
    Ok(ReadDocResult {
        source: source.to_string(),
        kind: kind_name,
        title: None, // best-effort จาก metadata (รองรับครั้งถัดไป)
        text: text.clone(),
        chars,
        tokens: estimate_tokens(&text),
        truncated,
    })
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
        let sandbox = config.safety.doc_sandbox_dir.as_ref().ok_or_else(|| {
            AppError::ConfigError(
                "local document reading is disabled; set RUSH_SEARCH_DOC_SANDBOX_DIR".to_string(),
            )
        })?;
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
        if metadata.len() > config.safety.max_doc_bytes {
            return Err(AppError::FetchError(format!(
                "file too large: {} bytes > {}",
                metadata.len(),
                config.safety.max_doc_bytes
            )));
        }
        std::fs::read(&path)?
    };

    let kind = detect_kind(&bytes)
        .ok_or_else(|| AppError::FetchError("not a PDF or DOCX document".to_string()))?;
    read_doc_bytes(source, kind, &bytes, config, options)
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

    /// แปลง content stream bytes เป็น `Vec<Operation>` แบบกัน panic
    pub(crate) fn decode_content(bytes: &[u8]) -> Vec<Operation> {
        let s = match std::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let mut ops: Vec<Operation> = Vec::new();
        let mut i = 0;
        let bytes_len = s.len();
        while i < bytes_len {
            while i < bytes_len && s.as_bytes()[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes_len {
                break;
            }
            let mut operands: Vec<Object> = Vec::new();
            loop {
                while i < bytes_len && s.as_bytes()[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= bytes_len {
                    break;
                }
                let ch = s.as_bytes()[i];
                if ch.is_ascii_alphabetic() {
                    let op_len = if i + 1 < bytes_len && s.as_bytes()[i + 1].is_ascii_alphabetic() {
                        2
                    } else {
                        1
                    };
                    let operator = &s[i..i + op_len];
                    i += op_len;
                    ops.push(Operation::new(operator, operands));
                    break;
                }
                if let Some((obj, next_i)) = parse_pdf_object(s, i) {
                    operands.push(obj);
                    i = next_i;
                } else {
                    break;
                }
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
                while j < bytes.len() && (bytes[j] as char).is_ascii_alphanumeric()
                    || bytes[j] == b'#'
                {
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
