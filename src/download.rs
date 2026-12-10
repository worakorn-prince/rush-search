//! Sandboxed file downloads.
//!
//! Every download is validated by the SSRF guard, capped by the configured
//! byte limit, written into the configured download directory (never
//! overwriting an existing file) and hashed with SHA-256 so callers can verify
//! the payload.

use crate::config::AppConfig;
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use crate::url_safety::is_safe_url;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use url::Url;

/// Maximum filename length, in characters.
const MAX_FILENAME_CHARS: usize = 100;

/// Maximum filename length, in UTF-8 bytes (most filesystems cap a component
/// near 255 bytes; stay below it to leave room for collision suffixes).
const MAX_FILENAME_BYTES: usize = 240;

/// Fallback name used when the requested name sanitizes to nothing.
const FALLBACK_FILENAME: &str = "download";

/// Attempts allowed when picking a free, non-symlink target before giving up.
const MAX_WRITE_ATTEMPTS: u64 = 100;

/// Windows reserved device names (compared case-insensitively against the
/// stem before the first dot).
const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Options for a single download.
#[derive(Debug, Clone, Default)]
pub struct DownloadOptions {
    /// Byte cap for this call; `None` uses `config.safety.max_download_bytes`.
    pub max_bytes: Option<u64>,
    /// ต่อยอดไฟล์ `.part` ที่ค้างจากรอบก่อนด้วย HTTP Range (ค่าเริ่มต้น false =
    /// เริ่มไฟล์ `.part` ใหม่เสมอ)
    pub resume: bool,
}

/// Result of a successful download.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DownloadResult {
    pub url: String,
    pub filename: String,
    /// Absolute path of the written file.
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    pub content_type: Option<String>,
}

/// Sanitize a caller-supplied filename into a single safe path component.
///
/// The last path segment is kept (so `../../etc/passwd` becomes `passwd`),
/// path separators, control characters, `..` sequences and every character
/// other than Unicode alphanumerics (plus Thai combining marks, so Thai
/// tone marks and above/below vowels survive) plus `.`, `-`, `_` are
/// removed, leading and trailing dots/spaces are trimmed, the result is
/// capped at [`MAX_FILENAME_CHARS`] characters and [`MAX_FILENAME_BYTES`]
/// UTF-8 bytes, and Windows reserved device stems (`nul`, `con`, `com1`,
/// ...) get a trailing underscore. An empty result falls back to
/// `"download"`.
pub fn sanitize_filename(raw: &str) -> String {
    let last_segment = raw.rsplit(['/', '\\']).next().unwrap_or("");

    let mut filtered: String = last_segment
        .chars()
        .filter(|c| {
            c.is_alphanumeric()
                || matches!(
                    c,
                    '.' | '-'
                        | '_'
                        | '\u{0E31}'
                        | '\u{0E34}'..='\u{0E3A}'
                        | '\u{0E47}'..='\u{0E4E}'
                )
        })
        .collect();

    while filtered.contains("..") {
        filtered = filtered.replace("..", ".");
    }

    let trimmed = filtered
        .trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' '])
        .to_string();

    let limited = limit_filename(&trimmed);

    if limited.is_empty() || limited == "." || limited == ".." {
        FALLBACK_FILENAME.to_string()
    } else {
        avoid_reserved_device_name(&limited)
    }
}

/// Cap `name` at [`MAX_FILENAME_CHARS`] characters and
/// [`MAX_FILENAME_BYTES`] UTF-8 bytes, then re-trim dots/spaces.
fn limit_filename(name: &str) -> String {
    let by_chars: String = name.chars().take(MAX_FILENAME_CHARS).collect();
    let by_bytes = truncate_utf8(&by_chars, MAX_FILENAME_BYTES);
    by_bytes
        .trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' '])
        .to_string()
}

/// Truncate `value` at a `char` boundary so its UTF-8 length stays within
/// `max_bytes`.
fn truncate_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = 0;
    for (index, character) in value.char_indices() {
        let next = index + character.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &value[..end]
}

/// Append `_` to the stem when it is a Windows reserved device name, so
/// `nul.txt` becomes `nul_.txt` and `CON` becomes `CON_`.
fn avoid_reserved_device_name(name: &str) -> String {
    let stem_len = name.find('.').unwrap_or(name.len());
    let stem = &name[..stem_len];
    let lower = stem.to_ascii_lowercase();
    if RESERVED_DEVICE_NAMES.contains(&lower.as_str()) {
        format!("{stem}_{}", &name[stem_len..])
    } else {
        name.to_string()
    }
}

/// Build a path inside `dir` that does not overwrite an existing file.
///
/// Collisions get a numeric suffix before the extension: `name-1.ext`,
/// `name-2.ext`, and so on.
pub fn unique_path(dir: &Path, filename: &str) -> PathBuf {
    let mut attempt: u64 = 0;
    loop {
        let candidate = dir.join(candidate_name(filename, attempt));
        // symlink_metadata เห็นทั้งไฟล์ปกติและ symlink ที่ลิงก์ขาด
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
        attempt += 1;
    }
}

/// ชื่อไฟล์สำหรับความพยายามครั้งที่ `attempt` (0 = ชื่อเดิม, ถัดไปต่อท้าย `-1`, `-2`, ... ก่อนนามสกุล)
fn candidate_name(filename: &str, attempt: u64) -> String {
    if attempt == 0 {
        return filename.to_string();
    }
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);
    match path.extension().and_then(|e| e.to_str()) {
        Some(extension) => format!("{stem}-{attempt}.{extension}"),
        None => format!("{stem}-{attempt}"),
    }
}

/// Download `url` into `config.safety.download_dir` แบบสตรีมลงไฟล์
///
/// The URL is validated with [`is_safe_url`] and again on every redirect hop by
/// [`HttpFetcher::fetch_to_file`]. The effective byte cap is
/// `options.max_bytes` (falling back to the configured default) and is never
/// allowed to exceed the configured maximum. เนื้อหาเขียนลงไฟล์ `<name>.part`
/// ทีละ chunk ระหว่างทาง เมื่อสำเร็จจึงเปลี่ยนชื่อเป็นไฟล์สุดท้ายแบบ unique
/// ไม่ทับไฟล์เดิม และคำนวณ SHA-256 จากไฟล์สุดท้ายแบบสตรีม
///
/// ถ้า `options.resume` เป็นจริงและมีไฟล์ `.part` อยู่แล้ว จะต่อยอดด้วย
/// `Range` จากขนาดปัจจุบัน (เซิร์ฟเวอร์ตอบ 200 แทน 206 คือเริ่มใหม่) ส่วนถ้า
/// เป็น false จะเริ่มไฟล์ `.part` ใหม่เสมอ เมื่อล้มเหลวระหว่างทางจะเก็บไฟล์
/// `.part` ไว้เฉพาะกรณี resume (และไม่มีไฟล์สุดท้ายค้าง) มิฉะนั้นลบไฟล์ `.part` ทิ้ง
pub async fn download(
    http: &HttpFetcher,
    config: &AppConfig,
    url: &str,
    filename: Option<&str>,
    options: &DownloadOptions,
) -> Result<DownloadResult, AppError> {
    is_safe_url(url, config)?;

    let configured_max = config.safety.max_download_bytes;
    let max_bytes_u64 = options.max_bytes.unwrap_or(configured_max);
    if max_bytes_u64 == 0 {
        return Err(AppError::ConfigError(
            "max download bytes must be at least 1".to_string(),
        ));
    }
    if max_bytes_u64 > configured_max {
        return Err(AppError::ConfigError(format!(
            "max download bytes {max_bytes_u64} exceeds the configured limit of {configured_max}"
        )));
    }
    let max_bytes = usize::try_from(max_bytes_u64).unwrap_or(usize::MAX);

    let requested = match filename {
        Some(name) if !name.trim().is_empty() => name.to_string(),
        _ => derive_filename(url),
    };
    let sanitized = sanitize_filename(&requested);

    let dir = &config.safety.download_dir;
    std::fs::create_dir_all(dir)?;
    let canonical_dir = std::fs::canonicalize(dir)?;
    let part_path = dir.join(format!("{sanitized}.part"));

    // resume=true และมี .part เป็นไฟล์ปกติอยู่ จึงต่อยอดจากขนาดปัจจุบัน
    // (.part ที่เป็น symlink ถูกเอาออกแล้วเริ่มใหม่ กันเขียนทะลุ sandbox)
    let mut resume_from: u64 = 0;
    if options.resume {
        match std::fs::symlink_metadata(&part_path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let _ = std::fs::remove_file(&part_path);
            }
            Ok(metadata) if metadata.is_file() => {
                resume_from = metadata.len();
            }
            _ => {}
        }
    }
    if resume_from > max_bytes_u64 {
        return Err(AppError::FetchError(format!(
            "content too large: {resume_from} bytes > {max_bytes_u64} for {url}"
        )));
    }

    let streamed = match http
        .fetch_to_file(url, &part_path, max_bytes, resume_from)
        .await
    {
        Ok(streamed) => streamed,
        Err(error) => {
            if !options.resume {
                let _ = std::fs::remove_file(&part_path);
            }
            return Err(error);
        }
    };

    let absolute = match move_part_to_final(dir, &canonical_dir, &sanitized, &part_path) {
        Ok(path) => path,
        Err(error) => {
            if !options.resume {
                let _ = std::fs::remove_file(&part_path);
            }
            return Err(error);
        }
    };

    let (bytes, sha256) = sha256_file(&absolute)?;
    debug_assert_eq!(bytes, streamed.bytes);
    let filename = absolute
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.to_string())
        .unwrap_or_else(|| sanitized.clone());

    Ok(DownloadResult {
        url: url.to_string(),
        filename,
        path: absolute.to_string_lossy().into_owned(),
        bytes,
        sha256,
        content_type: streamed.content_type,
    })
}

/// ตรวจว่า `target` อยู่ภายใน `canonical_dir` หลังย้ายเสร็จ
///
/// canonicalize ไม่ได้หรือหลุดออกจากไดเรกทอรีจะลบไฟล์ทิ้งแล้วคืน error
/// (พฤติกรรมเดียวกับตอนเขียนไฟล์โดยตรงแบบเดิม)
fn verify_contained(target: &Path, canonical_dir: &Path) -> Result<PathBuf, AppError> {
    let canonical_target = match std::fs::canonicalize(target) {
        Ok(canonical) => canonical,
        Err(error) => {
            let _ = std::fs::remove_file(target);
            return Err(AppError::IoError(error));
        }
    };
    if !canonical_target.starts_with(canonical_dir) {
        let _ = std::fs::remove_file(target);
        return Err(AppError::UnsafeURLError(format!(
            "refusing to keep a file outside the download directory: {}",
            canonical_target.display()
        )));
    }
    Ok(canonical_target)
}

/// เปลี่ยนชื่อไฟล์ `.part` เป็นไฟล์สุดท้ายโดยไม่ทับไฟล์เดิมและไม่ตาม symlink
///
/// ชื่อที่มีอยู่แล้ว (หรือเป็น symlink) จะข้ามไปใช้ suffix ถัดไป
/// (`name-1.ext`, `name-2.ext`, ...) สูงสุด [`MAX_WRITE_ATTEMPTS`] ครั้ง
/// ใช้ `hard_link` เป็นหลักเพราะล้มเหลวถ้าปลายทางมีอยู่แล้ว (ไม่มีช่องว่างให้
/// writer อื่นแย่งทับ) ส่วน `rename` เป็นทางสำรองเมื่อ link ไม่ได้ โดยตรวจว่า
/// ปลายทางยังว่างอยู่ก่อนย้าย
fn move_part_to_final(
    dir: &Path,
    canonical_dir: &Path,
    filename: &str,
    part: &Path,
) -> Result<PathBuf, AppError> {
    for attempt in 0..MAX_WRITE_ATTEMPTS {
        let target = dir.join(candidate_name(filename, attempt));
        if std::fs::symlink_metadata(&target).is_ok() {
            continue;
        }

        match std::fs::hard_link(part, &target) {
            Ok(()) => {
                let canonical_target = verify_contained(&target, canonical_dir)?;
                let _ = std::fs::remove_file(part);
                return Ok(canonical_target);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                if std::fs::symlink_metadata(&target).is_ok() {
                    continue;
                }
                match std::fs::rename(part, &target) {
                    Ok(()) => return verify_contained(&target, canonical_dir),
                    Err(rename_error) => {
                        if std::fs::symlink_metadata(&target).is_ok() {
                            continue;
                        }
                        return Err(AppError::IoError(rename_error));
                    }
                }
            }
        }
    }

    Err(AppError::IoError(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!(
            "could not find a free filename for {filename} after {MAX_WRITE_ATTEMPTS} attempts"
        ),
    )))
}

/// Derive a download name from the final URL path segment (query and fragment
/// are ignored). Percent-encoded segments are decoded when possible.
fn derive_filename(url: &str) -> String {
    let Ok(parsed) = Url::parse(url) else {
        return FALLBACK_FILENAME.to_string();
    };
    let last = parsed
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .unwrap_or("");
    let decoded = urlencoding::decode(last)
        .map(|value| value.into_owned())
        .unwrap_or_else(|_| last.to_string());
    if decoded.trim().is_empty() {
        FALLBACK_FILENAME.to_string()
    } else {
        decoded
    }
}

/// คำนวณ SHA-256 ของไฟล์แบบสตรีม (ไม่โหลดทั้งไฟล์เข้าหน่วยความจำ)
/// คืน (จำนวนไบต์รวม, hex ของแฮช)
fn sha256_file(path: &Path) -> Result<(u64, String), AppError> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok((total, hex))
}

/// Lowercase hex SHA-256 of `bytes` (ใช้ในเทสต์เพื่อเทียบแฮชที่คำนวณแบบสตรีม)
#[cfg(test)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::httpfetch::HttpFetcher;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn test_sanitize_filename_removes_traversal() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_filename("..\\..\\windows\\system32\\evil.dll"),
            "evil.dll"
        );
        assert_eq!(sanitize_filename("../evil.bin"), "evil.bin");
    }

    #[test]
    fn test_sanitize_filename_keeps_unicode_and_extension() {
        assert_eq!(sanitize_filename("รายงาน-2569.pdf"), "รายงาน-2569.pdf");
        assert_eq!(sanitize_filename("my_file-01.tar.gz"), "my_file-01.tar.gz");
    }

    #[test]
    fn test_sanitize_filename_keeps_thai_tone_marks() {
        assert_eq!(sanitize_filename("รายงาน_มกราคม.pdf"), "รายงาน_มกราคม.pdf");
        assert_eq!(sanitize_filename("ที่_ได้_ป่า.pdf"), "ที่_ได้_ป่า.pdf");
        assert_eq!(sanitize_filename("ข้อมูล-2569.txt"), "ข้อมูล-2569.txt");
        assert_eq!(sanitize_filename("กำแพง_น้ำตก.docx"), "กำแพง_น้ำตก.docx");
    }

    #[test]
    fn test_derive_filename_percent_decodes() {
        assert_eq!(
            derive_filename("https://example.com/files/my%20report.pdf"),
            "my report.pdf"
        );
        assert_eq!(
            derive_filename("https://example.com/files/a%2Db.pdf"),
            "a-b.pdf"
        );
    }

    #[test]
    fn test_derive_filename_strips_query_and_fragment() {
        assert_eq!(
            derive_filename("https://example.com/files/report.pdf?download=1#page=2"),
            "report.pdf"
        );
        assert_eq!(
            derive_filename("https://example.com/files/report.pdf#frag"),
            "report.pdf"
        );
    }

    #[test]
    fn test_derive_filename_thai_from_url() {
        assert_eq!(
            derive_filename("https://example.com/files/รายงาน_มกราคม.pdf"),
            "รายงาน_มกราคม.pdf"
        );
        assert_eq!(
            sanitize_filename(&derive_filename(
                "https://example.com/files/%E0%B8%97%E0%B8%B5%E0%B9%88.pdf"
            )),
            "ที่.pdf"
        );
    }

    #[test]
    fn test_derive_filename_fallback_when_no_name() {
        assert_eq!(derive_filename("https://example.com/"), "download");
        assert_eq!(derive_filename("https://example.com"), "download");
        assert_eq!(derive_filename("not a url"), "download");
    }

    #[test]
    fn test_sanitize_filename_empty_falls_back_to_download() {
        assert_eq!(sanitize_filename(""), "download");
        assert_eq!(sanitize_filename("/"), "download");
        assert_eq!(sanitize_filename(".."), "download");
        assert_eq!(sanitize_filename("..."), "download");
        assert_eq!(sanitize_filename("*"), "download");
    }

    #[test]
    fn test_unique_path_appends_suffix() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let first = unique_path(temp.path(), "report.pdf");
        assert_eq!(first, temp.path().join("report.pdf"));
        std::fs::write(&first, b"one").expect("write first");

        let second = unique_path(temp.path(), "report.pdf");
        assert_eq!(second, temp.path().join("report-1.pdf"));
        std::fs::write(&second, b"two").expect("write second");

        let third = unique_path(temp.path(), "report.pdf");
        assert_eq!(third, temp.path().join("report-2.pdf"));

        let no_extension = unique_path(temp.path(), "notes");
        assert_eq!(no_extension, temp.path().join("notes"));
        std::fs::write(&no_extension, b"x").expect("write no extension");
        assert_eq!(
            unique_path(temp.path(), "notes"),
            temp.path().join("notes-1")
        );
    }

    #[test]
    fn test_sanitize_filename_fixes_reserved_device_names() {
        assert_eq!(sanitize_filename("NUL"), "NUL_");
        assert_eq!(sanitize_filename("con.txt"), "con_.txt");
        assert_eq!(sanitize_filename("..\\COM1.log"), "COM1_.log");
        assert_eq!(sanitize_filename("lpt9"), "lpt9_");
        assert_eq!(sanitize_filename("aux.tar.gz"), "aux_.tar.gz");
        assert_eq!(sanitize_filename("console.txt"), "console.txt");
    }

    #[test]
    fn test_sanitize_filename_caps_utf8_bytes() {
        let long: String = "ก".repeat(300);
        let sanitized = sanitize_filename(&long);
        assert!(sanitized.len() <= MAX_FILENAME_BYTES);
        assert!(std::str::from_utf8(sanitized.as_bytes()).is_ok());
        assert_eq!(sanitized.chars().count(), 80);
    }

    #[test]
    fn test_sanitize_filename_keeps_fitting_utf8_name() {
        let fits: String = "ก".repeat(80);
        assert_eq!(sanitize_filename(&fits), fits);
    }

    #[test]
    fn test_move_part_to_final_does_not_overwrite() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let dir = temp.path();
        let canonical_dir = std::fs::canonicalize(dir).expect("canonical dir");

        let part1 = dir.join("report.pdf.part");
        std::fs::write(&part1, b"one").expect("write part1");
        let first = move_part_to_final(dir, &canonical_dir, "report.pdf", &part1).expect("first");
        assert!(!part1.exists(), ".part must be consumed after success");

        let part2 = dir.join("report.pdf.part");
        std::fs::write(&part2, b"two").expect("write part2");
        let second = move_part_to_final(dir, &canonical_dir, "report.pdf", &part2).expect("second");

        assert_eq!(
            first.file_name().and_then(|name| name.to_str()),
            Some("report.pdf")
        );
        assert_eq!(
            second.file_name().and_then(|name| name.to_str()),
            Some("report-1.pdf")
        );
        assert_eq!(std::fs::read(&first).expect("read first"), b"one");
        assert_eq!(std::fs::read(&second).expect("read second"), b"two");
        assert!(first.starts_with(&canonical_dir));
        assert!(second.starts_with(&canonical_dir));
    }

    #[test]
    fn test_sha256_file_streams() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let path = temp.path().join("data.bin");
        let payload: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &payload).expect("write payload");
        let (total, hex) = sha256_file(&path).expect("hash file");
        assert_eq!(total, payload.len() as u64);
        assert_eq!(hex, sha256_hex(&payload));
    }

    #[test]
    fn test_sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    fn test_download_config(dir: &Path) -> AppConfig {
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = true; // loopback tests
        config.safety.download_dir = dir.to_path_buf();
        config.safety.max_download_bytes = 1_000_000;
        config
    }

    /// เซิร์ฟเวอร์ loopback สำหรับทดสอบ resume:
    /// การเชื่อมต่อแรกตัดกลางคันหลังส่ง `truncate_after` ไบต์ (ประกาศ Content-Length เต็ม)
    /// การเชื่อมต่อถัดไปรองรับ `Range: bytes=<n>-` ด้วย 206 + Content-Range
    fn spawn_range_server(payload: Vec<u8>, truncate_after: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            // 1) ตอบแบบขาดกลาง: ประกาศความยาวเต็มแต่ส่งแค่ส่วนแรกแล้วตัดสาย
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&payload[..truncate_after]);
                let _ = stream.flush();
            }
            // 2) การเชื่อมต่อถัดไป: ตอบ Range ถ้ามี, ไม่งั้นตอบเต็ม
            loop {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let read = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..read]).to_ascii_lowercase();
                let range_start = request
                    .split("range: bytes=")
                    .nth(1)
                    .and_then(|rest| rest.split('-').next())
                    .and_then(|digits| digits.trim().parse::<usize>().ok());
                let response = match range_start {
                    Some(start) if start < payload.len() => {
                        let body = &payload[start..];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            start,
                            payload.len() - 1,
                            payload.len(),
                            body.len()
                        );
                        let mut out = header.into_bytes();
                        out.extend_from_slice(body);
                        out
                    }
                    Some(_) => {
                        b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                    }
                    None => {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let mut out = header.into_bytes();
                        out.extend_from_slice(&payload);
                        out
                    }
                };
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/file.bin")
    }

    fn sample_payload() -> Vec<u8> {
        (0..10_000u32).map(|i| (i % 251) as u8).collect()
    }

    #[tokio::test]
    async fn test_download_resume_after_interruption() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let dir = temp.path().to_path_buf();
        let config = test_download_config(&dir);
        let http = HttpFetcher::from_config(&config).expect("http fetcher");
        let payload = sample_payload();
        let url = spawn_range_server(payload.clone(), 4_000);

        // รอบแรกขาดกลาง: ต้องล้ม แต่เก็บ .part ไว้ (resume=true) และไม่มีไฟล์สุดท้าย
        let first = download(
            &http,
            &config,
            &url,
            Some("payload.bin"),
            &DownloadOptions {
                max_bytes: Some(payload.len() as u64),
                resume: true,
            },
        )
        .await;
        assert!(first.is_err(), "truncated transfer must fail");
        let part_path = dir.join("payload.bin.part");
        assert!(part_path.exists(), ".part must be kept for resume");
        let part_len = std::fs::metadata(&part_path).expect("part metadata").len();
        assert!(
            part_len > 0 && (part_len as usize) < payload.len(),
            "part len {part_len}"
        );
        assert!(!dir.join("payload.bin").exists(), "no final file yet");

        // รอบสอง resume: ต่อยอดด้วย Range จนจบ ได้เนื้อหาครบและ sha ตรง
        let result = download(
            &http,
            &config,
            &url,
            Some("payload.bin"),
            &DownloadOptions {
                max_bytes: Some(payload.len() as u64),
                resume: true,
            },
        )
        .await
        .expect("resume succeeds");
        assert_eq!(result.filename, "payload.bin");
        assert_eq!(result.bytes, payload.len() as u64);
        assert_eq!(result.sha256, sha256_hex(&payload));
        assert_eq!(std::fs::read(&result.path).expect("read final"), payload);
        assert!(!part_path.exists(), ".part consumed after success");
    }

    #[tokio::test]
    async fn test_download_without_resume_restarts_part() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let dir = temp.path().to_path_buf();
        let config = test_download_config(&dir);
        let http = HttpFetcher::from_config(&config).expect("http fetcher");
        let payload = sample_payload();
        let url = spawn_range_server(payload.clone(), 4_000);

        let first = download(
            &http,
            &config,
            &url,
            Some("payload.bin"),
            &DownloadOptions {
                max_bytes: Some(payload.len() as u64),
                resume: true,
            },
        )
        .await;
        assert!(first.is_err());
        assert!(dir.join("payload.bin.part").exists());

        // resume=false: ไม่ต่อยอด เริ่มไฟล์ใหม่จากต้นจนสำเร็จ
        let result = download(
            &http,
            &config,
            &url,
            Some("payload.bin"),
            &DownloadOptions {
                max_bytes: Some(payload.len() as u64),
                resume: false,
            },
        )
        .await
        .expect("fresh download succeeds");
        assert_eq!(result.sha256, sha256_hex(&payload));
        assert_eq!(std::fs::read(&result.path).expect("read final"), payload);
    }

    #[tokio::test]
    async fn test_download_over_cap_leaves_no_final_file() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let dir = temp.path().to_path_buf();
        let config = test_download_config(&dir);
        let http = HttpFetcher::from_config(&config).expect("http fetcher");
        let payload = sample_payload();
        // truncate_after == len ไม่ถูกใช้เพราะ cap ตัดตั้งแต่ Content-Length
        let url = spawn_range_server(payload.clone(), payload.len());

        let result = download(
            &http,
            &config,
            &url,
            Some("payload.bin"),
            &DownloadOptions {
                max_bytes: Some(1_024),
                resume: false,
            },
        )
        .await;
        match result {
            Err(AppError::FetchError(message)) => {
                assert!(message.contains("too large"), "got: {message}");
            }
            other => panic!("expected FetchError too large, got {other:?}"),
        }
        assert!(
            !dir.join("payload.bin").exists(),
            "no final file may remain after cap failure"
        );
        assert!(
            !dir.join("payload.bin.part").exists(),
            "non-resume failure must remove .part"
        );
    }
}
