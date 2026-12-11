//! PubMed search engine implementation.
//! Uses the NCBI E-utilities two-step flow: `esearch` resolves a query to PMIDs,
//! then `esummary` returns document summaries for those PMIDs.

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::{Engine, SearchResult, engine_parse_error};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use chrono::{DateTime, NaiveDate, Utc};
use futures::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

const EUTILS_BASE: &str = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils";

/// PubMed biomedical literature search using the E-utilities API.
#[derive(Debug, Clone)]
pub struct PubMedEngine {
    fetcher: Arc<HttpFetcher>,
}

impl PubMedEngine {
    /// Create a new PubMed engine with the given HTTP fetcher.
    pub fn new(fetcher: Arc<HttpFetcher>) -> Self {
        Self { fetcher }
    }
}

/// Collapse runs of whitespace into single spaces and trim the ends.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Non-empty, whitespace-collapsed string value of a JSON field.
fn string_field(value: &Value, field: &str) -> Option<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(collapse_whitespace)
        .filter(|text| !text.is_empty())
}

/// Extract PMIDs from an `esearch` JSON response.
///
/// `Err` on malformed JSON or a missing/non-array `esearchresult.idlist`;
/// a well-formed empty `idlist` is `Ok(vec![])` (a genuine no-results
/// answer, so `search` skips the summary step).
fn parse_esearch_ids(payload: &str) -> Result<Vec<String>, AppError> {
    let value: Value = serde_json::from_str(payload)
        .map_err(|e| engine_parse_error("pubmed", format!("invalid esearch JSON: {e}")))?;
    let ids = value
        .get("esearchresult")
        .and_then(|result| result.get("idlist"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            engine_parse_error("pubmed", "missing esearchresult.idlist array in response")
        })?;

    Ok(ids
        .iter()
        .filter_map(|id| match id {
            Value::String(text) => Some(text.trim().to_string()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .filter(|id| !id.is_empty())
        .collect())
}

/// Build the `esummary` request URL for a list of PMIDs.
fn esummary_url(ids: &[String]) -> String {
    format!(
        "{EUTILS_BASE}/esummary.fcgi?db=pubmed&id={}&retmode=json",
        ids.join(",")
    )
}

/// First two author names (`authors[].name`).
fn author_names(item: &Value) -> Vec<String> {
    item.get("authors")
        .and_then(Value::as_array)
        .map(|authors| {
            authors
                .iter()
                .filter_map(|author| author.get("name").and_then(Value::as_str))
                .map(collapse_whitespace)
                .filter(|name| !name.is_empty())
                .take(2)
                .collect()
        })
        .unwrap_or_default()
}

/// Compose `journal · authors · pubdate` from an esummary document.
fn summary_snippet(item: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(journal) =
        string_field(item, "fulljournalname").or_else(|| string_field(item, "source"))
    {
        parts.push(journal);
    }

    let authors = author_names(item);
    if !authors.is_empty() {
        parts.push(authors.join(", "));
    }

    if let Some(pubdate) = string_field(item, "pubdate") {
        parts.push(pubdate);
    }

    parts.join(" · ")
}

/// Map an English three-letter month abbreviation to its number.
fn month_number(token: &str) -> Option<u32> {
    let month = match token.to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    Some(month)
}

/// Best-effort `pubdate` parsing for `YYYY`, `YYYY Mon` and `YYYY Mon DD`.
fn parse_pubdate(value: &str) -> Option<DateTime<Utc>> {
    let mut tokens = value.split_whitespace();
    let year = tokens.next()?.parse::<i32>().ok()?;
    let month = tokens.next().and_then(month_number).unwrap_or(1);
    let day = tokens
        .next()
        .and_then(|token| token.parse::<u32>().ok())
        .unwrap_or(1);

    if let Some(date) = NaiveDate::from_ymd_opt(year, month, day) {
        return date.and_hms_opt(0, 0, 0).map(|datetime| datetime.and_utc());
    }

    NaiveDate::from_ymd_opt(year, month, 1)
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|datetime| datetime.and_utc())
}

impl Engine for PubMedEngine {
    fn name(&self) -> &str {
        "pubmed"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Academic]
    }

    fn description(&self) -> &str {
        "PubMed biomedical literature search (E-utilities)"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        let retmax = max_results.clamp(1, 100);
        format!(
            "{EUTILS_BASE}/esearch.fcgi?db=pubmed&term={}&retmode=json&retmax={}&sort=relevance",
            urlencoding::encode(query),
            retmax
        )
    }

    fn parse(&self, payload: &str) -> Result<Vec<SearchResult>, AppError> {
        // Ok(empty) only for a well-formed `result` object carrying no
        // entries (empty/absent uids). Malformed JSON, a missing/non-object
        // `result`, or a present-but-non-array `uids` is Err.
        let value: Value = serde_json::from_str(payload)
            .map_err(|e| engine_parse_error(self.name(), format!("invalid JSON: {e}")))?;
        let result = value
            .get("result")
            .and_then(Value::as_object)
            .ok_or_else(|| engine_parse_error(self.name(), "missing result object in response"))?;

        let uids: Vec<String> = match result.get("uids") {
            Some(uids_value) => {
                let uids_arr = uids_value.as_array().ok_or_else(|| {
                    engine_parse_error(self.name(), "result.uids is not an array")
                })?;
                uids_arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            }
            None => result
                .iter()
                .filter(|(key, value)| key.as_str() != "uids" && value.is_object())
                .map(|(key, _)| key.clone())
                .collect(),
        };

        let mut results = Vec::new();
        for uid in uids {
            let uid = uid.trim();
            if uid.is_empty() {
                continue;
            }
            let Some(item) = result.get(uid).filter(|item| item.is_object()) else {
                continue;
            };
            let Some(title) = string_field(item, "title") else {
                continue;
            };

            let published = string_field(item, "pubdate").and_then(|date| parse_pubdate(&date));

            results.push(SearchResult {
                title,
                url: format!(
                    "https://pubmed.ncbi.nlm.nih.gov/{}/",
                    urlencoding::encode(uid)
                ),
                snippet: summary_snippet(item),
                engine: self.name().to_string(),
                rank: results.len() + 1,
                category: Some(SearchCategory::Academic),
                published,
            });
        }

        Ok(results)
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
        filters: Option<&'a SearchFilters>,
    ) -> BoxFuture<'a, Result<Vec<SearchResult>, AppError>> {
        Box::pin(async move {
            let search_url = self.build_url(query, max_results, filters);
            let search_response = self.fetcher.fetch_engine_text(&search_url).await?;
            let ids = parse_esearch_ids(&search_response)?;
            if ids.is_empty() {
                return Ok(Vec::new());
            }

            let summary_url = esummary_url(&ids);
            let summary_response = self.fetcher.fetch_engine_text(&summary_url).await?;
            let mut results = self.parse(&summary_response)?;
            results.truncate(max_results);
            Ok(results)
        })
    }

    fn is_available(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use reqwest::Client;

    fn test_engine() -> PubMedEngine {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        let fetcher = Arc::new(HttpFetcher::new(client, &AppConfig::default()));
        PubMedEngine::new(fetcher)
    }

    fn utc_midnight(year: i32, month: u32, day: u32) -> DateTime<Utc> {
        NaiveDate::from_ymd_opt(year, month, day)
            .expect("valid date")
            .and_hms_opt(0, 0, 0)
            .expect("valid time")
            .and_utc()
    }

    #[test]
    fn test_parse_pubmed_summary_fixture() {
        let engine = test_engine();
        let payload = include_str!("../../tests/fixtures/pubmed/esummary.json");
        let results = engine
            .parse(payload)
            .expect("structurally valid payload parses");

        assert!(
            results.len() >= 3,
            "expected at least 3 results, got {}",
            results.len()
        );

        for (index, result) in results.iter().enumerate() {
            assert!(!result.title.is_empty(), "title should not be empty");
            assert!(!result.url.is_empty(), "url should not be empty");
            assert!(!result.snippet.is_empty(), "snippet should not be empty");
            assert_eq!(result.engine, "pubmed");
            assert_eq!(result.rank, index + 1);
            assert_eq!(result.category, Some(SearchCategory::Academic));
        }

        assert_eq!(results[0].title, "Borrow Checking in Practice");
        assert_eq!(results[0].url, "https://pubmed.ncbi.nlm.nih.gov/39000001/");
        assert!(results[0].snippet.contains("Journal of Biomedical Systems"));
        assert!(results[0].snippet.contains("Lovelace A"));
        assert!(results[0].snippet.contains("Hopper G"));
        assert!(results[0].snippet.contains("2023 Jun 14"));
        assert!(
            !results[0].snippet.contains("Kay A"),
            "only the first two authors should be included"
        );
        assert_eq!(results[0].published, Some(utc_midnight(2023, 6, 14)));

        assert_eq!(results[1].url, "https://pubmed.ncbi.nlm.nih.gov/39000002/");
        assert!(results[1].snippet.contains("J Cardiovasc Res"));
        assert!(results[1].snippet.contains("Liskov B"));
        assert!(results[1].snippet.contains("2022 Nov"));
        assert_eq!(results[1].published, Some(utc_midnight(2022, 11, 1)));

        assert_eq!(results[2].url, "https://pubmed.ncbi.nlm.nih.gov/39000003/");
        assert!(results[2].snippet.contains("Annals of Synthetic Medicine"));
        assert!(results[2].snippet.contains("2021"));
        assert_eq!(results[2].published, Some(utc_midnight(2021, 1, 1)));
    }

    #[test]
    fn test_parse_pubmed_empty_response() {
        let engine = test_engine();
        // A well-formed `result` object with no entries is Ok(empty);
        // a missing/non-object `result` is Err.
        for payload in ["{\"result\":{\"uids\":[]}}", "{\"result\":{}}"] {
            assert!(
                engine
                    .parse(payload)
                    .expect("valid empty result parses")
                    .is_empty(),
                "payload {payload:?}"
            );
        }
        for payload in ["", "{}", "[]", "{\"result\":[]}"] {
            let err = engine.parse(payload).expect_err("payload must be Err");
            assert!(
                matches!(&err, AppError::EngineError { engine, .. } if engine.as_str() == "pubmed"),
                "payload {payload:?} must name the pubmed engine, got {err:?}"
            );
        }
    }

    #[test]
    fn test_build_url_pubmed_encodes_query() {
        let engine = test_engine();
        let url = engine.build_url("rust programming", 5, None);
        assert!(url.contains("eutils.ncbi.nlm.nih.gov/entrez/eutils/esearch.fcgi"));
        assert!(url.contains("db=pubmed"));
        assert!(url.contains("term=rust%20programming"));
        assert!(url.contains("retmode=json"));
        assert!(url.contains("retmax=5"));
        assert!(url.contains("sort=relevance"));
    }

    #[test]
    fn test_parse_pubmed_malformed() {
        let engine = test_engine();
        assert!(engine.parse("{\"result\":").is_err());
        // A present-but-non-array uids is a broken structure, not empty.
        assert!(engine.parse("{\"result\":{\"uids\":\"nope\"}}").is_err());

        let partial = engine
            .parse("{\"result\":{\"123\":{\"title\":\"Recovered\"}}}")
            .expect("structurally valid payload parses");
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].title, "Recovered");
        assert_eq!(partial[0].url, "https://pubmed.ncbi.nlm.nih.gov/123/");
        assert!(partial[0].snippet.is_empty());
        assert!(partial[0].published.is_none());

        let bad_date = engine
            .parse("{\"result\":{\"7\":{\"title\":\"X\",\"pubdate\":\"unknown\"}}}")
            .expect("structurally valid payload parses");
        assert_eq!(bad_date.len(), 1);
        assert!(bad_date[0].published.is_none());
    }

    #[test]
    fn test_parse_esearch_ids() {
        let payload = include_str!("../../tests/fixtures/pubmed/esearch.json");
        assert_eq!(
            parse_esearch_ids(payload).expect("fixture parses"),
            vec![
                "39000001".to_string(),
                "39000002".to_string(),
                "39000003".to_string()
            ]
        );

        // Malformed JSON or a missing/non-array idlist is Err; a valid
        // empty idlist is Ok(vec![]) so search returns Ok(empty).
        assert!(parse_esearch_ids("").is_err());
        assert!(parse_esearch_ids("{}").is_err());
        assert!(parse_esearch_ids("{\"esearchresult\":{}}").is_err());
        assert!(parse_esearch_ids("{\"esearchresult\":{\"idlist\":\"nope\"}}").is_err());
        assert!(
            parse_esearch_ids("{\"esearchresult\":{\"idlist\":[]}}")
                .expect("valid empty idlist parses")
                .is_empty()
        );
        assert_eq!(
            parse_esearch_ids("{\"esearchresult\":{\"idlist\":[39000001,\" 39000002 \",7]}}")
                .expect("mixed id types parse"),
            vec![
                "39000001".to_string(),
                "39000002".to_string(),
                "7".to_string()
            ]
        );
    }

    #[test]
    fn test_esummary_url_joins_ids() {
        let url = esummary_url(&["1".to_string(), "2".to_string(), "3".to_string()]);
        assert!(url.contains("eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi"));
        assert!(url.contains("db=pubmed"));
        assert!(url.contains("id=1,2,3"));
        assert!(url.contains("retmode=json"));

        let empty = esummary_url(&[]);
        assert!(empty.contains("id=&retmode=json"));
    }
}
