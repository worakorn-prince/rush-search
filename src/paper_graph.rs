//! OpenAlex paper citation graph tool (`paper_graph`).
//!
//! Resolves a DOI / arXiv / OpenAlex identifier to an OpenAlex work, then
//! fetches its references and/or citations from the OpenAlex API and formats
//! the result as JSON or Markdown. OpenAlex is the primary source: when it
//! resolves the root and returns references/citations, behaviour is
//! unchanged. Fallbacks fill the gaps: Crossref resolves the root (by DOI
//! or by title text query) when OpenAlex cannot, and Semantic Scholar
//! supplies references/citations when an OpenAlex side comes back empty.
//! Fully offline-testable via loopback mocks for all three sources (base
//! URLs configured through [`crate::config::PaperConfig`]).

use crate::config::PaperConfig;
use crate::error::AppError;
use crate::formatting::OutputFormat;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// Timeout applied to Crossref / Semantic Scholar fallback requests so a
/// hanging fallback source cannot stall the whole call.
const FALLBACK_TIMEOUT: Duration = Duration::from_secs(10);

/// OpenAlex `select=` for the root-work lookup: every field `parse_work`
/// reads plus `referenced_works`, which `fetch_references` reads from the
/// root payload.
const OPENALEX_ROOT_SELECT: &str = "id,doi,display_name,title,publication_year,cited_by_count,authorships,primary_location,referenced_works";

/// OpenAlex `select=` for references/citations list lookups: the same
/// `parse_work` fields minus `referenced_works`, which list responses
/// never consume.
const OPENALEX_LIST_SELECT: &str =
    "id,doi,display_name,title,publication_year,cited_by_count,authorships,primary_location";

/// OpenAlex paper node produced by [`parse_work`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaperNode {
    /// OpenAlex ID (`W...`) or DOI.
    pub id: String,
    pub title: String,
    pub doi: Option<String>,
    pub url: Option<String>,
    pub year: Option<i32>,
    /// At most 5 author names.
    pub authors: Vec<String>,
    pub cited_by_count: Option<u64>,
}

/// Options for [`fetch_paper_graph`].
#[derive(Debug, Clone)]
pub struct PaperGraphOptions {
    /// Maximum number of references/citations to return (default 20).
    pub limit: usize,
}

impl Default for PaperGraphOptions {
    fn default() -> Self {
        Self { limit: 20 }
    }
}

/// Result of [`fetch_paper_graph`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaperGraph {
    pub root: PaperNode,
    pub references: Vec<PaperNode>,
    pub citations: Vec<PaperNode>,
    pub source: String,
    pub truncated: bool,
    pub warnings: Vec<String>,
}

impl Default for PaperGraph {
    fn default() -> Self {
        Self {
            root: PaperNode {
                id: String::new(),
                title: String::new(),
                doi: None,
                url: None,
                year: None,
                authors: Vec::new(),
                cited_by_count: None,
            },
            references: Vec::new(),
            citations: Vec::new(),
            source: "openalex".to_string(),
            truncated: false,
            warnings: Vec::new(),
        }
    }
}

/// Direction of graph traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    References,
    Citations,
    Both,
}

impl Direction {
    pub fn parse_str(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "references" => Some(Self::References),
            "citations" => Some(Self::Citations),
            "both" => Some(Self::Both),
            _ => None,
        }
    }
}

/// OpenAlex work shape (subset of fields we read).
#[derive(Deserialize, Serialize)]
struct OpenAlexWork {
    id: Option<String>,
    doi: Option<String>,
    display_name: Option<String>,
    title: Option<String>,
    publication_year: Option<i32>,
    authorships: Option<Vec<OpenAlexAuthorship>>,
    cited_by_count: Option<u64>,
    primary_location: Option<OpenAlexPrimaryLocation>,
    referenced_works: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize)]
struct OpenAlexAuthorship {
    author: OpenAlexAuthor,
}

#[derive(Deserialize, Serialize)]
struct OpenAlexAuthor {
    display_name: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct OpenAlexPrimaryLocation {
    landing_page_url: Option<String>,
    source: Option<OpenAlexSource>,
}

#[derive(Deserialize, Serialize)]
struct OpenAlexSource {
    #[allow(dead_code)]
    display_name: Option<String>,
}

/// OpenAlex works search response.
#[derive(Deserialize, Serialize)]
struct OpenAlexWorksResponse {
    results: Vec<OpenAlexWork>,
}

/// Resolve a raw identifier (DOI / arXiv / OpenAlex ID / URL) into an OpenAlex
/// work path accepted by `{base}/works/{identifier}`.
///
/// Returns:
/// - `https://doi.org/<doi>` for DOI inputs (`10...`, `https://doi.org/...`, `doi:...`)
/// - `https://doi.org/10.48550/arXiv.<id>` for arXiv inputs
/// - `W<digits>` for OpenAlex ID inputs (`W...`, `https://openalex.org/W...`)
///
/// Unknown input yields [`AppError::ConfigError`] with message
/// `"unsupported identifier ..."`.
pub fn resolve_identifier(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::ConfigError(format!(
            "unsupported identifier '{raw}'"
        )));
    }

    // DOI: bare `10.` prefix.
    if trimmed.starts_with("10.") {
        return Ok(format!("https://doi.org/{trimmed}"));
    }

    // DOI: `doi:` prefix.
    if let Some(rest) = stripped_prefix(trimmed, "doi:") {
        let rest = rest.trim();
        if rest.starts_with("10.") {
            return Ok(format!("https://doi.org/{rest}"));
        }
        return Err(AppError::ConfigError(format!(
            "unsupported identifier '{raw}'"
        )));
    }

    // DOI URL: https://doi.org/...
    if let Some(rest) = stripped_prefix_case(trimmed, "https://doi.org/") {
        let rest = rest.trim();
        if !rest.is_empty() {
            return Ok(format!("https://doi.org/{rest}"));
        }
        return Err(AppError::ConfigError(format!(
            "unsupported identifier '{raw}'"
        )));
    }

    // arXiv URL: https://arxiv.org/abs/...
    if let Some(rest) = stripped_prefix_case(trimmed, "https://arxiv.org/abs/") {
        let id = rest.trim().trim_end_matches('/');
        if is_arxiv_id(id) {
            let (base_id, _version) = split_arxiv_version(id);
            return Ok(format!("https://doi.org/10.48550/arXiv.{base_id}"));
        }
        return Err(AppError::ConfigError(format!(
            "unsupported identifier '{raw}'"
        )));
    }

    // arXiv bare id: \d{4}.\d{4,5}(v\d+)?
    if is_arxiv_id(trimmed) {
        let (base_id, _version) = split_arxiv_version(trimmed);
        return Ok(format!("https://doi.org/10.48550/arXiv.{base_id}"));
    }

    // OpenAlex URL: https://openalex.org/W<digits>
    if let Some(rest) = stripped_prefix_case(trimmed, "https://openalex.org/") {
        let id = rest.trim().trim_end_matches('/');
        if is_openalex_id(id) {
            return Ok(id.to_string());
        }
        return Err(AppError::ConfigError(format!(
            "unsupported identifier '{raw}'"
        )));
    }

    // OpenAlex bare id: W<digits>
    if is_openalex_id(trimmed) {
        return Ok(trimmed.to_string());
    }

    Err(AppError::ConfigError(format!(
        "unsupported identifier '{raw}'"
    )))
}

fn stripped_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.strip_prefix(prefix)
}

fn stripped_prefix_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let lower = s.to_ascii_lowercase();
    if lower.starts_with(prefix) {
        let len = prefix.len();
        return Some(&s[len..]);
    }
    None
}

fn is_arxiv_id(s: &str) -> bool {
    // \d{4}\.\d{4,5}(v\d+)?
    let (base, version) = split_arxiv_version(s);
    let parts: Vec<&str> = base.split('.').collect();
    if parts.len() != 2 {
        return false;
    }
    let yymm = parts[0];
    let seq = parts[1];
    if yymm.len() != 4 || !yymm.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if !(4..=5).contains(&seq.len()) || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if let Some(v) = version {
        let v = v.strip_prefix('v').unwrap_or(v);
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    true
}

fn split_arxiv_version(s: &str) -> (&str, Option<&str>) {
    if let Some(idx) = s.find("v") {
        let tail = &s[idx..];
        if tail.len() > 1 && tail[1..].bytes().all(|b| b.is_ascii_digit()) && tail[1..].len() <= 3 {
            return (&s[..idx], Some(tail));
        }
    }
    (s, None)
}

fn is_openalex_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'W' {
        return false;
    }
    bytes[1..].iter().all(|b| b.is_ascii_digit()) && !bytes[1..].is_empty()
}

fn is_openalex_identifier(identifier: &str) -> bool {
    let trimmed = identifier.trim();
    if is_openalex_id(trimmed) {
        return true;
    }
    if let Some(rest) = stripped_prefix_case(trimmed, "https://openalex.org/") {
        let id = rest.trim().trim_end_matches('/');
        return is_openalex_id(id);
    }
    false
}

/// Parse an OpenAlex work JSON value into a [`PaperNode`].
///
/// Returns `None` when there is no `id` (unparseable). Missing
/// `display_name`/`title` falls back to `id`.
pub fn parse_work(value: &Value) -> Option<PaperNode> {
    let id = value.get("id")?.as_str()?.to_string();
    if id.is_empty() {
        return None;
    }

    let title = value
        .get("display_name")
        .and_then(|v| v.as_str())
        .or_else(|| value.get("title").and_then(|v| v.as_str()))
        .unwrap_or(&id)
        .to_string();

    let doi = extract_doi(value.get("doi"));
    let year = value
        .get("publication_year")
        .and_then(|v| v.as_i64())
        .map(|v| v as i32);

    let url = value
        .get("primary_location")
        .and_then(|v| v.get("landing_page_url"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| doi.as_ref().map(|d| format!("https://doi.org/{d}")));

    let authors = value
        .get("authorships")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    a.get("author")
                        .and_then(|au| au.get("display_name"))
                        .and_then(|n| n.as_str())
                        .map(|s| s.to_string())
                })
                .take(5)
                .collect()
        })
        .unwrap_or_default();

    let cited_by_count = value.get("cited_by_count").and_then(|v| v.as_u64());

    Some(PaperNode {
        id,
        title,
        doi,
        url,
        year,
        authors,
        cited_by_count,
    })
}

fn extract_doi(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?;
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // Strip `https://doi.org/` prefix if present.
    let stripped = stripped_prefix_case(s, "https://doi.org/").unwrap_or(s);
    let stripped = stripped.trim();
    if stripped.is_empty() {
        return None;
    }
    Some(stripped.to_string())
}

/// Unwrap a Crossref response envelope to the work object: a DOI lookup
/// returns `{"message": {work}}`, a title query returns
/// `{"message": {"items": [work, ...]}}`, and a bare work object passes
/// through unchanged.
fn unwrap_crossref_work(value: &Value) -> Option<&Value> {
    if let Some(message) = value.get("message") {
        if let Some(items) = message.get("items").and_then(|v| v.as_array()) {
            return items.first();
        }
        return Some(message);
    }
    Some(value)
}

/// Year from a Crossref `issued`/`published`-style date-parts object:
/// `{"date-parts": [[2021, 3, 15]]}` -> `2021`.
fn crossref_year(work: &Value) -> Option<i32> {
    for key in [
        "issued",
        "published",
        "published-print",
        "published-online",
        "created",
    ] {
        if let Some(year) = work
            .get(key)
            .and_then(|v| v.get("date-parts"))
            .and_then(|v| v.as_array())
            .and_then(|parts| parts.first())
            .and_then(|first| first.as_array())
            .and_then(|date| date.first())
            .and_then(|y| y.as_i64())
        {
            return Some(year as i32);
        }
    }
    None
}

/// Parse a Crossref work (DOI lookup response, title-query response, or a
/// bare work object) into a [`PaperNode`].
///
/// Reads `title[0]`, `DOI`, `URL`, the year from `issued`/`date-parts`
/// (with `published*`/`created` as fallbacks), up to 5 authors from the
/// `author[].family` names, and `is-referenced-by-count` as
/// `cited_by_count` when present. Returns `None` when neither a title, a
/// DOI, nor a URL is present.
pub fn parse_crossref_work(value: &Value) -> Option<PaperNode> {
    let work = unwrap_crossref_work(value)?;

    let doi = extract_doi(work.get("DOI"));
    let url = work
        .get("URL")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| doi.as_ref().map(|d| format!("https://doi.org/{d}")));

    let title = work
        .get("title")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .find(|s| !s.trim().is_empty())
        })
        .map(|s| s.to_string());

    let id = doi
        .clone()
        .or_else(|| url.clone())
        .or_else(|| title.clone())?;
    let title = title.unwrap_or_else(|| id.clone());

    let authors = work
        .get("author")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    a.get("family")
                        .and_then(|v| v.as_str())
                        .or_else(|| a.get("name").and_then(|v| v.as_str()))
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                })
                .take(5)
                .collect()
        })
        .unwrap_or_default();

    let cited_by_count = work.get("is-referenced-by-count").and_then(|v| v.as_u64());

    Some(PaperNode {
        id,
        title,
        doi,
        url,
        year: crossref_year(work),
        authors,
        cited_by_count,
    })
}

/// Parse one Semantic Scholar paper object (also used for nested
/// `references[]` / `citations[]` entries) into a short [`PaperNode`].
///
/// Reads `paperId` (falling back to `url`, then `title`) as the id,
/// `title`, `url`, optional `year`, up to 5 author `name`s, the DOI from
/// `externalIds.DOI` when present, and `citationCount` when present.
/// Returns `None` when the entry has no usable identifier or title.
pub fn parse_semantic_scholar_paper(value: &Value) -> Option<PaperNode> {
    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let url = value
        .get("url")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let doi = value
        .get("externalIds")
        .and_then(|ext| extract_doi(ext.get("DOI")));

    let id = value
        .get("paperId")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| url.clone())
        .or_else(|| doi.clone())
        .or_else(|| title.clone())?;
    let title = title.unwrap_or_else(|| id.clone());
    let url = url.or_else(|| doi.as_ref().map(|d| format!("https://doi.org/{d}")));

    let year = value.get("year").and_then(|v| v.as_i64()).map(|y| y as i32);
    let authors = value
        .get("authors")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("name").and_then(|v| v.as_str()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .take(5)
                .collect()
        })
        .unwrap_or_default();
    let cited_by_count = value.get("citationCount").and_then(|v| v.as_u64());

    Some(PaperNode {
        id,
        title,
        doi,
        url,
        year,
        authors,
        cited_by_count,
    })
}

fn parse_semantic_scholar_side(value: &Value, key: &str, limit: usize) -> (Vec<PaperNode>, bool) {
    let Some(arr) = value.get(key).and_then(|v| v.as_array()) else {
        return (Vec::new(), false);
    };
    let truncated = arr.len() > limit;
    let mut nodes: Vec<PaperNode> = arr
        .iter()
        .filter_map(parse_semantic_scholar_paper)
        .collect();
    if nodes.len() > limit {
        nodes.truncate(limit);
    }
    (nodes, truncated)
}

/// Split a Semantic Scholar paper response into `(references, citations,
/// truncated)`, each side capped at `limit` entries.
pub fn parse_semantic_scholar_refs_citations(
    value: &Value,
    limit: usize,
) -> (Vec<PaperNode>, Vec<PaperNode>, bool) {
    let (references, refs_truncated) = parse_semantic_scholar_side(value, "references", limit);
    let (citations, citations_truncated) = parse_semantic_scholar_side(value, "citations", limit);
    (references, citations, refs_truncated || citations_truncated)
}

/// Extract a bare DOI from an identifier in any of the forms accepted by
/// [`resolve_identifier`] (bare `10....`, `doi:...`, `https://doi.org/...`)
/// plus bare/URL arXiv ids (mapped to their `10.48550/arXiv.<id>` DOI).
/// Returns `None` for OpenAlex ids and free-text titles.
fn extract_doi_from_identifier(identifier: &str) -> Option<String> {
    let trimmed = identifier.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = stripped_prefix_case(trimmed, "https://doi.org/") {
        let rest = rest.trim().trim_end_matches('/');
        if !rest.is_empty() {
            return Some(rest.to_string());
        }
        return None;
    }
    if let Some(rest) = stripped_prefix_case(trimmed, "doi:") {
        let rest = rest.trim().trim_end_matches('/');
        if rest.starts_with("10.") {
            return Some(rest.to_string());
        }
        return None;
    }
    if trimmed.starts_with("10.") {
        return Some(trimmed.trim_end_matches('/').to_string());
    }
    if let Some(rest) = stripped_prefix_case(trimmed, "https://arxiv.org/abs/") {
        let id = rest.trim().trim_end_matches('/');
        if is_arxiv_id(id) {
            let (base_id, _version) = split_arxiv_version(id);
            return Some(format!("10.48550/arXiv.{base_id}"));
        }
        return None;
    }
    if is_arxiv_id(trimmed) {
        let (base_id, _version) = split_arxiv_version(trimmed);
        return Some(format!("10.48550/arXiv.{base_id}"));
    }
    None
}

/// Fetch text with the fallback timeout applied. Used for Crossref and
/// Semantic Scholar fallback requests only; the OpenAlex primary path
/// keeps relying on the shared client's timeout exactly as before.
async fn fetch_text_with_fallback_timeout(
    http: &crate::httpfetch::HttpFetcher,
    url: &str,
) -> Result<String, AppError> {
    match tokio::time::timeout(FALLBACK_TIMEOUT, http.fetch_text(url)).await {
        Ok(result) => result,
        Err(_) => Err(AppError::FetchError(format!(
            "fallback request timed out after {}s: {url}",
            FALLBACK_TIMEOUT.as_secs()
        ))),
    }
}

/// Fetch the OpenAlex root work: `GET {base}/works/{identifier}`
/// (identifier percent-encoded). Returns the raw JSON value plus the
/// parsed [`PaperNode`].
async fn fetch_openalex_root(
    http: &crate::httpfetch::HttpFetcher,
    base_url: &str,
    identifier: &str,
) -> Result<(Value, PaperNode), AppError> {
    let root_url = build_work_url(base_url, identifier)?;
    let root_text = http
        .fetch_engine_text(&root_url)
        .await
        .map_err(|e| AppError::FetchError(format!("root work fetch failed: {e}")))?;
    let root_value: Value = serde_json::from_str(&root_text)
        .map_err(|e| AppError::FetchError(format!("root work JSON parse failed: {e}")))?;
    let root = parse_work(&root_value).ok_or_else(|| {
        AppError::FetchError(format!("root work '{identifier}' could not be parsed"))
    })?;
    Ok((root_value, root))
}

/// Fetch the root work from Crossref as the fallback when OpenAlex cannot
/// resolve it. DOI-form identifiers use `GET {base}/works/<doi>`; anything
/// else is treated as a title: `GET {base}/works?query.title=<q>&rows=1`.
async fn fetch_crossref_root(
    http: &crate::httpfetch::HttpFetcher,
    base_url: &str,
    identifier: &str,
) -> Result<PaperNode, AppError> {
    let base = base_url.trim_end_matches('/');
    let url = match extract_doi_from_identifier(identifier) {
        Some(doi) => format!("{base}/works/{}", urlencoding::encode(&doi)),
        None => format!(
            "{base}/works?query.title={}&rows=1",
            urlencoding::encode(identifier.trim())
        ),
    };
    let text = fetch_text_with_fallback_timeout(http, &url)
        .await
        .map_err(|e| AppError::FetchError(format!("crossref root fetch failed: {e}")))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::FetchError(format!("crossref root JSON parse failed: {e}")))?;
    parse_crossref_work(&value).ok_or_else(|| {
        AppError::FetchError(format!("crossref root '{identifier}' could not be parsed"))
    })
}

/// Fetch references/citations for `root` from Semantic Scholar:
/// `GET {base}/paper/<id>?fields=title,references.title,references.url,citations.title,citations.url`
/// where `<id>` is `DOI:<doi>` when the root has a DOI, else the root id.
async fn fetch_semantic_scholar_graph(
    http: &crate::httpfetch::HttpFetcher,
    base_url: &str,
    root: &PaperNode,
    limit: usize,
) -> Result<(Vec<PaperNode>, Vec<PaperNode>, bool), AppError> {
    let base = base_url.trim_end_matches('/');
    let id_spec = match &root.doi {
        Some(doi) => format!("DOI:{doi}"),
        None => root.id.clone(),
    };
    let url = format!(
        "{base}/paper/{}?fields=title,references.title,references.url,citations.title,citations.url",
        urlencoding::encode(&id_spec)
    );
    let text = fetch_text_with_fallback_timeout(http, &url)
        .await
        .map_err(|e| AppError::FetchError(format!("semantic scholar request failed: {e}")))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::FetchError(format!("semantic scholar JSON parse failed: {e}")))?;
    Ok(parse_semantic_scholar_refs_citations(&value, limit))
}

/// Fill any requested-but-empty references/citations side of `graph` from
/// Semantic Scholar. `refs_warning`/`citations_warning` are the warnings
/// the OpenAlex path produced for the empty sides: when a side is filled
/// its original warning is replaced by a fallback note, and when it stays
/// empty the original warning is kept verbatim.
async fn apply_semantic_scholar_fallback(
    http: &crate::httpfetch::HttpFetcher,
    semanticscholar_base_url: &str,
    graph: &mut PaperGraph,
    direction: Direction,
    options: &PaperGraphOptions,
    mut refs_warning: Option<String>,
    mut citations_warning: Option<String>,
) {
    let need_refs =
        matches!(direction, Direction::References | Direction::Both) && graph.references.is_empty();
    let need_citations =
        matches!(direction, Direction::Citations | Direction::Both) && graph.citations.is_empty();

    if need_refs || need_citations {
        if let Ok((refs, citations, truncated)) =
            fetch_semantic_scholar_graph(http, semanticscholar_base_url, &graph.root, options.limit)
                .await
        {
            if truncated {
                graph.truncated = true;
            }
            if need_refs && !refs.is_empty() {
                graph.references = refs;
                refs_warning = None;
                graph
                    .warnings
                    .push("references from Semantic Scholar fallback".to_string());
            }
            if need_citations && !citations.is_empty() {
                graph.citations = citations;
                citations_warning = None;
                graph
                    .warnings
                    .push("citations from Semantic Scholar fallback".to_string());
            }
        }
    }

    if let Some(w) = refs_warning {
        graph.warnings.push(w);
    }
    if let Some(w) = citations_warning {
        graph.warnings.push(w);
    }
}

/// Fetch the paper graph for `identifier` using the configured sources.
///
/// OpenAlex is tried first and behaves exactly as before when it succeeds:
/// - root: `GET {base}/works/{identifier}` (identifier percent-encoded)
/// - references (when direction includes): `GET {base}/works?filter=openalex_id:W1|W2|...&per-page={limit}`
/// - citations (when direction includes): `GET {base}/works?filter=cites:{root_id}&per-page={limit}&sort=cited_by_count:desc`
///
/// When OpenAlex cannot resolve the root, Crossref is tried as the root
/// fallback (see [`fetch_crossref_root`]) and `source` becomes
/// `"crossref"` with a warning noting the fallback — except for OpenAlex
/// W-id identifiers, which fail immediately instead of being searched as a
/// Crossref title. Whenever a requested
/// references/citations side comes back empty from OpenAlex (including
/// citations skipped because the root id is not an OpenAlex id), Semantic
/// Scholar is tried to fill that side; sides that stay empty keep their
/// original warnings. Reference/citation fetch failures are recorded as
/// warnings (do not fail the whole call); a root failure in every source
/// fails the call.
pub async fn fetch_paper_graph_with_config(
    http: &crate::httpfetch::HttpFetcher,
    config: &PaperConfig,
    identifier: &str,
    direction: Direction,
    options: &PaperGraphOptions,
) -> Result<PaperGraph, AppError> {
    match fetch_openalex_root(http, &config.openalex_base_url, identifier).await {
        Ok((root_value, root)) => {
            let mut graph = PaperGraph {
                root,
                source: "openalex".to_string(),
                ..Default::default()
            };
            let root_id = graph.root.id.clone();
            let mut refs_warning: Option<String> = None;
            let mut citations_warning: Option<String> = None;

            if matches!(direction, Direction::References | Direction::Both) {
                match fetch_references(http, &config.openalex_base_url, &root_value, options).await
                {
                    Ok((refs, truncated, warning)) => {
                        graph.references = refs;
                        if truncated {
                            graph.truncated = true;
                        }
                        refs_warning = warning;
                    }
                    Err(e) => {
                        refs_warning = Some(format!("references fetch failed: {e}"));
                    }
                }
            }

            if matches!(direction, Direction::Citations | Direction::Both) {
                if is_openalex_id(&root_id) {
                    match fetch_citations(http, &config.openalex_base_url, &root_id, options).await
                    {
                        Ok((cits, truncated, warning)) => {
                            graph.citations = cits;
                            if truncated {
                                graph.truncated = true;
                            }
                            citations_warning = warning;
                        }
                        Err(e) => {
                            citations_warning = Some(format!("citations fetch failed: {e}"));
                        }
                    }
                } else {
                    citations_warning =
                        Some("root is not an OpenAlex ID; citations skipped".to_string());
                }
            }

            apply_semantic_scholar_fallback(
                http,
                &config.semanticscholar_base_url,
                &mut graph,
                direction,
                options,
                refs_warning,
                citations_warning,
            )
            .await;
            Ok(graph)
        }
        Err(openalex_err) => {
            if is_openalex_identifier(identifier) {
                return Err(AppError::FetchError(format!(
                    "OpenAlex root lookup failed for OpenAlex identifier '{identifier}': {openalex_err}"
                )));
            }
            let root = fetch_crossref_root(http, &config.crossref_base_url, identifier)
                .await
                .map_err(|e| {
                    AppError::FetchError(format!(
                        "root work fetch failed: {openalex_err}; crossref fallback failed: {e}"
                    ))
                })?;
            let mut graph = PaperGraph {
                root,
                source: "crossref".to_string(),
                warnings: vec!["OpenAlex root lookup failed; using Crossref fallback".to_string()],
                ..Default::default()
            };
            apply_semantic_scholar_fallback(
                http,
                &config.semanticscholar_base_url,
                &mut graph,
                direction,
                options,
                None,
                None,
            )
            .await;
            Ok(graph)
        }
    }
}

/// Fetch the OpenAlex paper graph for `identifier`.
///
/// Backward-compatible wrapper around [`fetch_paper_graph_with_config`]
/// using `base_url` as the OpenAlex base URL and the default Crossref /
/// Semantic Scholar base URLs.
pub async fn fetch_paper_graph(
    http: &crate::httpfetch::HttpFetcher,
    base_url: &str,
    identifier: &str,
    direction: Direction,
    options: &PaperGraphOptions,
) -> Result<PaperGraph, AppError> {
    let config = PaperConfig {
        openalex_base_url: base_url.to_string(),
        ..Default::default()
    };
    fetch_paper_graph_with_config(http, &config, identifier, direction, options).await
}

fn build_work_url(base_url: &str, identifier: &str) -> Result<String, AppError> {
    let base = base_url.trim_end_matches('/');
    // Percent-encode the path segment (identifier may be a URL like https://doi.org/...).
    let encoded = urlencoding::encode(identifier);
    Ok(format!(
        "{base}/works/{encoded}?select={OPENALEX_ROOT_SELECT}"
    ))
}

async fn fetch_references(
    http: &crate::httpfetch::HttpFetcher,
    base_url: &str,
    root_value: &Value,
    options: &PaperGraphOptions,
) -> Result<(Vec<PaperNode>, bool, Option<String>), AppError> {
    let referenced = root_value
        .get("referenced_works")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        });

    let Some(referenced) = referenced else {
        return Ok((
            Vec::new(),
            false,
            Some("referenced_works is empty".to_string()),
        ));
    };

    if referenced.is_empty() {
        return Ok((
            Vec::new(),
            false,
            Some("referenced_works is empty".to_string()),
        ));
    }

    let limit = options.limit;
    let take = referenced.len().min(50);
    let ids: Vec<String> = referenced
        .iter()
        .take(take)
        .map(|s| extract_openalex_id(s))
        .collect();
    let filter = ids.join("|");
    let url = format!(
        "{base}/works?filter=openalex_id:{filter}&per-page={limit}&select={OPENALEX_LIST_SELECT}",
        base = base_url.trim_end_matches('/'),
        limit = options.limit
    );
    let text = http
        .fetch_engine_text(&url)
        .await
        .map_err(|e| AppError::FetchError(format!("references request failed: {e}")))?;
    let resp: OpenAlexWorksResponse = serde_json::from_str(&text)
        .map_err(|e| AppError::FetchError(format!("references JSON parse failed: {e}")))?;

    let raw_count = resp.results.len();
    let mut nodes: Vec<PaperNode> = Vec::new();
    for work in resp.results {
        let value = match serde_json::to_value(&work) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if let Some(node) = parse_work(&value) {
            nodes.push(node);
        }
    }
    let truncated = referenced.len() > raw_count || referenced.len() > limit;
    if nodes.len() > limit {
        nodes.truncate(limit);
    }
    Ok((nodes, truncated, None))
}

async fn fetch_citations(
    http: &crate::httpfetch::HttpFetcher,
    base_url: &str,
    root_id: &str,
    options: &PaperGraphOptions,
) -> Result<(Vec<PaperNode>, bool, Option<String>), AppError> {
    let base = base_url.trim_end_matches('/');
    let url = format!(
        "{base}/works?filter=cites:{root_id}&per-page={limit}&sort=cited_by_count:desc&select={OPENALEX_LIST_SELECT}",
        base = base,
        limit = options.limit
    );
    let text = http
        .fetch_engine_text(&url)
        .await
        .map_err(|e| AppError::FetchError(format!("citations request failed: {e}")))?;
    let resp: OpenAlexWorksResponse = serde_json::from_str(&text)
        .map_err(|e| AppError::FetchError(format!("citations JSON parse failed: {e}")))?;

    let limit = options.limit;
    let raw_count = resp.results.len();
    let mut nodes: Vec<PaperNode> = Vec::new();
    for work in resp.results {
        let value = match serde_json::to_value(&work) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if let Some(node) = parse_work(&value) {
            nodes.push(node);
        }
    }
    let truncated = raw_count > limit;
    if nodes.len() > limit {
        nodes.truncate(limit);
    }
    Ok((nodes, truncated, None))
}

/// Extract the bare OpenAlex id (`W...`) from a full OpenAlex URL or bare id.
fn extract_openalex_id(s: &str) -> String {
    let s = s.trim();
    if let Some(rest) = stripped_prefix_case(s, "https://openalex.org/") {
        return rest.trim().to_string();
    }
    s.to_string()
}

/// Format a [`PaperGraph`] as JSON or Markdown.
pub fn format_paper_graph(graph: &PaperGraph, format: OutputFormat) -> String {
    match format {
        OutputFormat::Json => match serde_json::to_string_pretty(graph) {
            Ok(text) => text,
            Err(_) => r#"{"error":"serialization failed"}"#.to_string(),
        },
        OutputFormat::Markdown => format_paper_graph_markdown(graph),
    }
}

fn format_paper_graph_markdown(graph: &PaperGraph) -> String {
    let mut out = String::new();
    out.push_str("# Paper Graph\n\n");

    out.push_str("## Root\n");
    out.push_str(&format!("- **Title:** {}\n", graph.root.title));
    out.push_str(&format!("- **ID:** {}\n", graph.root.id));
    if let Some(year) = graph.root.year {
        out.push_str(&format!("- **Year:** {year}\n"));
    }
    if !graph.root.authors.is_empty() {
        out.push_str(&format!(
            "- **Authors:** {}\n",
            graph.root.authors.join(", ")
        ));
    }
    if let Some(c) = graph.root.cited_by_count {
        out.push_str(&format!("- **Cited by:** {c}\n"));
    }
    if let Some(doi) = &graph.root.doi {
        out.push_str(&format!("- **DOI:** {doi}\n"));
    }
    if let Some(url) = &graph.root.url {
        out.push_str(&format!("- **URL:** {url}\n"));
    }
    out.push('\n');

    out.push_str(&format!("## References ({})\n", graph.references.len()));
    if graph.references.is_empty() {
        out.push_str("_none_\n");
    } else {
        for (i, node) in graph.references.iter().enumerate() {
            out.push_str(&format!("{}. {}\n", i + 1, node.title));
            out.push_str(&format!("   - ID: {}\n", node.id));
            if let Some(year) = node.year {
                out.push_str(&format!("   - Year: {year}\n"));
            }
            if !node.authors.is_empty() {
                out.push_str(&format!("   - Authors: {}\n", node.authors.join(", ")));
            }
            if let Some(c) = node.cited_by_count {
                out.push_str(&format!("   - Cited by: {c}\n"));
            }
            if let Some(doi) = &node.doi {
                out.push_str(&format!("   - DOI: {doi}\n"));
            }
        }
    }
    out.push('\n');

    out.push_str(&format!("## Citations ({})\n", graph.citations.len()));
    if graph.citations.is_empty() {
        out.push_str("_none_\n");
    } else {
        for (i, node) in graph.citations.iter().enumerate() {
            out.push_str(&format!("{}. {}\n", i + 1, node.title));
            out.push_str(&format!("   - ID: {}\n", node.id));
            if let Some(year) = node.year {
                out.push_str(&format!("   - Year: {year}\n"));
            }
            if !node.authors.is_empty() {
                out.push_str(&format!("   - Authors: {}\n", node.authors.join(", ")));
            }
            if let Some(c) = node.cited_by_count {
                out.push_str(&format!("   - Cited by: {c}\n"));
            }
            if let Some(doi) = &node.doi {
                out.push_str(&format!("   - DOI: {doi}\n"));
            }
        }
    }

    if !graph.warnings.is_empty() {
        out.push('\n');
        out.push_str("## Warnings\n");
        for w in &graph.warnings {
            out.push_str(&format!("- {w}\n"));
        }
    }

    if graph.truncated {
        out.push_str("\n_Results truncated to the requested limit._\n");
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_doi_forms() {
        assert_eq!(
            resolve_identifier("10.1234/foo").unwrap(),
            "https://doi.org/10.1234/foo"
        );
        assert_eq!(
            resolve_identifier("https://doi.org/10.1234/foo").unwrap(),
            "https://doi.org/10.1234/foo"
        );
        assert_eq!(
            resolve_identifier("doi:10.1234/foo").unwrap(),
            "https://doi.org/10.1234/foo"
        );
    }

    #[test]
    fn test_resolve_arxiv_forms() {
        assert_eq!(
            resolve_identifier("2305.12345").unwrap(),
            "https://doi.org/10.48550/arXiv.2305.12345"
        );
        assert_eq!(
            resolve_identifier("2305.12345v2").unwrap(),
            "https://doi.org/10.48550/arXiv.2305.12345"
        );
        assert_eq!(
            resolve_identifier("https://arxiv.org/abs/2305.12345").unwrap(),
            "https://doi.org/10.48550/arXiv.2305.12345"
        );
        assert_eq!(
            resolve_identifier("https://arxiv.org/abs/2305.12345v2").unwrap(),
            "https://doi.org/10.48550/arXiv.2305.12345"
        );
        assert_eq!(
            extract_doi_from_identifier("2305.12345v3").as_deref(),
            Some("10.48550/arXiv.2305.12345")
        );
        assert_eq!(
            extract_doi_from_identifier("https://arxiv.org/abs/2305.12345v3").as_deref(),
            Some("10.48550/arXiv.2305.12345")
        );
    }

    #[test]
    fn test_resolve_openalex_forms() {
        assert_eq!(resolve_identifier("W123456789").unwrap(), "W123456789");
        assert_eq!(
            resolve_identifier("https://openalex.org/W123456789").unwrap(),
            "W123456789"
        );
    }

    #[test]
    fn test_resolve_rejects_unknown() {
        let err = resolve_identifier("not-an-identifier").unwrap_err();
        assert!(
            matches!(err, AppError::ConfigError(_)),
            "expected ConfigError, got {err:?}"
        );
        let err = resolve_identifier("").unwrap_err();
        assert!(
            matches!(err, AppError::ConfigError(_)),
            "expected ConfigError, got {err:?}"
        );
    }

    fn work_fixture() -> Value {
        serde_json::json!({
            "id": "https://openalex.org/W1000000001",
            "doi": "https://doi.org/10.5555/openalex.study.1",
            "display_name": "Memory Safety Without Garbage Collection",
            "publication_year": 2023,
            "authorships": [
                { "author": { "display_name": "Ada Lovelace" } },
                { "author": { "display_name": "Grace Hopper" } },
                { "author": { "display_name": "Alan Kay" } }
            ],
            "cited_by_count": 42,
            "primary_location": {
                "landing_page_url": "https://openalex.org/W1000000001"
            }
        })
    }

    #[test]
    fn test_parse_work_full() {
        let node = parse_work(&work_fixture()).expect("full work parses");
        assert_eq!(node.id, "https://openalex.org/W1000000001");
        assert_eq!(node.title, "Memory Safety Without Garbage Collection");
        assert_eq!(node.doi.as_deref(), Some("10.5555/openalex.study.1"));
        assert_eq!(node.year, Some(2023));
        assert_eq!(
            node.authors,
            vec!["Ada Lovelace", "Grace Hopper", "Alan Kay"]
        );
        assert_eq!(node.cited_by_count, Some(42));
        assert_eq!(
            node.url.as_deref(),
            Some("https://openalex.org/W1000000001")
        );
    }

    #[test]
    fn test_parse_work_minimal() {
        // display_name missing -> falls back to id as title
        let value = serde_json::json!({ "id": "W999" });
        let node = parse_work(&value).expect("minimal work parses");
        assert_eq!(node.id, "W999");
        assert_eq!(node.title, "W999");

        // no id -> None
        let value = serde_json::json!({ "display_name": "Only title" });
        assert!(parse_work(&value).is_none());
    }

    #[test]
    fn test_format_paper_graph_json_shape() {
        let graph = PaperGraph {
            root: PaperNode {
                id: "W1".to_string(),
                title: "Root Title".to_string(),
                doi: Some("10.1/x".to_string()),
                url: Some("https://openalex.org/W1".to_string()),
                year: Some(2023),
                authors: vec!["A".to_string()],
                cited_by_count: Some(5),
            },
            references: vec![PaperNode {
                id: "W2".to_string(),
                title: "Ref Title".to_string(),
                doi: None,
                url: None,
                year: Some(2022),
                authors: vec![],
                cited_by_count: None,
            }],
            citations: Vec::new(),
            source: "openalex".to_string(),
            truncated: false,
            warnings: Vec::new(),
        };
        let text = format_paper_graph(&graph, OutputFormat::Json);
        let parsed: Value = serde_json::from_str(&text).expect("json output parses");
        assert_eq!(parsed["root"]["title"], "Root Title");
        assert_eq!(parsed["references"][0]["title"], "Ref Title");
        assert_eq!(parsed["source"], "openalex");
        assert_eq!(parsed["truncated"], false);
    }

    #[test]
    fn test_format_paper_graph_markdown_sections() {
        let graph = PaperGraph {
            root: PaperNode {
                id: "W1".to_string(),
                title: "Root Title".to_string(),
                doi: None,
                url: None,
                year: None,
                authors: vec![],
                cited_by_count: None,
            },
            references: Vec::new(),
            citations: Vec::new(),
            source: "openalex".to_string(),
            truncated: false,
            warnings: vec!["referenced_works is empty".to_string()],
        };
        let text = format_paper_graph(&graph, OutputFormat::Markdown);
        assert!(text.contains("# Paper Graph"));
        assert!(text.contains("## Root"));
        assert!(text.contains("## References (0)"));
        assert!(text.contains("## Citations (0)"));
        assert!(text.contains("## Warnings"));
        assert!(text.contains("referenced_works is empty"));
    }

    const CROSSREF_WORK_FIXTURE: &str =
        include_str!("../tests/fixtures/paper_graph/crossref_work.json");
    const CROSSREF_QUERY_FIXTURE: &str =
        include_str!("../tests/fixtures/paper_graph/crossref_query.json");
    const SEMANTIC_SCHOLAR_FIXTURE: &str =
        include_str!("../tests/fixtures/paper_graph/semanticscholar_paper.json");

    #[test]
    fn test_parse_crossref_work_full() {
        let value: Value = serde_json::from_str(CROSSREF_WORK_FIXTURE).expect("fixture parses");
        let node = parse_crossref_work(&value).expect("crossref work parses");
        assert_eq!(node.title, "Crossref Fallback Study");
        assert_eq!(node.doi.as_deref(), Some("10.5555/crossref.study.1"));
        assert_eq!(node.id, "10.5555/crossref.study.1");
        assert_eq!(node.year, Some(2021));
        assert_eq!(
            node.authors,
            vec!["Lovelace", "Hopper", "Turing", "Kay", "Liskov"]
        );
        assert_eq!(node.cited_by_count, Some(17));
        assert_eq!(
            node.url.as_deref(),
            Some("https://doi.org/10.5555/crossref.study.1")
        );
    }

    #[test]
    fn test_parse_crossref_work_query_envelope() {
        let value: Value = serde_json::from_str(CROSSREF_QUERY_FIXTURE).expect("fixture parses");
        let node = parse_crossref_work(&value).expect("crossref query item parses");
        assert_eq!(node.title, "Crossref Title Search Study");
        assert_eq!(node.doi.as_deref(), Some("10.5555/crossref.title.1"));
        assert_eq!(node.year, Some(2019));
        assert_eq!(node.authors, vec!["Ritchie"]);
        assert_eq!(node.cited_by_count, Some(3));
    }

    #[test]
    fn test_parse_crossref_work_minimal() {
        let value = serde_json::json!({ "DOI": "10.1/x" });
        let node = parse_crossref_work(&value).expect("minimal crossref work parses");
        assert_eq!(node.id, "10.1/x");
        assert_eq!(node.title, "10.1/x");
        assert_eq!(node.year, None);
        assert!(node.authors.is_empty());
        assert_eq!(node.cited_by_count, None);

        let value = serde_json::json!({ "title": ["Only A Title"] });
        let node = parse_crossref_work(&value).expect("title-only crossref work parses");
        assert_eq!(node.title, "Only A Title");
        assert_eq!(node.doi, None);

        assert!(parse_crossref_work(&serde_json::json!({})).is_none());
        assert!(parse_crossref_work(&serde_json::json!({ "message": { "items": [] } })).is_none());
    }

    #[test]
    fn test_parse_semantic_scholar_refs_citations() {
        let value: Value = serde_json::from_str(SEMANTIC_SCHOLAR_FIXTURE).expect("fixture parses");
        let (refs, citations, truncated) = parse_semantic_scholar_refs_citations(&value, 20);
        assert!(!truncated);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].title, "Semantic Reference One");
        assert_eq!(refs[0].id, "ref111");
        assert_eq!(refs[0].doi.as_deref(), Some("10.5555/ref.1"));
        assert_eq!(refs[0].year, Some(2020));
        assert_eq!(refs[0].authors, vec!["Ref Author One"]);
        assert_eq!(
            refs[0].url.as_deref(),
            Some("https://www.semanticscholar.org/paper/ref111")
        );
        assert_eq!(refs[1].title, "Semantic Reference Two");
        assert_eq!(citations.len(), 1);
        assert_eq!(citations[0].title, "Semantic Citation One");
        assert_eq!(citations[0].doi.as_deref(), Some("10.5555/cite.1"));

        let (refs, _, truncated) = parse_semantic_scholar_refs_citations(&value, 1);
        assert_eq!(refs.len(), 1);
        assert!(truncated);
    }

    fn test_http_fetcher() -> crate::httpfetch::HttpFetcher {
        let mut config = crate::config::AppConfig::default();
        config.safety.allow_private_hosts = true;
        crate::httpfetch::HttpFetcher::from_config(&config).expect("http fetcher builds")
    }

    fn spawn_loopback<F>(handler: F) -> String
    where
        F: Fn(&str) -> (u16, String) + Send + 'static,
    {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body) = handler(path);
                let status_text = if status == 200 { "OK" } else { "Not Found" };
                let response = format!(
                    "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://{addr}")
    }

    fn not_found(_path: &str) -> (u16, String) {
        (404, String::new())
    }

    fn paper_config(openalex: String, crossref: String, semanticscholar: String) -> PaperConfig {
        PaperConfig {
            openalex_base_url: openalex,
            crossref_base_url: crossref,
            semanticscholar_base_url: semanticscholar,
        }
    }

    #[test]
    fn test_openalex_select_covers_parser_fields() {
        // Root select must include referenced_works (read from the root
        // payload by fetch_references); list select must include every
        // other field parse_work reads.
        for field in [
            "id",
            "doi",
            "display_name",
            "title",
            "publication_year",
            "cited_by_count",
            "authorships",
            "primary_location",
            "referenced_works",
        ] {
            assert!(
                OPENALEX_ROOT_SELECT.split(',').any(|f| f == field),
                "root select missing {field}"
            );
        }
        for field in OPENALEX_LIST_SELECT.split(',') {
            assert!(
                OPENALEX_ROOT_SELECT.split(',').any(|f| f == field),
                "list select field {field} not in root select"
            );
        }
        let url = build_work_url("https://api.openalex.org", "W1").expect("url builds");
        assert!(
            url.contains(&format!("select={OPENALEX_ROOT_SELECT}")),
            "url: {url}"
        );
    }

    #[tokio::test]
    async fn test_openalex_success_unchanged_no_fallback() {
        let seen_paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_for_handler = std::sync::Arc::clone(&seen_paths);
        let openalex = spawn_loopback(move |path| {
            seen_for_handler
                .lock()
                .expect("paths lock")
                .push(path.to_string());
            if path.starts_with("/works/W9000000001?select=") {
                let body = serde_json::json!({
                    "id": "W9000000001",
                    "doi": "https://doi.org/10.5555/openalex.study.9",
                    "display_name": "OpenAlex Root",
                    "publication_year": 2021,
                    "authorships": [{ "author": { "display_name": "Ada Lovelace" } }],
                    "cited_by_count": 9,
                    "referenced_works": ["https://openalex.org/W2000000002"]
                });
                (200, body.to_string())
            } else if path.starts_with("/works?filter=openalex_id:W2000000002") {
                let body = serde_json::json!({
                    "results": [{
                        "id": "https://openalex.org/W2000000002",
                        "display_name": "OpenAlex Reference",
                        "publication_year": 2020
                    }]
                });
                (200, body.to_string())
            } else if path.starts_with("/works?filter=cites:W9000000001") {
                let body = serde_json::json!({
                    "results": [{
                        "id": "https://openalex.org/W3000000003",
                        "display_name": "OpenAlex Citation",
                        "publication_year": 2022
                    }]
                });
                (200, body.to_string())
            } else {
                not_found(path)
            }
        });
        let crossref = spawn_loopback(not_found);
        let semanticscholar = spawn_loopback(not_found);
        let config = paper_config(openalex, crossref, semanticscholar);
        let http = test_http_fetcher();

        let graph = fetch_paper_graph_with_config(
            &http,
            &config,
            "W9000000001",
            Direction::Both,
            &PaperGraphOptions { limit: 20 },
        )
        .await
        .expect("openalex graph succeeds");

        assert_eq!(graph.source, "openalex");
        assert_eq!(graph.root.title, "OpenAlex Root");
        assert_eq!(graph.references.len(), 1);
        assert_eq!(graph.references[0].title, "OpenAlex Reference");
        assert_eq!(graph.citations.len(), 1);
        assert_eq!(graph.citations[0].title, "OpenAlex Citation");
        assert!(graph.warnings.is_empty(), "warnings: {:?}", graph.warnings);
    }

    #[tokio::test]
    async fn test_semantic_scholar_fallback_fills_empty_openalex_sides() {
        let openalex = spawn_loopback(|path| {
            if path.starts_with("/works/W9000000001?select=") {
                let body = serde_json::json!({
                    "id": "W9000000001",
                    "doi": "https://doi.org/10.5555/crossref.study.1",
                    "display_name": "OpenAlex Root",
                    "publication_year": 2021,
                    "referenced_works": []
                });
                (200, body.to_string())
            } else if path.starts_with("/works?filter=cites:W9000000001") {
                (200, r#"{"results":[]}"#.to_string())
            } else {
                not_found(path)
            }
        });
        let crossref = spawn_loopback(not_found);
        let semanticscholar = spawn_loopback(|path| {
            if path.starts_with("/paper/DOI%3A10.5555%2Fcrossref.study.1") {
                (200, SEMANTIC_SCHOLAR_FIXTURE.to_string())
            } else {
                not_found(path)
            }
        });
        let config = paper_config(openalex, crossref, semanticscholar);
        let http = test_http_fetcher();

        let graph = fetch_paper_graph_with_config(
            &http,
            &config,
            "W9000000001",
            Direction::Both,
            &PaperGraphOptions { limit: 20 },
        )
        .await
        .expect("graph succeeds via semantic scholar fallback");

        assert_eq!(graph.source, "openalex");
        assert_eq!(graph.references.len(), 2);
        assert_eq!(graph.references[0].title, "Semantic Reference One");
        assert_eq!(graph.references[1].title, "Semantic Reference Two");
        assert_eq!(graph.citations.len(), 1);
        assert_eq!(graph.citations[0].title, "Semantic Citation One");
        assert!(
            graph
                .warnings
                .iter()
                .any(|w| w.contains("Semantic Scholar")),
            "warnings: {:?}",
            graph.warnings
        );
        assert!(
            !graph
                .warnings
                .iter()
                .any(|w| w.contains("referenced_works is empty")),
            "warnings: {:?}",
            graph.warnings
        );
    }

    #[tokio::test]
    async fn test_semantic_scholar_still_empty_keeps_openalex_warning() {
        let openalex = spawn_loopback(|path| {
            if path.starts_with("/works/W9000000001?select=") {
                let body = serde_json::json!({
                    "id": "W9000000001",
                    "display_name": "OpenAlex Root",
                    "publication_year": 2021,
                    "referenced_works": []
                });
                (200, body.to_string())
            } else {
                not_found(path)
            }
        });
        let crossref = spawn_loopback(not_found);
        let semanticscholar = spawn_loopback(|_path| {
            (
                200,
                r#"{"paperId":"s2root123","title":"OpenAlex Root","references":[]}"#.to_string(),
            )
        });
        let config = paper_config(openalex, crossref, semanticscholar);
        let http = test_http_fetcher();

        let graph = fetch_paper_graph_with_config(
            &http,
            &config,
            "W9000000001",
            Direction::References,
            &PaperGraphOptions { limit: 20 },
        )
        .await
        .expect("graph succeeds with empty references");

        assert_eq!(graph.source, "openalex");
        assert!(graph.references.is_empty());
        assert!(
            graph
                .warnings
                .iter()
                .any(|w| w == "referenced_works is empty"),
            "warnings: {:?}",
            graph.warnings
        );
    }

    #[tokio::test]
    async fn test_crossref_fallback_root_by_doi() {
        let openalex = spawn_loopback(not_found);
        let crossref = spawn_loopback(|path| {
            if path.starts_with("/works/10.5555%2Fcrossref.study.1") {
                (200, CROSSREF_WORK_FIXTURE.to_string())
            } else {
                not_found(path)
            }
        });
        let semanticscholar = spawn_loopback(|path| {
            if path.starts_with("/paper/") {
                (200, SEMANTIC_SCHOLAR_FIXTURE.to_string())
            } else {
                not_found(path)
            }
        });
        let config = paper_config(openalex, crossref, semanticscholar);
        let http = test_http_fetcher();

        let graph = fetch_paper_graph_with_config(
            &http,
            &config,
            "https://doi.org/10.5555/crossref.study.1",
            Direction::Both,
            &PaperGraphOptions { limit: 20 },
        )
        .await
        .expect("graph succeeds via crossref fallback");

        assert_eq!(graph.source, "crossref");
        assert_eq!(graph.root.title, "Crossref Fallback Study");
        assert_eq!(graph.root.doi.as_deref(), Some("10.5555/crossref.study.1"));
        assert_eq!(graph.root.year, Some(2021));
        assert_eq!(graph.root.authors.len(), 5);
        assert_eq!(graph.root.cited_by_count, Some(17));
        assert_eq!(graph.references.len(), 2);
        assert_eq!(graph.references[0].title, "Semantic Reference One");
        assert_eq!(graph.citations.len(), 1);
        assert!(
            graph.warnings.iter().any(|w| w.contains("Crossref")),
            "warnings: {:?}",
            graph.warnings
        );
    }

    #[tokio::test]
    async fn test_crossref_fallback_root_by_title_query() {
        let openalex = spawn_loopback(not_found);
        let crossref = spawn_loopback(|path| {
            if path.starts_with("/works?query.title=") && path.contains("rows=1") {
                (200, CROSSREF_QUERY_FIXTURE.to_string())
            } else {
                not_found(path)
            }
        });
        let semanticscholar = spawn_loopback(|path| {
            if path.starts_with("/paper/") {
                (200, SEMANTIC_SCHOLAR_FIXTURE.to_string())
            } else {
                not_found(path)
            }
        });
        let config = paper_config(openalex, crossref, semanticscholar);
        let http = test_http_fetcher();

        let graph = fetch_paper_graph_with_config(
            &http,
            &config,
            "Crossref Title Search Study",
            Direction::References,
            &PaperGraphOptions { limit: 20 },
        )
        .await
        .expect("graph succeeds via crossref title fallback");

        assert_eq!(graph.source, "crossref");
        assert_eq!(graph.root.title, "Crossref Title Search Study");
        assert_eq!(graph.root.doi.as_deref(), Some("10.5555/crossref.title.1"));
        assert_eq!(graph.root.year, Some(2019));
        assert_eq!(graph.root.authors, vec!["Ritchie"]);
        assert_eq!(graph.references.len(), 2);
        assert!(
            graph.warnings.iter().any(|w| w.contains("Crossref")),
            "warnings: {:?}",
            graph.warnings
        );
    }

    #[tokio::test]
    async fn test_openalex_w_id_root_failure_never_calls_crossref() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let crossref_calls = std::sync::Arc::new(AtomicUsize::new(0));
        let crossref_calls_for_handler = std::sync::Arc::clone(&crossref_calls);
        let openalex = spawn_loopback(not_found);
        let crossref = spawn_loopback(move |_path| {
            crossref_calls_for_handler.fetch_add(1, Ordering::SeqCst);
            (200, CROSSREF_WORK_FIXTURE.to_string())
        });
        let semanticscholar = spawn_loopback(not_found);
        let config = paper_config(openalex, crossref, semanticscholar);
        let http = test_http_fetcher();

        for identifier in ["W1111111111", "https://openalex.org/W2222222222"] {
            let result = fetch_paper_graph_with_config(
                &http,
                &config,
                identifier,
                Direction::References,
                &PaperGraphOptions { limit: 10 },
            )
            .await;
            match result {
                Err(AppError::FetchError(message)) => {
                    assert!(
                        message.contains("OpenAlex root lookup failed"),
                        "identifier {identifier}: {message}"
                    );
                }
                other => panic!("identifier {identifier}: expected FetchError, got {other:?}"),
            }
        }
        assert_eq!(
            crossref_calls.load(Ordering::SeqCst),
            0,
            "Crossref must not be searched by an OpenAlex W-id title fallback"
        );
    }

    async fn referenced_scenario_graph(referenced_count: usize, limit: usize) -> PaperGraph {
        let referenced: Vec<String> = (0..referenced_count)
            .map(|i| format!("https://openalex.org/W200000{i:04}"))
            .collect();
        let referenced_for_root = referenced.clone();
        let referenced_for_refs = referenced.clone();
        let openalex = spawn_loopback(move |path| {
            if path.starts_with("/works/W9000000001?select=") {
                let body = serde_json::json!({
                    "id": "W9000000001",
                    "display_name": "OpenAlex Root",
                    "publication_year": 2021,
                    "referenced_works": referenced_for_root
                });
                (200, body.to_string())
            } else if path.starts_with("/works?filter=openalex_id:") {
                let per_page = path
                    .split("per-page=")
                    .nth(1)
                    .and_then(|s| s.split('&').next())
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(limit);
                let count = per_page.min(referenced_for_refs.len());
                let results: Vec<Value> = (0..count)
                    .map(|i| {
                        serde_json::json!({
                            "id": format!("https://openalex.org/W200000{i:04}"),
                            "display_name": format!("Reference {i}"),
                            "publication_year": 2020
                        })
                    })
                    .collect();
                (200, serde_json::json!({ "results": results }).to_string())
            } else {
                not_found(path)
            }
        });
        let crossref = spawn_loopback(not_found);
        let semanticscholar = spawn_loopback(not_found);
        let config = paper_config(openalex, crossref, semanticscholar);
        let http = test_http_fetcher();
        fetch_paper_graph_with_config(
            &http,
            &config,
            "W9000000001",
            Direction::References,
            &PaperGraphOptions { limit },
        )
        .await
        .expect("references scenario succeeds")
    }

    #[tokio::test]
    async fn test_fetch_references_truncated_when_referenced_exceeds_raw_returned() {
        let graph = referenced_scenario_graph(20, 10).await;
        assert_eq!(graph.references.len(), 10);
        assert!(
            graph.truncated,
            "20 referenced works with limit 10 must be truncated"
        );

        let graph = referenced_scenario_graph(5, 10).await;
        assert_eq!(graph.references.len(), 5);
        assert!(
            !graph.truncated,
            "5 referenced works with limit 10 must not be truncated"
        );
    }
}
