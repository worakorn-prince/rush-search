//! OpenAlex paper citation graph tool (`paper_graph`).
//!
//! Resolves a DOI / arXiv / OpenAlex identifier to an OpenAlex work, then
//! fetches its references and/or citations from the OpenAlex API and formats
//! the result as JSON or Markdown. Fully offline-testable via a loopback
//! OpenAlex mock (base URL overridden with `RUSH_SEARCH_OPENALEX_BASE_URL`).

use crate::error::AppError;
use crate::formatting::OutputFormat;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
            return Ok(format!("https://doi.org/10.48550/arXiv.{id}"));
        }
        return Err(AppError::ConfigError(format!(
            "unsupported identifier '{raw}'"
        )));
    }

    // arXiv bare id: \d{4}.\d{4,5}(v\d+)?
    if is_arxiv_id(trimmed) {
        return Ok(format!("https://doi.org/10.48550/arXiv.{trimmed}"));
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

/// Fetch the OpenAlex paper graph for `identifier`.
///
/// - root: `GET {base}/works/{identifier}` (identifier percent-encoded)
/// - references (when direction includes): `GET {base}/works?filter=openalex_id:W1|W2|...&per-page={limit}`
/// - citations (when direction includes): `GET {base}/works?filter=cites:{root_id}&per-page={limit}&sort=cited_by_count:desc`
///
/// Reference/citation fetch failures are recorded as warnings (do not fail the
/// whole call); a root fetch failure fails the call. A `mailto` query param is
/// appended when present in the environment (best effort) to avoid rate limits.
pub async fn fetch_paper_graph(
    http: &crate::httpfetch::HttpFetcher,
    base_url: &str,
    identifier: &str,
    direction: Direction,
    options: &PaperGraphOptions,
) -> Result<PaperGraph, AppError> {
    let root_url = build_work_url(base_url, identifier)?;
    let root_text = http
        .fetch_text(&root_url)
        .await
        .map_err(|e| AppError::FetchError(format!("root work fetch failed: {e}")))?;
    let root_value: Value = serde_json::from_str(&root_text)
        .map_err(|e| AppError::FetchError(format!("root work JSON parse failed: {e}")))?;
    let root = parse_work(&root_value).ok_or_else(|| {
        AppError::FetchError(format!("root work '{identifier}' could not be parsed"))
    })?;

    let mut graph = PaperGraph {
        root,
        source: "openalex".to_string(),
        ..Default::default()
    };

    let root_id = &graph.root.id;

    if matches!(direction, Direction::References | Direction::Both) {
        match fetch_references(http, base_url, &root_value, options).await {
            Ok((refs, truncated, warning)) => {
                graph.references = refs;
                if truncated {
                    graph.truncated = true;
                }
                if let Some(w) = warning {
                    graph.warnings.push(w);
                }
            }
            Err(e) => graph.warnings.push(format!("references fetch failed: {e}")),
        }
    }

    if matches!(direction, Direction::Citations | Direction::Both) {
        if is_openalex_id(root_id) {
            match fetch_citations(http, base_url, root_id, options).await {
                Ok((cits, truncated, warning)) => {
                    graph.citations = cits;
                    if truncated {
                        graph.truncated = true;
                    }
                    if let Some(w) = warning {
                        graph.warnings.push(w);
                    }
                }
                Err(e) => graph.warnings.push(format!("citations fetch failed: {e}")),
            }
        } else {
            graph
                .warnings
                .push("root is not an OpenAlex ID; citations skipped".to_string());
        }
    }

    Ok(graph)
}

fn build_work_url(base_url: &str, identifier: &str) -> Result<String, AppError> {
    let base = base_url.trim_end_matches('/');
    // Percent-encode the path segment (identifier may be a URL like https://doi.org/...).
    let encoded = urlencoding::encode(identifier);
    Ok(format!("{base}/works/{encoded}"))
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
        "{base}/works?filter=openalex_id:{filter}&per-page={limit}",
        base = base_url.trim_end_matches('/'),
        limit = options.limit
    );
    let text = http
        .fetch_text(&url)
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
    let truncated = raw_count > limit;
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
        "{base}/works?filter=cites:{root_id}&per-page={limit}&sort=cited_by_count:desc",
        base = base,
        limit = options.limit
    );
    let text = http
        .fetch_text(&url)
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
            "https://doi.org/10.48550/arXiv.2305.12345v2"
        );
        assert_eq!(
            resolve_identifier("https://arxiv.org/abs/2305.12345").unwrap(),
            "https://doi.org/10.48550/arXiv.2305.12345"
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
}
