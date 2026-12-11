//! Content comparison across several fetched pages.
//!
//! The module separates fetching from computation: [`compare`] fetches the
//! pages with [`Fetcher::fetch_batch_with_limit`], while [`compare_pages`] works
//! on already-fetched results so it can be unit-tested without HTTP.
//!
//! Tokenization uses [`crate::thai::word_tokens`] (lowercase; Thai runs are
//! dictionary-segmented so unspaced Thai sentences split into words, other
//! text splits on non-alphanumeric characters), drops tokens shorter than
//! two characters, and then removes a small English + Thai stopword list.
//! `words` counts the tokens *before* the stopword filter; similarity,
//! shared and unique terms use the filtered set.

use crate::fetcher::{FetchedPage, Fetcher};
use crate::formatting::{OutputFormat, estimate_tokens};
use crate::thai::word_tokens;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};

/// Maximum number of shared terms reported.
const SHARED_TERM_LIMIT: usize = 20;
/// Maximum number of unique terms reported per page.
const UNIQUE_TERM_LIMIT: usize = 10;
/// Minimum token length (in characters) kept by the tokenizer.
const MIN_TOKEN_CHARS: usize = 2;

/// Words ignored when computing similarity, shared and unique terms.
const STOPWORDS: &[&str] = &[
    // English
    "the",
    "and",
    "for",
    "with",
    "that",
    "this",
    "from",
    "are",
    "was",
    "were",
    "have",
    "has",
    "had",
    "not",
    "you",
    "your",
    "can",
    "will",
    "would",
    "should",
    "could",
    "but",
    "they",
    "them",
    "their",
    "there",
    "here",
    "what",
    "when",
    "where",
    "which",
    "who",
    "whom",
    "its",
    "it's",
    "our",
    "out",
    "about",
    "into",
    "than",
    "then",
    "also",
    "been",
    "being",
    "does",
    "did",
    "doing",
    "more",
    "most",
    "some",
    "any",
    "all",
    "one",
    "two",
    "how",
    "why",
    "use",
    "using",
    "used",
    // Thai
    "และ",
    "หรือ",
    "ที่",
    "การ",
    "ความ",
    "เป็น",
    "ใน",
    "ของ",
    "ให้",
    "ได้",
    "มี",
    "ไม่",
    "จะ",
    "กับ",
    "จาก",
    "โดย",
    "นี้",
    "นั้น",
    "แต่",
    "ก็",
    "การที่",
    "ซึ่ง",
    "อย่าง",
    "เพื่อ",
    "เมื่อ",
    "เพราะ",
    "ถ้า",
    "จึง",
    "ต้อง",
    "อาจ",
    "ส่วน",
    "นัก",
    "ครับ",
    "ค่ะ",
];

/// Options controlling a comparison run.
#[derive(Debug, Clone, Default)]
pub struct CompareOptions {
    /// Optional per-page character limit passed to the fetcher.
    pub max_chars: Option<usize>,
}

/// Summary of one fetched (or failed) page.
#[derive(Debug, Clone, Serialize)]
pub struct ComparedPage {
    /// Page URL.
    pub url: String,
    /// Extracted title, when available.
    pub title: Option<String>,
    /// Response content type, when the page was fetched.
    pub content_type: Option<String>,
    /// Number of characters in the extracted content.
    pub chars: usize,
    /// Number of tokens before the stopword filter.
    pub words: usize,
    /// Rough token estimate of the content.
    pub tokens: usize,
    /// True when the page was fetched successfully.
    pub ok: bool,
    /// Fetch error message for a failed page.
    pub error: Option<String>,
}

/// Jaccard similarity between two pages, indexed into [`CompareReport::pages`].
#[derive(Debug, Clone, Serialize)]
pub struct PairSimilarity {
    /// Index of the first page in [`CompareReport::pages`].
    pub a: usize,
    /// Index of the second page in [`CompareReport::pages`].
    pub b: usize,
    /// Jaccard score (`intersection / union`, rounded to 4 decimals).
    pub score: f64,
}

/// Terms that occur on exactly one page.
#[derive(Debug, Clone, Serialize)]
pub struct UniqueTerms {
    /// The page these terms belong to.
    pub url: String,
    /// Terms unique to this page, most frequent first.
    pub terms: Vec<String>,
}

/// The complete comparison report.
#[derive(Debug, Clone, Serialize)]
pub struct CompareReport {
    /// One entry per input URL, in input order.
    pub pages: Vec<ComparedPage>,
    /// Every pair of successfully fetched pages.
    pub similarities: Vec<PairSimilarity>,
    /// Terms present on every successfully fetched page (at most 20).
    pub shared_terms: Vec<String>,
    /// Terms unique to a single page (at most 10 per page).
    pub unique_terms: Vec<UniqueTerms>,
}

/// Split text into lowercase tokens of at least [`MIN_TOKEN_CHARS`]
/// characters via [`word_tokens`]: Thai runs are segmented into dictionary
/// words (so an unspaced Thai sentence yields its constituent words) and
/// all other text splits on non-alphanumeric characters, as before.
fn tokenize(text: &str) -> Vec<String> {
    word_tokens(text)
        .into_iter()
        .filter(|token| token.chars().count() >= MIN_TOKEN_CHARS)
        .collect()
}

/// True when `token` is in the stopword list.
fn is_stopword(token: &str) -> bool {
    STOPWORDS.contains(&token)
}

/// Frequency map of the non-stopword tokens in `text`.
fn term_frequencies(text: &str) -> HashMap<String, usize> {
    let mut frequencies = HashMap::new();
    for token in tokenize(text) {
        if is_stopword(&token) {
            continue;
        }
        *frequencies.entry(token).or_insert(0) += 1;
    }
    frequencies
}

/// Round a similarity score to four decimal places.
fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

/// Jaccard similarity between two term sets (0.0 when the union is empty).
fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    let intersection = a.intersection(b).count();
    round4(intersection as f64 / union as f64)
}

/// Compare already-fetched pages without any network access.
///
/// `fetched` pairs each input URL with either a page or a short error message,
/// preserving input order. A failed page is recorded with `ok = false` and
/// never aborts the report.
pub fn compare_pages(fetched: Vec<(String, Result<FetchedPage, String>)>) -> CompareReport {
    let mut pages = Vec::with_capacity(fetched.len());
    let mut frequencies: Vec<Option<HashMap<String, usize>>> = Vec::with_capacity(fetched.len());
    let mut term_sets: Vec<Option<BTreeSet<String>>> = Vec::with_capacity(fetched.len());

    for (url, outcome) in fetched {
        match outcome {
            Ok(page) => {
                let page_frequencies = term_frequencies(&page.content);
                let chars = page.content.chars().count();
                let words = tokenize(&page.content).len();
                let tokens = estimate_tokens(&page.content);
                let set: BTreeSet<String> = page_frequencies.keys().cloned().collect();
                pages.push(ComparedPage {
                    url: page.url,
                    title: page.title,
                    content_type: Some(page.content_type),
                    chars,
                    words,
                    tokens,
                    ok: true,
                    error: None,
                });
                frequencies.push(Some(page_frequencies));
                term_sets.push(Some(set));
            }
            Err(message) => {
                pages.push(ComparedPage {
                    url,
                    title: None,
                    content_type: None,
                    chars: 0,
                    words: 0,
                    tokens: 0,
                    ok: false,
                    error: Some(message),
                });
                frequencies.push(None);
                term_sets.push(None);
            }
        }
    }

    let ok_indices: Vec<usize> = pages
        .iter()
        .enumerate()
        .filter(|(_, page)| page.ok)
        .map(|(index, _)| index)
        .collect();

    let mut similarities = Vec::new();
    for (position, &a) in ok_indices.iter().enumerate() {
        for &b in &ok_indices[position + 1..] {
            let set_a = term_sets[a].as_ref().expect("ok page has a term set");
            let set_b = term_sets[b].as_ref().expect("ok page has a term set");
            similarities.push(PairSimilarity {
                a,
                b,
                score: jaccard(set_a, set_b),
            });
        }
    }

    let mut shared_terms: Vec<String> = Vec::new();
    if let Some((&first, rest)) = ok_indices.split_first() {
        let mut common = term_sets[first]
            .as_ref()
            .expect("ok page has a term set")
            .clone();
        for &index in rest {
            let other = term_sets[index].as_ref().expect("ok page has a term set");
            common.retain(|term| other.contains(term));
        }

        let mut ranked: Vec<(String, usize)> = common
            .into_iter()
            .map(|term| {
                let total: usize = ok_indices
                    .iter()
                    .map(|&index| {
                        frequencies[index]
                            .as_ref()
                            .expect("ok page has frequencies")
                            .get(&term)
                            .copied()
                            .unwrap_or(0)
                    })
                    .sum();
                (term, total)
            })
            .collect();
        ranked.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        shared_terms = ranked
            .into_iter()
            .take(SHARED_TERM_LIMIT)
            .map(|(term, _)| term)
            .collect();
    }

    let mut unique_terms = Vec::new();
    for &index in &ok_indices {
        let own = term_sets[index].as_ref().expect("ok page has a term set");
        let others: Vec<&BTreeSet<String>> = ok_indices
            .iter()
            .filter(|&&other| other != index)
            .map(|&other| term_sets[other].as_ref().expect("ok page has a term set"))
            .collect();

        let mut ranked: Vec<(String, usize)> = own
            .iter()
            .filter(|term| !others.iter().any(|set| set.contains(*term)))
            .map(|term| {
                let count = frequencies[index]
                    .as_ref()
                    .expect("ok page has frequencies")
                    .get(term)
                    .copied()
                    .unwrap_or(0);
                (term.clone(), count)
            })
            .collect();
        ranked.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));

        unique_terms.push(UniqueTerms {
            url: pages[index].url.clone(),
            terms: ranked
                .into_iter()
                .take(UNIQUE_TERM_LIMIT)
                .map(|(term, _)| term)
                .collect(),
        });
    }

    CompareReport {
        pages,
        similarities,
        shared_terms,
        unique_terms,
    }
}

/// Fetch `urls` and compare their extracted content.
///
/// Fetches run with bounded concurrency and keep the input order; a fetch
/// failure is recorded per page instead of failing the whole report.
pub async fn compare(
    fetcher: &Fetcher,
    urls: &[String],
    options: &CompareOptions,
) -> CompareReport {
    let results = fetcher
        .fetch_batch_with_limit(urls, options.max_chars)
        .await;
    let fetched = urls
        .iter()
        .cloned()
        .zip(
            results
                .into_iter()
                .map(|result| result.map_err(|e| e.to_string())),
        )
        .collect();
    compare_pages(fetched)
}

/// Escape a value so it cannot break a Markdown table row.
fn escape_table_cell(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "\\|")
}

/// Render a comparison report as JSON or Markdown.
pub fn format_compare(report: &CompareReport, format: OutputFormat) -> String {
    match format {
        OutputFormat::Json => serde_json::to_string(report)
            .unwrap_or_else(|_| "{\"error\":\"serialization failed\"}".to_string()),
        OutputFormat::Markdown => format_markdown(report),
    }
}

/// Render a comparison report as readable Markdown.
fn format_markdown(report: &CompareReport) -> String {
    let mut out = format!("# เปรียบเทียบ {} หน้า\n\n", report.pages.len());

    out.push_str("| URL | Title | chars | ~tokens | สถานะ |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for page in &report.pages {
        let title = page.title.as_deref().unwrap_or("");
        let status = if page.ok {
            "ok".to_string()
        } else {
            format!("error: {}", page.error.as_deref().unwrap_or("ไม่ทราบสาเหตุ"))
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            escape_table_cell(&page.url),
            escape_table_cell(title),
            page.chars,
            page.tokens,
            escape_table_cell(&status)
        ));
    }
    out.push('\n');

    out.push_str("## ความคล้าย (Jaccard)\n\n");
    if report.similarities.is_empty() {
        out.push_str("ไม่มี\n\n");
    } else {
        for similarity in &report.similarities {
            out.push_str(&format!(
                "- page {} ↔ page {}: {:.4}\n",
                similarity.a + 1,
                similarity.b + 1,
                similarity.score
            ));
        }
        out.push('\n');
    }

    out.push_str("## คำที่พบร่วมกัน\n\n");
    if report.shared_terms.is_empty() {
        out.push_str("ไม่มี\n");
    } else {
        out.push_str(&report.shared_terms.join(", "));
        out.push('\n');
    }
    out.push('\n');

    out.push_str("## คำเฉพาะของแต่ละหน้า\n\n");
    if report.unique_terms.is_empty() {
        out.push_str("ไม่มี\n");
    } else {
        for entry in &report.unique_terms {
            let terms = if entry.terms.is_empty() {
                "ไม่มี".to_string()
            } else {
                entry.terms.join(", ")
            };
            out.push_str(&format!("- {}: {}\n", entry.url, terms));
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(url: &str, content: &str) -> FetchedPage {
        FetchedPage::new(
            url.to_string(),
            content.to_string(),
            "text/html".to_string(),
            Some(format!("Title of {url}")),
        )
    }

    fn ok_pair(url: &str, content: &str) -> (String, Result<FetchedPage, String>) {
        (url.to_string(), Ok(page(url, content)))
    }

    fn score_between(report: &CompareReport, a: usize, b: usize) -> f64 {
        report
            .similarities
            .iter()
            .find(|pair| pair.a == a && pair.b == b)
            .unwrap_or_else(|| panic!("missing similarity for ({a}, {b})"))
            .score
    }

    #[test]
    fn test_compare_pages_similarity_ordering() {
        let alpha = "shared alpha beta gamma delta epsilon";
        let report = compare_pages(vec![
            ok_pair("https://example.com/a", alpha),
            ok_pair("https://example.com/b", alpha),
            ok_pair(
                "https://example.com/c",
                "different omega psi chi phi kappa unrelated",
            ),
        ]);

        assert_eq!(report.pages.len(), 3);
        assert!(report.pages.iter().all(|page| page.ok));
        assert_eq!(report.similarities.len(), 3);

        let similar = score_between(&report, 0, 1);
        let different = score_between(&report, 0, 2);
        assert_eq!(similar, 1.0, "identical pages must score 1.0");
        assert!(
            different < similar,
            "different pages should score lower: {different} vs {similar}"
        );
    }

    #[test]
    fn test_shared_terms_present_in_all_pages() {
        let report = compare_pages(vec![
            ok_pair("https://example.com/a", "common alpha beta"),
            ok_pair("https://example.com/b", "common gamma delta"),
            ok_pair("https://example.com/c", "common epsilon zeta"),
        ]);

        assert!(
            report.shared_terms.contains(&"common".to_string()),
            "shared terms: {:?}",
            report.shared_terms
        );
        // Terms that appear on only two pages are not "shared" across all.
        assert!(!report.shared_terms.contains(&"alpha".to_string()));
    }

    #[test]
    fn test_unique_terms_per_page() {
        let report = compare_pages(vec![
            ok_pair("https://example.com/a", "common alphaword beta"),
            ok_pair("https://example.com/b", "common gammaword delta"),
        ]);

        assert_eq!(report.unique_terms.len(), 2);
        let entry_a = report
            .unique_terms
            .iter()
            .find(|entry| entry.url == "https://example.com/a")
            .expect("entry for page a");
        assert!(entry_a.terms.contains(&"alphaword".to_string()));
        assert!(!entry_a.terms.contains(&"gammaword".to_string()));
        assert!(!entry_a.terms.contains(&"common".to_string()));

        let entry_b = report
            .unique_terms
            .iter()
            .find(|entry| entry.url == "https://example.com/b")
            .expect("entry for page b");
        assert!(entry_b.terms.contains(&"gammaword".to_string()));
    }

    #[test]
    fn test_error_page_is_not_fatal() {
        let report = compare_pages(vec![
            ok_pair("https://example.com/ok", "alpha beta gamma"),
            (
                "https://example.com/broken".to_string(),
                Err("connection refused".to_string()),
            ),
        ]);

        assert_eq!(report.pages.len(), 2);
        let failed = &report.pages[1];
        assert!(!failed.ok);
        assert_eq!(failed.chars, 0);
        assert_eq!(failed.words, 0);
        assert_eq!(failed.tokens, 0);
        assert_eq!(failed.url, "https://example.com/broken");
        assert_eq!(failed.error.as_deref(), Some("connection refused"));
        assert!(report.pages[0].ok);
        // Only one page is ok, so there is no pair to compare.
        assert!(report.similarities.is_empty());
        // The ok page still reports its unique terms.
        assert_eq!(report.unique_terms.len(), 1);
    }

    #[test]
    fn test_tokenizer_keeps_thai_words() {
        let tokens = tokenize("ระบบ ค้นหา ข้อมูล ภาษาไทย");
        assert!(!tokens.is_empty(), "Thai tokens must survive tokenization");
        // `ภาษาไทย` is now dictionary-segmented into its constituent words
        // instead of staying one space-delimited token.
        assert!(tokens.contains(&"ภาษา".to_string()), "tokens: {tokens:?}");
        assert!(tokens.contains(&"ไทย".to_string()), "tokens: {tokens:?}");
        // A tone mark must not split the word.
        assert!(tokens.contains(&"ข้อมูล".to_string()), "tokens: {tokens:?}");
        // An unspaced Thai sentence now splits into words (previously it
        // stayed a single whole-sentence token that could never match the
        // same words written with spaces).
        let joined = tokenize("ระบบค้นหาข้อมูล");
        assert_eq!(
            joined,
            vec!["ระบบ".to_string(), "ค้นหา".to_string(), "ข้อมูล".to_string()],
            "tokens: {joined:?}"
        );
        assert_eq!(joined.concat(), "ระบบค้นหาข้อมูล");
    }

    #[test]
    fn test_compare_thai_unspaced_and_spaced_versions_are_similar() {
        let unspaced = "ระบบค้นหาข้อมูลภาษาไทยใช้งานง่ายมาก";
        let spaced = "ระบบ ค้นหา ข้อมูล ภาษาไทย ใช้งานง่ายมาก! วันนี้";
        let report = compare_pages(vec![
            ok_pair("https://example.com/a", unspaced),
            ok_pair("https://example.com/b", spaced),
        ]);

        let score = score_between(&report, 0, 1);
        assert!(score > 0.0, "Thai pages with same content must be similar");
        assert!(
            report
                .shared_terms
                .iter()
                .any(|term| crate::thai::has_thai(term)),
            "shared terms must contain a real Thai word: {:?}",
            report.shared_terms
        );
        assert!(
            report.shared_terms.contains(&"ข้อมูล".to_string()),
            "shared terms: {:?}",
            report.shared_terms
        );
    }

    #[test]
    fn test_compare_identical_thai_content_scores_one() {
        let content = "เศรษฐกิจดิจิทัลขยายตัวอย่างรวดเร็ว";
        let report = compare_pages(vec![
            ok_pair("https://example.com/a", content),
            ok_pair("https://example.com/b", content),
        ]);

        assert_eq!(score_between(&report, 0, 1), 1.0);
        assert!(
            report.shared_terms.contains(&"เศรษฐกิจ".to_string()),
            "shared terms: {:?}",
            report.shared_terms
        );
    }

    #[test]
    fn test_stopwords_are_excluded_from_terms() {
        let report = compare_pages(vec![ok_pair(
            "https://example.com/a",
            "the and for with rust search และ ที่ การ",
        )]);

        for stopword in ["the", "and", "for", "with", "และ", "ที่"] {
            assert!(
                !report.shared_terms.contains(&stopword.to_string()),
                "stopword {stopword} leaked into {:?}",
                report.shared_terms
            );
        }
        assert!(report.shared_terms.contains(&"rust".to_string()));
        assert!(report.shared_terms.contains(&"search".to_string()));
        // `words` counts tokens before the stopword filter.
        assert!(report.pages[0].words > report.shared_terms.len());
    }

    #[test]
    fn test_format_compare_json_shape() {
        let report = compare_pages(vec![
            ok_pair("https://example.com/a", "alpha beta common"),
            ok_pair("https://example.com/b", "gamma delta common"),
        ]);

        let out = format_compare(&report, OutputFormat::Json);
        let value: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(value["pages"].as_array().unwrap().len(), 2);
        assert_eq!(value["pages"][0]["url"], "https://example.com/a");
        assert_eq!(value["pages"][0]["ok"], true);
        assert_eq!(
            value["pages"][0]["content_type"], "text/html",
            "content_type must be serialized"
        );
        assert!(value["pages"][0]["chars"].as_u64().unwrap() > 0);
        assert!(value["pages"][0]["words"].as_u64().unwrap() > 0);
        assert!(value["pages"][0]["tokens"].as_u64().unwrap() > 0);
        assert_eq!(value["similarities"][0]["a"], 0);
        assert_eq!(value["similarities"][0]["b"], 1);
        assert!(value["similarities"][0]["score"].is_number());
        assert_eq!(value["shared_terms"][0], "common");
        assert_eq!(value["unique_terms"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn test_format_compare_markdown_contains_sections() {
        let report = compare_pages(vec![
            ok_pair("https://example.com/a", "alpha beta common"),
            ok_pair("https://example.com/b", "gamma delta common"),
        ]);

        let out = format_compare(&report, OutputFormat::Markdown);
        assert!(out.contains("# เปรียบเทียบ 2 หน้า"), "out: {out}");
        assert!(out.contains("| URL |"), "out: {out}");
        assert!(out.contains("## ความคล้าย (Jaccard)"), "out: {out}");
        assert!(out.contains("## คำที่พบร่วมกัน"), "out: {out}");
        assert!(out.contains("common"), "out: {out}");
        assert!(out.contains("## คำเฉพาะของแต่ละหน้า"), "out: {out}");
        assert!(out.contains("https://example.com/a"), "out: {out}");
    }

    #[test]
    fn test_compare_empty_union_similarity_is_zero() {
        let report = compare_pages(vec![
            ok_pair("https://example.com/a", "!!! ---"),
            ok_pair("https://example.com/b", ""),
        ]);

        assert_eq!(report.pages.len(), 2);
        assert_eq!(report.similarities.len(), 1);
        assert_eq!(report.similarities[0].score, 0.0);
        assert!(report.shared_terms.is_empty());
    }
}
