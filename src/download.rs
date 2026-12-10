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
use std::fs::OpenOptions;
use std::io::Write;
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
/// other than Unicode alphanumerics plus `.`, `-`, `_` are removed, leading and
/// trailing dots/spaces are trimmed, the result is capped at
/// [`MAX_FILENAME_CHARS`] characters and [`MAX_FILENAME_BYTES`] UTF-8 bytes, and
/// Windows reserved device stems (`nul`, `con`, `com1`, ...) get a trailing
/// underscore. An empty result falls back to `"download"`.
pub fn sanitize_filename(raw: &str) -> String {
    let last_segment = raw.rsplit(['/', '\\']).next().unwrap_or("");

    let mut filtered: String = last_segment
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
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
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }

    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);
    let extension = path.extension().and_then(|e| e.to_str());

    let mut suffix: u64 = 1;
    loop {
        let name = match extension {
            Some(extension) => format!("{stem}-{suffix}.{extension}"),
            None => format!("{stem}-{suffix}"),
        };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return candidate;
        }
        suffix += 1;
    }
}

/// Download `url` into `config.safety.download_dir`.
///
/// The URL is validated with [`is_safe_url`] and again on every redirect hop by
/// [`HttpFetcher::fetch_bytes_with_type`]. The effective byte cap is
/// `options.max_bytes` (falling back to the configured default) and is never
/// allowed to exceed the configured maximum. The body is written to a
/// non-existing file inside the download directory and returned together with
/// its size and SHA-256.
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

    let (bytes, content_type) = http.fetch_bytes_with_type(url, max_bytes).await?;

    let requested = match filename {
        Some(name) if !name.trim().is_empty() => name.to_string(),
        _ => derive_filename(url),
    };
    let sanitized = sanitize_filename(&requested);

    let dir = &config.safety.download_dir;
    std::fs::create_dir_all(dir)?;
    let canonical_dir = std::fs::canonicalize(dir)?;

    let absolute = write_download_file(dir, &canonical_dir, &sanitized, &bytes)?;
    let sha256 = sha256_hex(&bytes);
    let filename = absolute
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.to_string())
        .unwrap_or_else(|| sanitized.clone());

    Ok(DownloadResult {
        url: url.to_string(),
        filename,
        path: absolute.to_string_lossy().into_owned(),
        bytes: bytes.len() as u64,
        sha256,
        content_type,
    })
}

/// Create `filename` inside `dir` without overwriting anything, refusing
/// symlink targets, and verifying containment after the write.
///
/// Names that already exist (or are symlinks) get a numeric suffix
/// (`name-1.ext`, `name-2.ext`, ...) up to [`MAX_WRITE_ATTEMPTS`]. The file is
/// created with `create_new(true)` so a racing writer cannot make us overwrite
/// its output; if the canonical path escapes `canonical_dir` the freshly
/// written file is removed and [`AppError::UnsafeURLError`] is returned.
fn write_download_file(
    dir: &Path,
    canonical_dir: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<PathBuf, AppError> {
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);
    let extension = path.extension().and_then(|e| e.to_str());

    for attempt in 0..MAX_WRITE_ATTEMPTS {
        let name = if attempt == 0 {
            filename.to_string()
        } else {
            match extension {
                Some(extension) => format!("{stem}-{attempt}.{extension}"),
                None => format!("{stem}-{attempt}"),
            }
        };
        let target = dir.join(&name);

        if let Ok(metadata) = std::fs::symlink_metadata(&target) {
            if metadata.file_type().is_symlink() {
                continue;
            }
        }

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes) {
                    let _ = std::fs::remove_file(&target);
                    return Err(AppError::IoError(error));
                }
                drop(file);

                let canonical_target = match std::fs::canonicalize(&target) {
                    Ok(canonical) => canonical,
                    Err(error) => {
                        let _ = std::fs::remove_file(&target);
                        return Err(AppError::IoError(error));
                    }
                };
                if !canonical_target.starts_with(canonical_dir) {
                    let _ = std::fs::remove_file(&target);
                    return Err(AppError::UnsafeURLError(format!(
                        "refusing to keep a file outside the download directory: {}",
                        canonical_target.display()
                    )));
                }
                return Ok(canonical_target);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(AppError::IoError(error)),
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

/// Lowercase hex SHA-256 of `bytes`.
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
    fn test_write_download_file_does_not_overwrite() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let dir = temp.path();
        let canonical_dir = std::fs::canonicalize(dir).expect("canonical dir");

        let first = write_download_file(dir, &canonical_dir, "report.pdf", b"one").expect("first");
        let second =
            write_download_file(dir, &canonical_dir, "report.pdf", b"two").expect("second");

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
}
