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
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat};
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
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

const MAX_CMAP_BYTES: usize = 1 << 20;
const MAX_CMAP_MAPPINGS: usize = 131_072;
const MAX_CMAP_RANGE_SPAN: u32 = 65_536;
const MAX_CMAP_CODESPACE_RANGES: usize = 4_096;
const UNMAPPED_CODEPOINT: u32 = u32::MAX;

const WIN_ANSI_TABLE: [u32; 256] = [
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0x0020,
    0x0021,
    0x0022,
    0x0023,
    0x0024,
    0x0025,
    0x0026,
    0x0027,
    0x0028,
    0x0029,
    0x002A,
    0x002B,
    0x002C,
    0x002D,
    0x002E,
    0x002F,
    0x0030,
    0x0031,
    0x0032,
    0x0033,
    0x0034,
    0x0035,
    0x0036,
    0x0037,
    0x0038,
    0x0039,
    0x003A,
    0x003B,
    0x003C,
    0x003D,
    0x003E,
    0x003F,
    0x0040,
    0x0041,
    0x0042,
    0x0043,
    0x0044,
    0x0045,
    0x0046,
    0x0047,
    0x0048,
    0x0049,
    0x004A,
    0x004B,
    0x004C,
    0x004D,
    0x004E,
    0x004F,
    0x0050,
    0x0051,
    0x0052,
    0x0053,
    0x0054,
    0x0055,
    0x0056,
    0x0057,
    0x0058,
    0x0059,
    0x005A,
    0x005B,
    0x005C,
    0x005D,
    0x005E,
    0x005F,
    0x0060,
    0x0061,
    0x0062,
    0x0063,
    0x0064,
    0x0065,
    0x0066,
    0x0067,
    0x0068,
    0x0069,
    0x006A,
    0x006B,
    0x006C,
    0x006D,
    0x006E,
    0x006F,
    0x0070,
    0x0071,
    0x0072,
    0x0073,
    0x0074,
    0x0075,
    0x0076,
    0x0077,
    0x0078,
    0x0079,
    0x007A,
    0x007B,
    0x007C,
    0x007D,
    0x007E,
    0xFFFF_FFFF,
    0x20AC,
    0xFFFF_FFFF,
    0x201A,
    0x0192,
    0x201E,
    0x2026,
    0x2020,
    0x2021,
    0x02C6,
    0x2030,
    0x0160,
    0x2039,
    0x0152,
    0xFFFF_FFFF,
    0x017D,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0x2018,
    0x2019,
    0x201C,
    0x201D,
    0x2022,
    0x2013,
    0x2014,
    0x02DC,
    0x2122,
    0x0161,
    0x203A,
    0x0153,
    0xFFFF_FFFF,
    0x017E,
    0x0178,
    0x0020,
    0x00A1,
    0x00A2,
    0x00A3,
    0x00A4,
    0x00A5,
    0x00A6,
    0x00A7,
    0x00A8,
    0x00A9,
    0x00AA,
    0x00AB,
    0x00AC,
    0x002D,
    0x00AE,
    0x00AF,
    0x00B0,
    0x00B1,
    0x00B2,
    0x00B3,
    0x00B4,
    0x00B5,
    0x00B6,
    0x00B7,
    0x00B8,
    0x00B9,
    0x00BA,
    0x00BB,
    0x00BC,
    0x00BD,
    0x00BE,
    0x00BF,
    0x00C0,
    0x00C1,
    0x00C2,
    0x00C3,
    0x00C4,
    0x00C5,
    0x00C6,
    0x00C7,
    0x00C8,
    0x00C9,
    0x00CA,
    0x00CB,
    0x00CC,
    0x00CD,
    0x00CE,
    0x00CF,
    0x00D0,
    0x00D1,
    0x00D2,
    0x00D3,
    0x00D4,
    0x00D5,
    0x00D6,
    0x00D7,
    0x00D8,
    0x00D9,
    0x00DA,
    0x00DB,
    0x00DC,
    0x00DD,
    0x00DE,
    0x00DF,
    0x00E0,
    0x00E1,
    0x00E2,
    0x00E3,
    0x00E4,
    0x00E5,
    0x00E6,
    0x00E7,
    0x00E8,
    0x00E9,
    0x00EA,
    0x00EB,
    0x00EC,
    0x00ED,
    0x00EE,
    0x00EF,
    0x00F0,
    0x00F1,
    0x00F2,
    0x00F3,
    0x00F4,
    0x00F5,
    0x00F6,
    0x00F7,
    0x00F8,
    0x00F9,
    0x00FA,
    0x00FB,
    0x00FC,
    0x00FD,
    0x00FE,
    0x00FF,
];

const MAC_ROMAN_TABLE: [u32; 256] = [
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0x0020,
    0x0021,
    0x0022,
    0x0023,
    0x0024,
    0x0025,
    0x0026,
    0x0027,
    0x0028,
    0x0029,
    0x002A,
    0x002B,
    0x002C,
    0x002D,
    0x002E,
    0x002F,
    0x0030,
    0x0031,
    0x0032,
    0x0033,
    0x0034,
    0x0035,
    0x0036,
    0x0037,
    0x0038,
    0x0039,
    0x003A,
    0x003B,
    0x003C,
    0x003D,
    0x003E,
    0x003F,
    0x0040,
    0x0041,
    0x0042,
    0x0043,
    0x0044,
    0x0045,
    0x0046,
    0x0047,
    0x0048,
    0x0049,
    0x004A,
    0x004B,
    0x004C,
    0x004D,
    0x004E,
    0x004F,
    0x0050,
    0x0051,
    0x0052,
    0x0053,
    0x0054,
    0x0055,
    0x0056,
    0x0057,
    0x0058,
    0x0059,
    0x005A,
    0x005B,
    0x005C,
    0x005D,
    0x005E,
    0x005F,
    0x0060,
    0x0061,
    0x0062,
    0x0063,
    0x0064,
    0x0065,
    0x0066,
    0x0067,
    0x0068,
    0x0069,
    0x006A,
    0x006B,
    0x006C,
    0x006D,
    0x006E,
    0x006F,
    0x0070,
    0x0071,
    0x0072,
    0x0073,
    0x0074,
    0x0075,
    0x0076,
    0x0077,
    0x0078,
    0x0079,
    0x007A,
    0x007B,
    0x007C,
    0x007D,
    0x007E,
    0xFFFF_FFFF,
    0x00C4,
    0x00C5,
    0x00C7,
    0x00C9,
    0x00D1,
    0x00D6,
    0x00DC,
    0x00E1,
    0x00E0,
    0x00E2,
    0x00E4,
    0x00E3,
    0x00E5,
    0x00E7,
    0x00E9,
    0x00E8,
    0x00EA,
    0x00EB,
    0x00ED,
    0x00EC,
    0x00EE,
    0x00EF,
    0x00F1,
    0x00F3,
    0x00F2,
    0x00F4,
    0x00F6,
    0x00F5,
    0x00FA,
    0x00F9,
    0x00FB,
    0x00FC,
    0x2020,
    0x00B0,
    0x00A2,
    0x00A3,
    0x00A7,
    0x2022,
    0x00B6,
    0x00DF,
    0x00AE,
    0x00A9,
    0x2122,
    0x00B4,
    0x00A8,
    0x2260,
    0x00C6,
    0x00D8,
    0x221E,
    0x00B1,
    0x2264,
    0x2265,
    0x00A5,
    0x00B5,
    0x2202,
    0x2211,
    0x220F,
    0x03C0,
    0x222B,
    0x00AA,
    0x00BA,
    0x2126,
    0x00E6,
    0x00F8,
    0x00BF,
    0x00A1,
    0x00AC,
    0x221A,
    0x0192,
    0x2248,
    0x2206,
    0x00AB,
    0x00BB,
    0x2026,
    0x0020,
    0x00C0,
    0x00C3,
    0x00D5,
    0x0152,
    0x0153,
    0x2013,
    0x2014,
    0x201C,
    0x201D,
    0x2018,
    0x2019,
    0x00F7,
    0x25CA,
    0x00FF,
    0x0178,
    0x2044,
    0x00A4,
    0x2039,
    0x203A,
    0xFB01,
    0xFB02,
    0x2021,
    0x00B7,
    0x201A,
    0x201E,
    0x2030,
    0x00C2,
    0x00CA,
    0x00C1,
    0x00CB,
    0x00C8,
    0x00CD,
    0x00CE,
    0x00CF,
    0x00CC,
    0x00D3,
    0x00D4,
    0xF8FF,
    0x00D2,
    0x00DA,
    0x00DB,
    0x00D9,
    0x0131,
    0x02C6,
    0x02DC,
    0x00AF,
    0x02D8,
    0x02D9,
    0x02DA,
    0x00B8,
    0x02DD,
    0x02DB,
    0x02C7,
];

const STANDARD_TABLE: [u32; 256] = [
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0x0020,
    0x0021,
    0x0022,
    0x0023,
    0x0024,
    0x0025,
    0x0026,
    0x2019,
    0x0028,
    0x0029,
    0x002A,
    0x002B,
    0x002C,
    0x002D,
    0x002E,
    0x002F,
    0x0030,
    0x0031,
    0x0032,
    0x0033,
    0x0034,
    0x0035,
    0x0036,
    0x0037,
    0x0038,
    0x0039,
    0x003A,
    0x003B,
    0x003C,
    0x003D,
    0x003E,
    0x003F,
    0x0040,
    0x0041,
    0x0042,
    0x0043,
    0x0044,
    0x0045,
    0x0046,
    0x0047,
    0x0048,
    0x0049,
    0x004A,
    0x004B,
    0x004C,
    0x004D,
    0x004E,
    0x004F,
    0x0050,
    0x0051,
    0x0052,
    0x0053,
    0x0054,
    0x0055,
    0x0056,
    0x0057,
    0x0058,
    0x0059,
    0x005A,
    0x005B,
    0x005C,
    0x005D,
    0x005E,
    0x005F,
    0x2018,
    0x0061,
    0x0062,
    0x0063,
    0x0064,
    0x0065,
    0x0066,
    0x0067,
    0x0068,
    0x0069,
    0x006A,
    0x006B,
    0x006C,
    0x006D,
    0x006E,
    0x006F,
    0x0070,
    0x0071,
    0x0072,
    0x0073,
    0x0074,
    0x0075,
    0x0076,
    0x0077,
    0x0078,
    0x0079,
    0x007A,
    0x007B,
    0x007C,
    0x007D,
    0x007E,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0x00A1,
    0x00A2,
    0x00A3,
    0x2044,
    0x00A5,
    0x0192,
    0x00A7,
    0x00A4,
    0x0027,
    0x201C,
    0x00AB,
    0x2039,
    0x203A,
    0xFB01,
    0xFB02,
    0xFFFF_FFFF,
    0x2013,
    0x2020,
    0x2021,
    0x00B7,
    0xFFFF_FFFF,
    0x00B6,
    0x2022,
    0x201A,
    0x201E,
    0x201D,
    0x00BB,
    0x2026,
    0x2030,
    0xFFFF_FFFF,
    0x00BF,
    0xFFFF_FFFF,
    0x0060,
    0x00B4,
    0x02C6,
    0x02DC,
    0x00AF,
    0x02D8,
    0x02D9,
    0x00A8,
    0xFFFF_FFFF,
    0x02DA,
    0x00B8,
    0xFFFF_FFFF,
    0x02DD,
    0x02DB,
    0x02C7,
    0x2014,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0x00C6,
    0xFFFF_FFFF,
    0x00AA,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0x0141,
    0x00D8,
    0x0152,
    0x00BA,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0x00E6,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0x0131,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0x0142,
    0x00F8,
    0x0153,
    0x00DF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
    0xFFFF_FFFF,
];

fn push_printable(out: &mut String, ch: char) {
    if ch == '\t' || ch == '\n' || !ch.is_control() {
        out.push(ch);
    }
}

fn push_clean_str(out: &mut String, text: &str) {
    for ch in text.chars() {
        push_printable(out, ch);
    }
}

fn hex_nibble(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0,
    }
}

fn dst_code_units(bytes: &[u8]) -> Vec<u16> {
    if bytes.len() == 1 {
        return vec![u16::from(bytes[0])];
    }
    bytes
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect()
}

fn code_units_to_string(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied())
        .filter_map(Result::ok)
        .collect()
}

fn dst_bytes_to_string(bytes: &[u8]) -> String {
    code_units_to_string(&dst_code_units(bytes))
}

fn read_be_code(bytes: &[u8]) -> u32 {
    let mut code: u32 = 0;
    for &byte in bytes {
        code = (code << 8) | u32::from(byte);
    }
    code
}

fn unescape_pdf_literal(inner: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if inner[i] != b'\\' {
            out.push(inner[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= inner.len() {
            break;
        }
        match inner[i] {
            b'n' => {
                out.push(b'\n');
                i += 1;
            }
            b'r' => {
                out.push(b'\r');
                i += 1;
            }
            b't' => {
                out.push(b'\t');
                i += 1;
            }
            b'b' => {
                out.push(8);
                i += 1;
            }
            b'f' => {
                out.push(12);
                i += 1;
            }
            b'(' => {
                out.push(b'(');
                i += 1;
            }
            b')' => {
                out.push(b')');
                i += 1;
            }
            b'\\' => {
                out.push(b'\\');
                i += 1;
            }
            b'\n' => {
                i += 1;
            }
            b'\r' => {
                i += 1;
                if i < inner.len() && inner[i] == b'\n' {
                    i += 1;
                }
            }
            b'0'..=b'7' => {
                let mut value: u32 = 0;
                let mut digits = 0;
                while digits < 3 && i < inner.len() && (b'0'..=b'7').contains(&inner[i]) {
                    value = value * 8 + u32::from(inner[i] - b'0');
                    i += 1;
                    digits += 1;
                }
                out.push((value & 0xFF) as u8);
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    out
}

#[derive(Debug)]
enum CmapToken {
    Hex(Vec<u8>),
    Word(Vec<u8>),
    Name,
    OpenArray,
    CloseArray,
}

fn is_cmap_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn tokenize_cmap(bytes: &[u8]) -> Vec<CmapToken> {
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let byte = bytes[i];
        if byte.is_ascii_whitespace() {
            i += 1;
        } else if byte == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
        } else if byte == b'<' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'<' {
                i += 2;
            } else {
                let mut j = i + 1;
                let mut digits: Vec<u8> = Vec::new();
                let mut closed = false;
                let mut malformed = false;
                while j < bytes.len() {
                    let current = bytes[j];
                    if current == b'>' {
                        closed = true;
                        break;
                    }
                    if current.is_ascii_hexdigit() {
                        digits.push(current);
                    } else if !current.is_ascii_whitespace() {
                        malformed = true;
                        break;
                    }
                    j += 1;
                }
                if !malformed && (closed || !digits.is_empty()) {
                    if digits.len() % 2 == 1 {
                        digits.push(b'0');
                    }
                    let mut raw = Vec::with_capacity(digits.len() / 2);
                    let mut k = 0;
                    while k + 1 < digits.len() {
                        raw.push((hex_nibble(digits[k]) << 4) | hex_nibble(digits[k + 1]));
                        k += 2;
                    }
                    tokens.push(CmapToken::Hex(raw));
                }
                i = if closed { j + 1 } else { j.max(i + 1) };
            }
        } else if byte == b'>' {
            i += if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                2
            } else {
                1
            };
        } else if byte == b'[' {
            tokens.push(CmapToken::OpenArray);
            i += 1;
        } else if byte == b']' {
            tokens.push(CmapToken::CloseArray);
            i += 1;
        } else if byte == b'(' {
            let mut j = i + 1;
            let mut depth = 1i32;
            let mut close = None;
            while j < bytes.len() {
                match bytes[j] {
                    b'\\' => {
                        j += 2;
                        continue;
                    }
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(j);
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            if let Some(end) = close {
                tokens.push(CmapToken::Hex(unescape_pdf_literal(&bytes[i + 1..end])));
                i = end + 1;
            } else {
                i = bytes.len();
            }
        } else if byte == b'/' {
            let mut j = i + 1;
            while j < bytes.len() && !bytes[j].is_ascii_whitespace() && !is_cmap_delimiter(bytes[j])
            {
                j += 1;
            }
            tokens.push(CmapToken::Name);
            i = j.max(i + 1);
        } else {
            let mut j = i;
            while j < bytes.len() && !bytes[j].is_ascii_whitespace() && !is_cmap_delimiter(bytes[j])
            {
                j += 1;
            }
            if j == i {
                i += 1;
            } else {
                tokens.push(CmapToken::Word(bytes[i..j].to_vec()));
                i = j;
            }
        }
        debug_assert!(i > start);
        if i == start {
            i += 1;
        }
    }
    tokens
}

struct CmapData {
    map: HashMap<(u8, u32), String>,
    codespaces: Vec<(u8, u32, u32)>,
    default_len: u8,
}

impl CmapData {
    fn decode(&self, bytes: &[u8]) -> String {
        let mut out = String::new();
        let mut pos = 0;
        while pos < bytes.len() {
            let consumed = self.decode_at(bytes, pos, &mut out);
            pos += consumed.max(1);
        }
        out
    }

    fn decode_at(&self, bytes: &[u8], pos: usize, out: &mut String) -> usize {
        if !self.codespaces.is_empty() {
            let mut lens: Vec<u8> = Vec::new();
            for (len, _, _) in &self.codespaces {
                if !lens.contains(len) {
                    lens.push(*len);
                }
            }
            lens.sort_unstable_by(|a, b| b.cmp(a));
            for len in lens {
                let len = len as usize;
                if pos + len > bytes.len() {
                    continue;
                }
                let code = read_be_code(&bytes[pos..pos + len]);
                let in_range = self
                    .codespaces
                    .iter()
                    .any(|(l, lo, hi)| *l as usize == len && code >= *lo && code <= *hi);
                if in_range {
                    if let Some(text) = self.map.get(&(len as u8, code)) {
                        push_clean_str(out, text);
                    }
                    return len;
                }
            }
            return 1;
        }
        let len = self.default_len.clamp(1, 4) as usize;
        if pos + len > bytes.len() {
            return bytes.len() - pos;
        }
        let code = read_be_code(&bytes[pos..pos + len]);
        if let Some(text) = self.map.get(&(len as u8, code)) {
            push_clean_str(out, text);
        }
        len
    }
}

fn insert_mapping(map: &mut HashMap<(u8, u32), String>, src: &[u8], dst: String) {
    if src.is_empty() || src.len() > 4 || dst.is_empty() || map.len() >= MAX_CMAP_MAPPINGS {
        return;
    }
    map.insert((src.len() as u8, read_be_code(src)), dst);
}

fn insert_bfrange_scalar(
    map: &mut HashMap<(u8, u32), String>,
    lo: &[u8],
    hi: &[u8],
    dst_units: &[u16],
) {
    if lo.len() != hi.len() || lo.is_empty() || lo.len() > 4 || dst_units.is_empty() {
        return;
    }
    let lo_value = read_be_code(lo);
    let hi_value = read_be_code(hi);
    if hi_value < lo_value || hi_value - lo_value >= MAX_CMAP_RANGE_SPAN {
        return;
    }
    let span = hi_value - lo_value;
    let last_index = dst_units.len() - 1;
    for offset in 0..=span {
        if map.len() >= MAX_CMAP_MAPPINGS {
            return;
        }
        let mut units = dst_units.to_vec();
        units[last_index] = units[last_index].wrapping_add(offset as u16);
        let text = code_units_to_string(&units);
        if !text.is_empty() {
            map.insert((lo.len() as u8, lo_value + offset), text);
        }
    }
}

fn insert_bfrange_array(
    map: &mut HashMap<(u8, u32), String>,
    lo: &[u8],
    hi: &[u8],
    items: &[Vec<u8>],
) {
    if lo.len() != hi.len() || lo.is_empty() || lo.len() > 4 {
        return;
    }
    let lo_value = read_be_code(lo);
    let hi_value = read_be_code(hi);
    if hi_value < lo_value || hi_value - lo_value >= MAX_CMAP_RANGE_SPAN {
        return;
    }
    let span = hi_value - lo_value;
    for (index, item) in items.iter().enumerate() {
        if index as u32 > span || map.len() >= MAX_CMAP_MAPPINGS {
            return;
        }
        let text = dst_bytes_to_string(item);
        if !text.is_empty() {
            map.insert((lo.len() as u8, lo_value + index as u32), text);
        }
    }
}

fn parse_cmap(bytes: &[u8], default_len: u8) -> CmapData {
    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        None,
        CodeSpace,
        BfChar,
        BfRange,
    }
    let tokens = tokenize_cmap(bytes);
    let mut cmap = CmapData {
        map: HashMap::new(),
        codespaces: Vec::new(),
        default_len,
    };
    let mut mode = Mode::None;
    let mut pending: Option<Vec<u8>> = None;
    let mut pending_hi: Option<Vec<u8>> = None;
    let mut idx = 0;
    while idx < tokens.len() {
        match &tokens[idx] {
            CmapToken::Word(word) => {
                let is_marker = matches!(
                    word.as_slice(),
                    b"begincodespacerange"
                        | b"endcodespacerange"
                        | b"beginbfchar"
                        | b"endbfchar"
                        | b"beginbfrange"
                        | b"endbfrange"
                );
                if is_marker {
                    mode = match word.as_slice() {
                        b"begincodespacerange" => Mode::CodeSpace,
                        b"beginbfchar" => Mode::BfChar,
                        b"beginbfrange" => Mode::BfRange,
                        _ => Mode::None,
                    };
                    pending = None;
                    pending_hi = None;
                }
                idx += 1;
            }
            CmapToken::Name | CmapToken::CloseArray => {
                idx += 1;
            }
            CmapToken::OpenArray => {
                if mode == Mode::BfRange {
                    if let (Some(lo), Some(hi)) = (pending.take(), pending_hi.take()) {
                        let mut items: Vec<Vec<u8>> = Vec::new();
                        idx += 1;
                        while idx < tokens.len() {
                            match &tokens[idx] {
                                CmapToken::Hex(item) => {
                                    if items.len() < MAX_CMAP_RANGE_SPAN as usize {
                                        items.push(item.clone());
                                    }
                                    idx += 1;
                                }
                                CmapToken::CloseArray => {
                                    idx += 1;
                                    break;
                                }
                                _ => break,
                            }
                        }
                        insert_bfrange_array(&mut cmap.map, &lo, &hi, &items);
                        continue;
                    }
                }
                idx += 1;
            }
            CmapToken::Hex(raw) => {
                match mode {
                    Mode::None => {}
                    Mode::CodeSpace => {
                        if let Some(lo) = pending.take() {
                            if lo.len() == raw.len()
                                && (1..=4).contains(&raw.len())
                                && cmap.codespaces.len() < MAX_CMAP_CODESPACE_RANGES
                            {
                                let lo_value = read_be_code(&lo);
                                let hi_value = read_be_code(raw);
                                if lo_value <= hi_value {
                                    cmap.codespaces.push((raw.len() as u8, lo_value, hi_value));
                                }
                            }
                        } else {
                            pending = Some(raw.clone());
                        }
                    }
                    Mode::BfChar => {
                        if let Some(src) = pending.take() {
                            let dst = dst_bytes_to_string(raw);
                            insert_mapping(&mut cmap.map, &src, dst);
                        } else {
                            pending = Some(raw.clone());
                        }
                    }
                    Mode::BfRange => {
                        if pending.is_none() {
                            pending = Some(raw.clone());
                        } else if pending_hi.is_none() {
                            pending_hi = Some(raw.clone());
                        } else {
                            let dst = dst_code_units(raw);
                            if let (Some(lo), Some(hi)) = (pending.take(), pending_hi.take()) {
                                insert_bfrange_scalar(&mut cmap.map, &lo, &hi, &dst);
                            }
                        }
                    }
                }
                idx += 1;
            }
        }
    }
    cmap
}

fn basic_glyph_name(name: &[u8]) -> Option<char> {
    Some(match name {
        b"space" => ' ',
        b"exclam" => '!',
        b"quotedbl" => '"',
        b"numbersign" => '#',
        b"dollar" => '$',
        b"percent" => '%',
        b"ampersand" => '&',
        b"quotesingle" => '\'',
        b"parenleft" => '(',
        b"parenright" => ')',
        b"asterisk" => '*',
        b"plus" => '+',
        b"comma" => ',',
        b"hyphen" => '-',
        b"period" => '.',
        b"slash" => '/',
        b"zero" => '0',
        b"one" => '1',
        b"two" => '2',
        b"three" => '3',
        b"four" => '4',
        b"five" => '5',
        b"six" => '6',
        b"seven" => '7',
        b"eight" => '8',
        b"nine" => '9',
        b"colon" => ':',
        b"semicolon" => ';',
        b"less" => '<',
        b"equal" => '=',
        b"greater" => '>',
        b"question" => '?',
        b"at" => '@',
        b"bracketleft" => '[',
        b"backslash" => '\\',
        b"bracketright" => ']',
        b"asciicircum" => '^',
        b"underscore" => '_',
        b"grave" => '`',
        b"braceleft" => '{',
        b"bar" => '|',
        b"braceright" => '}',
        b"asciitilde" => '~',
        b"Euro" => '€',
        b"sterling" => '£',
        b"yen" => '¥',
        b"cent" => '¢',
        b"currency" => '¤',
        b"bullet" => '•',
        b"dagger" => '†',
        b"daggerdbl" => '‡',
        b"ellipsis" => '…',
        b"emdash" => '—',
        b"endash" => '–',
        b"guillemotleft" => '«',
        b"guillemotright" => '»',
        b"quotedblleft" => '“',
        b"quotedblright" => '”',
        b"quoteleft" => '‘',
        b"quoteright" => '’',
        b"quotesinglbase" => '‚',
        b"quotedblbase" => '„',
        b"trademark" => '™',
        b"copyright" => '©',
        b"registered" => '®',
        b"degree" => '°',
        b"plusminus" => '±',
        b"multiply" => '×',
        b"divide" => '÷',
        b"periodcentered" => '·',
        b"exclamdown" => '¡',
        b"questiondown" => '¿',
        b"brokenbar" => '¦',
        b"section" => '§',
        b"paragraph" => '¶',
        b"fi" => 'ﬁ',
        b"fl" => 'ﬂ',
        b"OE" => 'Œ',
        b"oe" => 'œ',
        b"AE" => 'Æ',
        b"ae" => 'æ',
        b"germandbls" => 'ß',
        b"Scaron" => 'Š',
        b"scaron" => 'š',
        b"Zcaron" => 'Ž',
        b"zcaron" => 'ž',
        b"Ydieresis" => 'Ÿ',
        b"florin" => 'ƒ',
        b"Lslash" => 'Ł',
        b"lslash" => 'ł',
        b"Oslash" => 'Ø',
        b"oslash" => 'ø',
        b"Eth" => 'Ð',
        b"eth" => 'ð',
        b"Thorn" => 'Þ',
        b"thorn" => 'þ',
        b"dotlessi" => 'ı',
        b"fraction" => '⁄',
        b"minus" => '−',
        b"guilsinglleft" => '‹',
        b"guilsinglright" => '›',
        b"perthousand" => '‰',
        b"circumflex" => 'ˆ',
        b"tilde" => '˜',
        b"macron" => '¯',
        b"breve" => '˘',
        b"caron" => 'ˇ',
        b"cedilla" => '¸',
        b"dieresis" => '¨',
        b"dotaccent" => '˙',
        b"hungarumlaut" => '˝',
        b"ogonek" => '˛',
        b"ring" => '˚',
        _ => return None,
    })
}

fn accented_glyph_name(name: &[u8]) -> Option<String> {
    if name.len() < 2 {
        return None;
    }
    let base = name[0] as char;
    if !base.is_ascii_alphabetic() {
        return None;
    }
    let combining = match &name[1..] {
        b"acute" => '\u{0301}',
        b"grave" => '\u{0300}',
        b"circumflex" => '\u{0302}',
        b"tilde" => '\u{0303}',
        b"dieresis" => '\u{0308}',
        b"ring" => '\u{030A}',
        b"cedilla" => '\u{0327}',
        b"caron" => '\u{030C}',
        b"breve" => '\u{0306}',
        b"macron" => '\u{0304}',
        b"dotaccent" => '\u{0307}',
        b"hungarumlaut" => '\u{030B}',
        b"ogonek" => '\u{0328}',
        _ => return None,
    };
    let mut text = String::with_capacity(8);
    text.push(base);
    text.push(combining);
    Some(text)
}

fn glyph_name_to_unicode(name: &[u8]) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    if name.len() == 1 {
        return Some((name[0] as char).to_string());
    }
    if let Some(hex) = name.strip_prefix(b"uni") {
        if hex.len() >= 4 && hex.len() % 4 == 0 && hex.iter().all(|byte| byte.is_ascii_hexdigit()) {
            let mut units: Vec<u16> = Vec::with_capacity(hex.len() / 4);
            let mut i = 0;
            while i + 4 <= hex.len() {
                let mut value: u16 = 0;
                for &byte in &hex[i..i + 4] {
                    value = (value << 4) | u16::from(hex_nibble(byte));
                }
                units.push(value);
                i += 4;
            }
            let text = code_units_to_string(&units);
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    if name[0] == b'u' {
        let hex = &name[1..];
        if (4..=6).contains(&hex.len()) && hex.iter().all(|byte| byte.is_ascii_hexdigit()) {
            let mut value: u32 = 0;
            for &byte in hex {
                value = (value << 4) | u32::from(hex_nibble(byte));
            }
            if let Some(ch) = char::from_u32(value) {
                return Some(ch.to_string());
            }
        }
    }
    if let Some(ch) = basic_glyph_name(name) {
        return Some(ch.to_string());
    }
    accented_glyph_name(name)
}

enum FontDecoder {
    Cmap(CmapData),
    IdentityType0,
    Simple {
        base: Option<&'static [u32; 256]>,
        differences: HashMap<u8, String>,
    },
    Unmappable,
}

fn deref_pdf_object<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    match doc.dereference(object) {
        Ok((_, resolved)) => Some(resolved),
        Err(_) => None,
    }
}

fn resolve_pdf_dictionary<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    deref_pdf_object(doc, object)?.as_dict().ok()
}

fn pdf_dict_name(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<Vec<u8>> {
    let object = dict.get(key).ok()?;
    let resolved = deref_pdf_object(doc, object)?;
    resolved.as_name().ok().map(|name| name.to_vec())
}

fn parse_differences(doc: &Document, items: &[Object]) -> HashMap<u8, String> {
    let mut differences = HashMap::new();
    let mut current: i64 = 0;
    for item in items {
        match deref_pdf_object(doc, item) {
            Some(Object::Integer(code)) => {
                current = *code;
            }
            Some(Object::Name(name)) => {
                if (0..=255).contains(&current) {
                    if let Some(text) = glyph_name_to_unicode(name) {
                        differences.insert(current as u8, text);
                    }
                }
                current += 1;
            }
            _ => {}
        }
    }
    differences
}

fn base_encoding_table(name: &[u8]) -> Option<&'static [u32; 256]> {
    match name {
        b"WinAnsiEncoding" => Some(&WIN_ANSI_TABLE),
        b"MacRomanEncoding" => Some(&MAC_ROMAN_TABLE),
        b"StandardEncoding" => Some(&STANDARD_TABLE),
        _ => None,
    }
}

fn font_decoder(doc: &Document, dict: &Dictionary) -> FontDecoder {
    let subtype = pdf_dict_name(doc, dict, b"Subtype");
    let is_type0 = subtype.as_deref() == Some(&b"Type0"[..]);
    if let Ok(object) = dict.get(b"ToUnicode") {
        if let Some(Object::Stream(stream)) = deref_pdf_object(doc, object) {
            let content = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            let limit = content.len().min(MAX_CMAP_BYTES);
            let cmap = parse_cmap(&content[..limit], if is_type0 { 2 } else { 1 });
            if !cmap.map.is_empty() || !cmap.codespaces.is_empty() {
                return FontDecoder::Cmap(cmap);
            }
        }
    }
    let mut encoding_name: Option<Vec<u8>> = None;
    let mut differences: HashMap<u8, String> = HashMap::new();
    if let Ok(object) = dict.get(b"Encoding") {
        match deref_pdf_object(doc, object) {
            Some(Object::Name(name)) => {
                encoding_name = Some(name.clone());
            }
            Some(Object::Dictionary(encoding_dict)) => {
                if let Some(base_name) = pdf_dict_name(doc, encoding_dict, b"BaseEncoding") {
                    encoding_name = Some(base_name);
                }
                if let Ok(differences_object) = encoding_dict.get(b"Differences") {
                    if let Some(Object::Array(items)) = deref_pdf_object(doc, differences_object) {
                        differences = parse_differences(doc, items);
                    }
                }
            }
            _ => {}
        }
    }
    if is_type0 {
        return match encoding_name.as_deref() {
            Some(b"Identity-H") | Some(b"Identity-V") => FontDecoder::IdentityType0,
            _ => FontDecoder::Unmappable,
        };
    }
    let base = encoding_name.as_deref().and_then(base_encoding_table);
    FontDecoder::Simple { base, differences }
}

fn page_font_decoders(doc: &Document, page_id: ObjectId) -> HashMap<Vec<u8>, FontDecoder> {
    let mut fonts: HashMap<Vec<u8>, FontDecoder> = HashMap::new();
    let Ok(page) = doc.get_dictionary(page_id) else {
        return fonts;
    };
    let mut visited: HashSet<ObjectId> = HashSet::new();
    visited.insert(page_id);
    let mut node = page;
    for _ in 0..32 {
        if let Ok(resources) = node.get(b"Resources") {
            if let Some(resources) = resolve_pdf_dictionary(doc, resources) {
                if let Ok(font_object) = resources.get(b"Font") {
                    if let Some(font_dict) = resolve_pdf_dictionary(doc, font_object) {
                        for (name, font) in font_dict.iter() {
                            if fonts.contains_key(name) {
                                continue;
                            }
                            if let Some(font_entry) = resolve_pdf_dictionary(doc, font) {
                                let decoder = font_decoder(doc, font_entry);
                                fonts.insert(name.clone(), decoder);
                            }
                        }
                    }
                }
            }
        }
        let parent_id = node
            .get(b"Parent")
            .ok()
            .and_then(|object| object.as_reference().ok());
        let Some(parent_id) = parent_id else {
            break;
        };
        if !visited.insert(parent_id) {
            break;
        }
        match doc.get_dictionary(parent_id) {
            Ok(parent) => node = parent,
            Err(_) => break,
        }
    }
    fonts
}

fn decode_fallback_utf8(bytes: &[u8], out: &mut String) {
    let mut i = 0;
    while i < bytes.len() {
        match std::str::from_utf8(&bytes[i..]) {
            Ok(text) => {
                push_clean_str(out, text);
                break;
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if valid > 0 {
                    if let Ok(text) = std::str::from_utf8(&bytes[i..i + valid]) {
                        push_clean_str(out, text);
                    }
                    i += valid;
                }
                match err.error_len() {
                    Some(len) => i += len.max(1),
                    None => break,
                }
            }
        }
    }
}

fn decode_show_bytes(decoder: Option<&FontDecoder>, bytes: &[u8]) -> String {
    let mut out = String::new();
    match decoder {
        Some(FontDecoder::Cmap(cmap)) => {
            out.push_str(&cmap.decode(bytes));
        }
        Some(FontDecoder::IdentityType0) => {
            let mut i = 0;
            while i + 1 < bytes.len() {
                let code = u32::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
                i += 2;
                if (0xD800..0xE000).contains(&code) {
                    continue;
                }
                if let Some(ch) = char::from_u32(code) {
                    push_printable(&mut out, ch);
                }
            }
        }
        Some(FontDecoder::Simple { base, differences }) => {
            if base.is_none() && differences.is_empty() {
                decode_fallback_utf8(bytes, &mut out);
            } else {
                for &byte in bytes {
                    if let Some(text) = differences.get(&byte) {
                        push_clean_str(&mut out, text);
                        continue;
                    }
                    match base {
                        Some(table) => {
                            let codepoint = table[byte as usize];
                            if codepoint != UNMAPPED_CODEPOINT {
                                if let Some(ch) = char::from_u32(codepoint) {
                                    push_printable(&mut out, ch);
                                }
                            }
                        }
                        None => {
                            if byte.is_ascii_graphic() || byte == b' ' {
                                out.push(byte as char);
                            }
                        }
                    }
                }
            }
        }
        Some(FontDecoder::Unmappable) => {}
        None => decode_fallback_utf8(bytes, &mut out),
    }
    out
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
        let fonts = page_font_decoders(&doc, page_id);
        let mut current_font: Option<Vec<u8>> = None;
        let operations = decode_content(&content_bytes);
        for operation in operations {
            match operation.operator.as_str() {
                "BT" => in_text = true,
                "ET" => in_text = false,
                "Tf" => {
                    if let Some(Object::Name(name)) = operation.operands.first() {
                        current_font = Some(name.clone());
                    }
                }
                "Tj" | "'" | "\"" => {
                    if in_text {
                        let decoder = current_font.as_ref().and_then(|name| fonts.get(name));
                        for operand in &operation.operands {
                            if let Object::String(s, _) = operand {
                                let text = decode_show_bytes(decoder, s);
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
                        let decoder = current_font.as_ref().and_then(|name| fonts.get(name));
                        for item in arr {
                            if let Object::String(s, _) = item {
                                let text = decode_show_bytes(decoder, s);
                                if !text.is_empty() {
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
                let operator = match std::str::from_utf8(&bytes[op_start..i]) {
                    Ok(text) => text.to_string(),
                    Err(_) => String::new(),
                };
                ops.push(Operation::new(&operator, std::mem::take(&mut operands)));
            } else if matches!(
                ch,
                b'(' | b'<' | b'/' | b'[' | b'+' | b'-' | b'.' | b'0'..=b'9'
            ) {
                if let Some((obj, next_i)) = parse_pdf_object(bytes, i) {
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

    fn parse_pdf_object(bytes: &[u8], i: usize) -> Option<(Object, usize)> {
        let ch = bytes[i];
        match ch {
            b'(' => {
                let mut depth = 1i32;
                let mut j = i + 1;
                let mut close = None;
                while j < bytes.len() {
                    match bytes[j] {
                        b'\\' => {
                            j += 2;
                            continue;
                        }
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some(j);
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if let Some(end) = close {
                    let inner = unescape_pdf_literal(&bytes[i + 1..end]);
                    return Some((Object::String(inner, StringFormat::Literal), end + 1));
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
                    let mut digits: Vec<u8> = Vec::new();
                    let mut closed = false;
                    let mut malformed = false;
                    while j < bytes.len() {
                        let current = bytes[j];
                        if current == b'>' {
                            closed = true;
                            break;
                        }
                        if current.is_ascii_hexdigit() {
                            digits.push(current);
                        } else if !current.is_ascii_whitespace() {
                            malformed = true;
                            break;
                        }
                        j += 1;
                    }
                    if closed && !malformed {
                        if digits.len() % 2 == 1 {
                            digits.push(b'0');
                        }
                        let mut raw = Vec::with_capacity(digits.len() / 2);
                        let mut k = 0;
                        while k + 1 < digits.len() {
                            raw.push((hex_nibble(digits[k]) << 4) | hex_nibble(digits[k + 1]));
                            k += 2;
                        }
                        return Some((Object::String(raw, StringFormat::Hexadecimal), j + 1));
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
                    return Some((Object::Name(bytes[i + 1..j].to_vec()), j));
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
                    if let Some((obj, next_i)) = parse_pdf_object(bytes, j) {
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
                let num_str = std::str::from_utf8(&bytes[i..j]).ok()?;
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

    fn build_pdf_fixture(objects: &[String]) -> Vec<u8> {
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

    fn stream_object(content: &str) -> String {
        format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            content.len(),
            content
        )
    }

    fn assert_no_control_chars(text: &str) {
        assert!(
            !text.chars().any(|ch| ch.is_control()),
            "control character leaked into extracted text: {text:?}"
        );
    }

    #[test]
    fn test_extract_pdf_type0_tounicode_bfchar_thai() {
        let cmap = r#"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /Adobe-Identity-UCS def
/CMapType 2 def
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
12 beginbfchar
<0001> <0E2A>
<0002> <0E27>
<0003> <0E31>
<0004> <0E2A>
<0005> <0E14>
<0006> <0E35>
<0007> <0E0A>
<0008> <0E32>
<0009> <0E27>
<000A> <0E42>
<000B> <0E25>
<000C> <0E01>
endbfchar
endcmap
CMapName currentdict /CMap defineresource pop
end
end"#;
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources 8 0 R >>"
                .to_string(),
            stream_object(
                "BT /F1 24 Tf 100 700 Td <000100020003000400050006000700080009000A000B000C> Tj ET",
            ),
            "<< /Type /Font /Subtype /Type0 /BaseFont /FakeThai /Encoding /Identity-H \
             /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>"
                .to_string(),
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /FakeThai \
             /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 1000 >>"
                .to_string(),
            stream_object(cmap),
            "<< /Font << /F1 5 0 R >> >>".to_string(),
        ];
        let pdf = build_pdf_fixture(&objects);
        let text = extract_pdf_text(&pdf).expect("Type0+ToUnicode bfchar Thai should decode");
        assert_eq!(text, "สวัสดีชาวโลก");
        assert_no_control_chars(&text);
    }

    #[test]
    fn test_extract_pdf_tounicode_bfrange_both_forms() {
        let cmap = r#"begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
2 beginbfrange
<0001> <0003> <0E01>
<0005> <0007> [<0E2A> <0E27> <0E31>]
endbfrange
endcmap"#;
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            stream_object("BT /F1 24 Tf <000100020003000500060007> Tj ET"),
            "<< /Type /Font /Subtype /Type0 /BaseFont /FakeThai /Encoding /Identity-H \
             /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>"
                .to_string(),
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /FakeThai \
             /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 1000 >>"
                .to_string(),
            stream_object(cmap),
        ];
        let pdf = build_pdf_fixture(&objects);
        let text = extract_pdf_text(&pdf).expect("bfrange both forms should decode");
        assert_eq!(text, "กขฃสวั");
        assert_no_control_chars(&text);
    }

    #[test]
    fn test_extract_pdf_differences_uni_names_thai_from_raw_bytes() {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            stream_object("BT /F1 24 Tf (\u{1}\u{2}\u{3}\u{4}) Tj ET"),
            "<< /Type /Font /Subtype /TrueType /BaseFont /FakeThai \
             /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding \
             /Differences [1 /uni0E2A /uni0E27 /u0E31 /uni0E2A0E14] >> >>"
                .to_string(),
        ];
        let pdf = build_pdf_fixture(&objects);
        let text = extract_pdf_text(&pdf).expect("Differences /uniXXXX should decode Thai");
        assert_eq!(text, "สวัสด");
        assert_no_control_chars(&text);
    }

    #[test]
    fn test_extract_pdf_winansi_without_tounicode_high_bytes() {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            stream_object("BT /F1 24 Tf <80E9> Tj ET"),
            "<< /Type /Font /Subtype /TrueType /BaseFont /Fake /Encoding /WinAnsiEncoding >>"
                .to_string(),
        ];
        let pdf = build_pdf_fixture(&objects);
        let text = extract_pdf_text(&pdf).expect("WinAnsi bytes should decode");
        assert_eq!(text, "€é");
    }

    #[test]
    fn test_extract_pdf_switching_tf_mid_page_uses_each_font_decoder() {
        let cmap = "1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n\
                    2 beginbfchar\n<0001> <0E2A>\n<0002> <0E27>\nendbfchar\n";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R \
             /F2 << /Type /Font /Subtype /Type0 /BaseFont /FakeThai /Encoding /Identity-H \
             /ToUnicode 6 0 R >> >> >> >>"
                .to_string(),
            stream_object(
                "BT /F1 24 Tf (Hello) Tj /F2 24 Tf <00010002> Tj /F1 24 Tf (Again) Tj ET",
            ),
            "<< /Type /Font /Subtype /TrueType /BaseFont /Fake /Encoding /WinAnsiEncoding >>"
                .to_string(),
            stream_object(cmap),
        ];
        let pdf = build_pdf_fixture(&objects);
        let text = extract_pdf_text(&pdf).expect("Tf switching should decode both segments");
        assert_eq!(text, "Hello สว Again");
        assert_no_control_chars(&text);
    }

    #[test]
    fn test_extract_pdf_unmappable_font_yields_original_no_text_error() {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            stream_object("BT /F1 24 Tf <000100020003> Tj ET"),
            "<< /Type /Font /Subtype /Type0 /BaseFont /FakeThai /Encoding /Identity-H >>"
                .to_string(),
        ];
        let pdf = build_pdf_fixture(&objects);
        match extract_pdf_text(&pdf) {
            Err(AppError::FetchError(message)) => {
                assert_eq!(message, "no extractable text in PDF");
            }
            other => panic!("expected original no-text error, got {other:?}"),
        }

        let unknown_font_objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            stream_object("BT /FX 24 Tf (\u{1}\u{2}) Tj ET"),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let pdf = build_pdf_fixture(&unknown_font_objects);
        match extract_pdf_text(&pdf) {
            Err(AppError::FetchError(message)) => {
                assert_eq!(message, "no extractable text in PDF");
            }
            other => panic!("expected original no-text error for unknown font, got {other:?}"),
        }
    }

    #[test]
    fn test_extract_pdf_unknown_tounicode_codes_are_skipped_without_controls() {
        let cmap = "1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n\
                    1 beginbfchar\n<0001> <0E2A>\nendbfchar\n";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            stream_object("BT /F1 24 Tf <000100FF0002> Tj ET"),
            "<< /Type /Font /Subtype /Type0 /BaseFont /FakeThai /Encoding /Identity-H \
             /ToUnicode 6 0 R >>"
                .to_string(),
            stream_object(cmap),
        ];
        let pdf = build_pdf_fixture(&objects);
        let text = extract_pdf_text(&pdf).expect("mapped code should survive");
        assert_eq!(text, "ส");
        assert_no_control_chars(&text);
        assert!(!text.contains('\u{FFFD}'));
    }

    #[test]
    fn test_extract_pdf_ascii_helvetica_regression() {
        let pdf = build_pdf_with_content("BT /F1 24 Tf (Hello World) Tj ET");
        let text = extract_pdf_text(&pdf).expect("plain ASCII Helvetica should still decode");
        assert_eq!(text, "Hello World");
    }

    #[test]
    fn test_extract_pdf_inherited_resources_from_pages_parent() {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 \
             /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".to_string(),
            stream_object("BT /F1 24 Tf (Caf) Tj <E9> Tj ET"),
            "<< /Type /Font /Subtype /TrueType /BaseFont /Fake /Encoding /WinAnsiEncoding >>"
                .to_string(),
        ];
        let pdf = build_pdf_fixture(&objects);
        let text = extract_pdf_text(&pdf).expect("inherited Resources should resolve");
        assert_eq!(text, "Caf é");
    }

    #[test]
    fn test_cmap_parser_caps_huge_bfrange_and_decodes_surrogates() {
        let huge = parse_cmap(
            b"1 beginbfrange\n<00000000> <FFFFFFFF> <00000041>\nendbfrange\n",
            2,
        );
        assert!(
            huge.map.is_empty(),
            "huge bfrange must be skipped, not expanded"
        );

        let identity = parse_cmap(b"1 beginbfrange\n<0000> <FFFF> <0000>\nendbfrange\n", 2);
        assert_eq!(identity.map.len(), 65_536 - 2_048);
        assert!(!identity.map.contains_key(&(2, 0xD800)));

        let surrogate_pair = parse_cmap(b"1 beginbfchar\n<0001> <D83DDE00>\nendbfchar\n", 2);
        assert_eq!(surrogate_pair.decode(&[0x00, 0x01]), "😀");

        let lone_surrogate = parse_cmap(b"1 beginbfchar\n<0001> <D83D>\nendbfchar\n", 2);
        assert_eq!(lone_surrogate.decode(&[0x00, 0x01]), "");
    }

    #[test]
    fn test_fuzz_cmap_parser_seeded_random_inputs_always_return() {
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
        const PIECES: &[&[u8]] = &[
            b"beginbfchar",
            b"endbfchar",
            b"beginbfrange",
            b"endbfrange",
            b"begincodespacerange",
            b"endcodespacerange",
            b"<0001>",
            b"<0E2A>",
            b"<0000>",
            b"<FFFF>",
            b"<D83DDE00>",
            b"[",
            b"]",
            b"<",
            b">",
            b"<>",
            b"<<",
            b">>",
            b"%comment\n",
            b"(",
            b")",
            b"\\",
            b"/uni0E2A",
            b"12345",
            b" ",
            b"\n",
            b"<zz>",
            b"abc\x01\xff",
        ];
        let mut rng = Rng(0x053c_49e6_748f_ea9b);
        for _ in 0..800 {
            let piece_count = (rng.next_u64() % 40) as usize;
            let mut input: Vec<u8> = Vec::new();
            for _ in 0..piece_count {
                let index = (rng.next_u64() as usize) % PIECES.len();
                input.extend_from_slice(PIECES[index]);
            }
            let cmap_two = parse_cmap(&input, 2);
            let _ = cmap_two.decode(&input);
            let cmap_one = parse_cmap(&input, 1);
            let _ = cmap_one.decode(&input);
        }
        for _ in 0..200 {
            let len = (rng.next_u64() % 128) as usize;
            let mut input = Vec::with_capacity(len);
            for _ in 0..len {
                input.push((rng.next_u64() % 256) as u8);
            }
            let cmap = parse_cmap(&input, 2);
            let _ = cmap.decode(&input);
        }
    }

    #[test]
    fn test_builtin_encoding_tables_and_glyph_names() {
        let winansi = base_encoding_table(b"WinAnsiEncoding").expect("WinAnsi table");
        assert_eq!(winansi[0x80], 0x20AC);
        assert_eq!(winansi[0xE9], 0x00E9);
        assert_eq!(winansi[0x81], UNMAPPED_CODEPOINT);
        let macroman = base_encoding_table(b"MacRomanEncoding").expect("MacRoman table");
        assert_eq!(macroman[0x80], 0x00C4);
        assert_eq!(macroman[0x8E], 0x00E9);
        let standard = base_encoding_table(b"StandardEncoding").expect("Standard table");
        assert_eq!(standard[0x27], 0x2019);
        assert_eq!(standard[0x60], 0x2018);

        assert_eq!(glyph_name_to_unicode(b"uni0E2A").as_deref(), Some("ส"));
        assert_eq!(glyph_name_to_unicode(b"uni0E2A0E14").as_deref(), Some("สด"));
        assert_eq!(glyph_name_to_unicode(b"u0E31").as_deref(), Some("ั"));
        assert_eq!(glyph_name_to_unicode(b"A").as_deref(), Some("A"));
        assert_eq!(glyph_name_to_unicode(b"Euro").as_deref(), Some("€"));
        assert_eq!(
            glyph_name_to_unicode(b"eacute").as_deref(),
            Some("e\u{301}")
        );
        assert_eq!(glyph_name_to_unicode(b"bogusname"), None);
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
