//! Engine abstraction: the `Engine` trait every search engine implements,
//! the shared `SearchResult` type, and URL normalisation helpers.
//!
//! The trait is object-safe (`Arc<dyn Engine>` stored in the registry) so the
//! async `search` returns a boxed future instead of using an async-trait
//! dependency (which is not in the dependency set of this project).

use crate::categories::{SearchCategory, SearchFilters};
use crate::error::AppError;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

/// A single search result produced by an engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    /// Name of the engine that produced this result.
    pub engine: String,
    /// 1-based position of the result within its engine's list.
    pub rank: usize,
    /// Category assigned by the engine; `None` is treated as [`SearchCategory::Web`]
    /// by the filters.
    pub category: Option<SearchCategory>,
    /// Publication timestamp when the engine provides one.
    pub published: Option<DateTime<Utc>>,
}

/// Query-parameter keys treated as tracking and stripped by [`normalize_url`].
const TRACKING_PARAM_PREFIXES: [&str; 1] = ["utm_"];
const TRACKING_PARAMS: [&str; 1] = ["fbclid"];

/// Normalise a URL for deduplication and display:
/// - lowercase the host (the `url` crate does this while parsing),
/// - drop `utm_*` and `fbclid` tracking parameters,
/// - drop the fragment (never meaningful for fetching),
/// - keep path and remaining query parameters exactly as they are.
///
/// Unparseable input is returned unchanged.
pub fn normalize_url(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return url.to_string();
    };
    parsed.set_fragment(None);
    if let Some(query) = parsed.query() {
        let kept: Vec<&str> = query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .filter(|pair| {
                let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
                !(TRACKING_PARAM_PREFIXES.iter().any(|p| key.starts_with(p))
                    || TRACKING_PARAMS.contains(&key.as_str()))
            })
            .collect();
        let joined = kept.join("&");
        parsed.set_query(if joined.is_empty() {
            None
        } else {
            Some(&joined)
        });
    }
    parsed.to_string()
}

/// Maximum number of redirect layers [`unwrap_redirect_url`] peels off,
/// so nested/cyclic redirects terminate quickly.
const MAX_UNWRAP_LAYERS: usize = 2;

/// Maximum accepted length of a Bing `a1` base64url payload; anything
/// longer is treated as undecodable junk rather than a redirect target.
const MAX_BING_PAYLOAD_LEN: usize = 8192;

/// Resolve a raw engine `href` against `base_url` and unwrap known
/// redirect wrappers (DuckDuckGo `/l/?uddg=…`, Bing `/ck/a?u=…`) down to
/// the real destination before normalisation.
///
/// Relative and protocol-relative (`//host/…`) hrefs are first made
/// absolute with [`url::Url::join`]. Unwrapping repeats at most
/// [`MAX_UNWRAP_LAYERS`] times; a peeled target is only accepted when it
/// parses as an `http`/`https` URL. Otherwise the already-absolute URL
/// is kept, so the result is never a raw protocol-relative string. The
/// final value always passes through [`normalize_url`].
pub fn unwrap_redirect_url(raw_href: &str, base_url: &str) -> String {
    let raw = raw_href.trim();
    if raw.is_empty() {
        return String::new();
    }
    let resolved = url::Url::parse(base_url)
        .ok()
        .and_then(|base| base.join(raw).ok())
        .or_else(|| url::Url::parse(raw).ok())
        .or_else(|| {
            raw.strip_prefix("//")
                .and_then(|rest| url::Url::parse(&format!("https://{rest}")).ok())
        });
    let mut current = match resolved {
        Some(url) => url,
        None => return normalize_url(raw),
    };
    for _ in 0..MAX_UNWRAP_LAYERS {
        let Some(candidate) = redirect_target(&current) else {
            break;
        };
        let Ok(target) = url::Url::parse(&candidate) else {
            break;
        };
        if !matches!(target.scheme(), "http" | "https") {
            break;
        }
        current = target;
    }
    normalize_url(current.as_str())
}

/// Extract one redirect layer from an already-absolute URL, if it is a
/// recognised DuckDuckGo/Bing redirect wrapper.
fn redirect_target(url: &url::Url) -> Option<String> {
    let host = url.host_str()?;
    let path = url.path();
    let is_duckduckgo =
        matches!(host, "duckduckgo.com" | "html.duckduckgo.com") && matches!(path, "/l/" | "/l");
    if is_duckduckgo {
        return url
            .query_pairs()
            .find(|(key, _)| key == "uddg")
            .map(|(_, value)| value.into_owned());
    }
    let is_bing = matches!(host, "bing.com" | "www.bing.com") && path == "/ck/a";
    if is_bing {
        let value = url
            .query_pairs()
            .find(|(key, _)| key == "u")
            .map(|(_, value)| value.into_owned())?;
        return decode_bing_u(&value);
    }
    None
}

/// Decode a Bing `/ck/a` `u` parameter: either an `a1`-prefixed
/// base64url-encoded destination URL, or a (percent-encoded) URL given
/// directly. Unknown shapes return `None` so the caller keeps the
/// normalised wrapper URL.
fn decode_bing_u(value: &str) -> Option<String> {
    if let Some(payload) = value.strip_prefix("a1") {
        let bytes = decode_base64url(payload)?;
        return String::from_utf8(bytes).ok();
    }
    direct_http_url(value)
}

/// Accept `value` (or its one-layer percent-decoded form) when it is a
/// plain `http`/`https` URL.
fn direct_http_url(value: &str) -> Option<String> {
    match url::Url::parse(value) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => {
            return Some(value.to_string());
        }
        _ => {}
    }
    let decoded = urlencoding::decode(value).ok()?.into_owned();
    let parsed = url::Url::parse(&decoded).ok()?;
    matches!(parsed.scheme(), "http" | "https").then_some(decoded)
}

/// Minimal base64url decoder (RFC 4648 §5 alphabet, padding optional).
/// Rejects empty/oversized input, a lone trailing character
/// (`len % 4 == 1` after padding is stripped), and any character
/// outside the alphabet.
fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    if input.is_empty() || input.len() > MAX_BING_PAYLOAD_LEN {
        return None;
    }
    let trimmed = input.trim_end_matches('=');
    if trimmed.is_empty() || trimmed.len() % 4 == 1 {
        return None;
    }
    let mut values = Vec::with_capacity(trimmed.len());
    for byte in trimmed.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        values.push(u32::from(value));
    }
    let mut out = Vec::with_capacity(values.len() * 3 / 4);
    for chunk in values.chunks(4) {
        let mut acc: u32 = 0;
        for &value in chunk {
            acc = (acc << 6) | value;
        }
        match chunk.len() {
            4 => {
                out.push((acc >> 16) as u8);
                out.push((acc >> 8) as u8);
                out.push(acc as u8);
            }
            3 => {
                out.push((acc >> 10) as u8);
                out.push((acc >> 2) as u8);
            }
            2 => out.push((acc >> 4) as u8),
            _ => return None,
        }
    }
    Some(out)
}

/// Locale for language-specific engine defaults, chosen from the query:
/// `"th"` when the query contains any Thai character, otherwise `"en"`.
/// A mixed Thai/English query is therefore Thai, deterministically.
pub fn query_locale(query: &str) -> &'static str {
    if crate::thai::has_thai(query) {
        "th"
    } else {
        "en"
    }
}

/// Build the `Err` a parser returns when a payload cannot be read as its
/// engine's response (TASK-061): names the engine plus a short cause so the
/// aggregator records a per-engine failure instead of a silent empty success.
pub(crate) fn engine_parse_error(engine: &str, message: impl Into<String>) -> AppError {
    AppError::EngineError {
        engine: engine.to_string(),
        message: message.into(),
    }
}

/// Behaviour shared by all search engines.
///
/// Implementations live in `src/engines/` (TASK-004 adds the concrete ones).
/// `parse` is synchronous so it can be unit-tested against offline HTML
/// fixtures; `search` composes URL building, fetching and parsing.
pub trait Engine: Send + Sync {
    /// Short lowercase identifier, e.g. `"duckduckgo"`.
    fn name(&self) -> &str;

    /// True when the engine needs a headless browser instead of plain HTTP.
    fn needs_browser(&self) -> bool {
        false
    }

    /// Categories this engine can serve.
    fn categories(&self) -> Vec<SearchCategory>;

    /// Human-readable description shown by the `engines` tool.
    fn description(&self) -> &str;

    /// Build the request URL for a query.
    fn build_url(&self, query: &str, max_results: usize, filters: Option<&SearchFilters>)
    -> String;

    /// Parse an HTML (or JSON/JSON-LD) response body into results.
    ///
    /// `Err` means the payload could not be read as this engine's response
    /// at all (malformed JSON/XML, missing main structure, CAPTCHA/blocked
    /// page); `Ok(empty)` means a well-formed response with no results.
    /// Per-item missing fields stay local fallbacks, not `Err`.
    fn parse(&self, html: &str) -> Result<Vec<SearchResult>, AppError>;

    /// Run the full search: build URL, fetch, parse.
    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
        filters: Option<&'a SearchFilters>,
    ) -> BoxFuture<'a, Result<Vec<SearchResult>, AppError>>;

    /// Runtime availability toggle (API keys present, browser reachable, ...).
    fn is_available(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_url_strips_tracking_and_lowercases_host() {
        assert_eq!(
            normalize_url("https://Example.com/Path/?utm_source=x&utm_medium=y&id=3"),
            "https://example.com/Path/?id=3"
        );
    }

    #[test]
    fn test_normalize_url_strips_fbclid_keeps_rest() {
        assert_eq!(
            normalize_url("https://example.com/a?fbclid=abc&q=rust&lang=th"),
            "https://example.com/a?q=rust&lang=th"
        );
    }

    #[test]
    fn test_normalize_url_no_query() {
        assert_eq!(
            normalize_url("http://EXAMPLE.com/x/y"),
            "http://example.com/x/y"
        );
    }

    #[test]
    fn test_normalize_url_only_tracking_params_drops_query() {
        assert_eq!(
            normalize_url("https://example.com/p?utm_campaign=z"),
            "https://example.com/p"
        );
    }

    #[test]
    fn test_normalize_url_drops_fragment() {
        assert_eq!(
            normalize_url("https://example.com/p?keep=1#section"),
            "https://example.com/p?keep=1"
        );
    }

    #[test]
    fn test_normalize_url_invalid_returns_input() {
        assert_eq!(normalize_url("not a url"), "not a url");
    }

    #[test]
    fn test_normalize_url_preserves_path_case() {
        assert_eq!(
            normalize_url("https://example.com/Mixed/Case?utm_term=1&b=2"),
            "https://example.com/Mixed/Case?b=2"
        );
    }

    const DDG_BASE: &str = "https://html.duckduckgo.com/html/";
    const BING_BASE: &str = "https://www.bing.com/search";

    #[test]
    fn test_unwrap_ddg_protocol_relative() {
        assert_eq!(
            unwrap_redirect_url(
                "//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa%3Fx%3D1&rut=abc123",
                DDG_BASE
            ),
            "https://example.com/a?x=1"
        );
    }

    #[test]
    fn test_unwrap_ddg_full_https_and_bare_l_path() {
        assert_eq!(
            unwrap_redirect_url(
                "https://html.duckduckgo.com/l?uddg=https%3A%2F%2Fexample.org%2Fb",
                DDG_BASE
            ),
            "https://example.org/b"
        );
    }

    #[test]
    fn test_unwrap_direct_and_relative_links_join_and_normalize() {
        assert_eq!(
            unwrap_redirect_url("https://example.com/direct?utm_source=x", DDG_BASE),
            "https://example.com/direct"
        );
        assert_eq!(
            unwrap_redirect_url("/some/path", DDG_BASE),
            "https://html.duckduckgo.com/some/path"
        );
        assert_eq!(
            unwrap_redirect_url("/l/?uddg=https%3A%2F%2Fexample.net%2Frel", DDG_BASE),
            "https://example.net/rel"
        );
        assert_eq!(
            unwrap_redirect_url("https://www.rust-lang.org/", BING_BASE),
            "https://www.rust-lang.org/"
        );
    }

    #[test]
    fn test_unwrap_ddg_bad_target_falls_back_to_absolute_wrapper() {
        for raw in [
            "//duckduckgo.com/l/?uddg=javascript%3Aalert(1)&rut=x",
            "//duckduckgo.com/l/?uddg=not-a-url&rut=x",
            "//duckduckgo.com/l/?uddg=%25%25bad&rut=x",
            "//duckduckgo.com/l/?rut=x",
        ] {
            let out = unwrap_redirect_url(raw, DDG_BASE);
            assert!(
                out.starts_with("https://duckduckgo.com/l/"),
                "expected absolute DDG fallback for {raw}, got {out}"
            );
            assert!(!out.starts_with("//"), "must not stay protocol-relative");
        }
    }

    #[test]
    fn test_unwrap_two_layers_ddg_wrapping_ddg() {
        assert_eq!(
            unwrap_redirect_url(
                "//duckduckgo.com/l/?uddg=https%3A%2F%2Fduckduckgo.com%2Fl%2F%3Fuddg%3Dhttps%253A%252F%252Fexample.com%252Fdeep",
                DDG_BASE
            ),
            "https://example.com/deep"
        );
    }

    #[test]
    fn test_unwrap_two_layers_ddg_wrapping_bing() {
        assert_eq!(
            unwrap_redirect_url(
                "//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.bing.com%2Fck%2Fa%3Fu%3Da1aHR0cHM6Ly9leGFtcGxlLmNvbS9jcm9zcw",
                DDG_BASE
            ),
            "https://example.com/cross"
        );
    }

    #[test]
    fn test_unwrap_bing_a1_base64url() {
        assert_eq!(
            unwrap_redirect_url(
                "https://www.bing.com/ck/a?!&&p=abc&u=a1aHR0cHM6Ly9leGFtcGxlLmNvbS9iaW5nP3g9MQ&ntb=1",
                BING_BASE
            ),
            "https://example.com/bing?x=1"
        );
        assert_eq!(
            unwrap_redirect_url(
                "//www.bing.com/ck/a?u=a1aHR0cHM6Ly9leGFtcGxlLmNvbS8_cT0_Pz8_",
                BING_BASE
            ),
            "https://example.com/?q=????"
        );
        assert_eq!(
            unwrap_redirect_url(
                "/ck/a?u=a1aHR0cHM6Ly9leGFtcGxlLmNvbS9iaW5nP3g9MQ==",
                BING_BASE
            ),
            "https://example.com/bing?x=1"
        );
    }

    #[test]
    fn test_unwrap_bing_percent_encoded_direct_u() {
        assert_eq!(
            unwrap_redirect_url(
                "https://www.bing.com/ck/a?u=https%3A%2F%2Fexample.org%2Fdirect%3Fy%3D2",
                BING_BASE
            ),
            "https://example.org/direct?y=2"
        );
    }

    #[test]
    fn test_unwrap_bing_unknown_or_unsafe_u_falls_back() {
        for raw in [
            "https://www.bing.com/ck/a?u=zzz-unknown-format",
            "https://www.bing.com/ck/a?u=a1!!!not-base64!!!",
            "https://www.bing.com/ck/a?u=a1aGVsbG8",
            "https://www.bing.com/ck/a?u=a1amF2YXNjcmlwdDphbGVydCgxKQ",
            "https://www.bing.com/ck/a?ntb=1",
        ] {
            let out = unwrap_redirect_url(raw, BING_BASE);
            assert!(
                out.starts_with("https://www.bing.com/ck/a"),
                "expected ck/a fallback for {raw}, got {out}"
            );
        }
    }

    #[test]
    fn test_query_locale_thai_english_and_mixed() {
        assert_eq!(query_locale("ติดตั้งโปรแกรมรัสต์"), "th");
        assert_eq!(query_locale("rust programming"), "en");
        assert_eq!(query_locale("rust ภาษาไทย programming"), "th");
        assert_eq!(query_locale(""), "en");
        assert_eq!(query_locale("12345 !@#"), "en");
    }

    #[test]
    fn test_decode_base64url_shapes_and_limits() {
        assert_eq!(
            decode_base64url("aHR0cHM6Ly9leGFtcGxlLmNvbS9iaW5nP3g9MQ").unwrap(),
            b"https://example.com/bing?x=1"
        );
        assert_eq!(
            decode_base64url("aHR0cHM6Ly9leGFtcGxlLmNvbS9iaW5nP3g9MQ==").unwrap(),
            b"https://example.com/bing?x=1"
        );
        assert_eq!(
            decode_base64url("aHR0cHM6Ly9leGFtcGxlLmNvbS8_cT0_Pz8_").unwrap(),
            b"https://example.com/?q=????"
        );
        assert!(decode_base64url("").is_none());
        assert!(decode_base64url("abcde").is_none());
        assert!(decode_base64url("ab!d").is_none());
        assert!(decode_base64url(&"a".repeat(MAX_BING_PAYLOAD_LEN + 1)).is_none());
    }
}
