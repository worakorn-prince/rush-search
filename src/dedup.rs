//! Fuzzy deduplication utilities for search results.
//!
//! Provides title similarity comparison, URL normalisation for dedup,
//! and near-duplicate detection.

use crate::engines::base::SearchResult;
use crate::engines::base::normalize_url;

/// Compute Jaro-Winkler similarity between two strings.
/// Returns a value in [0.0, 1.0] where 1.0 = identical.
pub fn title_similarity(a: &str, b: &str) -> f64 {
    jaro_winkler(a, b)
}

/// Normalise a URL for deduplication purposes:
/// - reuses `normalize_url` from the engine layer (strips tracking params, lowercases host)
/// - additionally strips `www.` prefix from the host.
pub fn normalize_for_dedup(url: &str) -> String {
    let normalized = normalize_url(url);
    // Remove www. prefix from host
    if let Ok(mut parsed) = url::Url::parse(&normalized) {
        if let Some(host) = parsed.host_str() {
            let new_host = host.strip_prefix("www.").unwrap_or(host).to_string();
            let _ = parsed.set_host(Some(&new_host));
        }
        parsed.to_string()
    } else {
        normalized
    }
}

/// Check if two search results are near-duplicates.
/// Uses title similarity (Jaro-Winkler >= threshold) AND normalised URL equality.
pub fn is_near_duplicate(a: &SearchResult, b: &SearchResult, threshold: f64) -> bool {
    // Quick check: identical normalised URLs are definitely duplicates
    let norm_a = normalize_for_dedup(&a.url);
    let norm_b = normalize_for_dedup(&b.url);
    if norm_a == norm_b {
        return true;
    }

    // If both titles are empty, cannot determine similarity -> not a duplicate
    if a.title.is_empty() && b.title.is_empty() {
        return false;
    }

    // Title-based fuzzy match
    let sim = title_similarity(&a.title, &b.title);
    sim >= threshold
}

/// Jaro-Winkler similarity implementation (no external dependency).
fn jaro_winkler(a: &str, b: &str) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }

    // Convert to lowercase for case-insensitive comparison
    let a = a.to_lowercase();
    let b = b.to_lowercase();

    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();

    let len_a = a_chars.len();
    let len_b = b_chars.len();

    // Maximum distance for matching characters
    let max_dist = (len_a.max(len_b) / 2).saturating_sub(1);

    let mut a_matched = vec![false; len_a];
    let mut b_matched = vec![false; len_b];

    let mut matches = 0;
    let mut transpositions = 0;

    // Find matches
    for i in 0..len_a {
        let start = i.saturating_sub(max_dist);
        let end = (i + max_dist + 1).min(len_b);
        for j in start..end {
            if b_matched[j] {
                continue;
            }
            if a_chars[i] != b_chars[j] {
                continue;
            }
            a_matched[i] = true;
            b_matched[j] = true;
            matches += 1;
            break;
        }
    }

    if matches == 0 {
        return 0.0;
    }

    // Count transpositions
    let mut k = 0;
    for i in 0..len_a {
        if !a_matched[i] {
            continue;
        }
        while !b_matched[k] {
            k += 1;
        }
        if a_chars[i] != b_chars[k] {
            transpositions += 1;
        }
        k += 1;
    }

    let matches_f = matches as f64;
    let jaro = (matches_f / len_a as f64
        + matches_f / len_b as f64
        + (matches_f - transpositions as f64 / 2.0) / matches_f)
        / 3.0;

    // Winkler prefix bonus (up to 4 chars, scaling factor 0.1)
    let prefix_len = a_chars
        .iter()
        .zip(b_chars.iter())
        .take(4)
        .take_while(|(ca, cb)| ca == cb)
        .count();

    jaro + (prefix_len as f64 * 0.1 * (1.0 - jaro))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::categories::SearchCategory;

    fn make_result(engine: &str, idx: usize, title: &str, url: &str) -> SearchResult {
        SearchResult {
            title: title.to_string(),
            url: url.to_string(),
            snippet: String::new(),
            engine: engine.to_string(),
            rank: idx + 1,
            category: Some(SearchCategory::Web),
            published: None,
        }
    }

    #[test]
    fn test_title_similarity_identical() {
        assert!((title_similarity("Rust Programming", "Rust Programming") - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_title_similarity_case_insensitive() {
        assert!((title_similarity("Rust Programming", "rust programming") - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_title_similarity_different() {
        // Use completely different strings to ensure low similarity
        let sim = title_similarity("Rust", "Python");
        assert!(sim < 0.5, "expected low similarity, got {sim}");
    }

    #[test]
    fn test_title_similarity_similar_titles() {
        // "Rust Programming Language" vs "Rust Programming Lang" - high similarity
        let sim = title_similarity("Rust Programming Language", "Rust Programming Lang");
        assert!(sim > 0.85);
    }

    #[test]
    fn test_normalize_for_dedup_strips_www() {
        assert_eq!(
            normalize_for_dedup("https://www.example.com/path"),
            "https://example.com/path"
        );
    }

    #[test]
    fn test_normalize_for_dedup_keeps_non_www() {
        assert_eq!(
            normalize_for_dedup("https://api.example.com/path"),
            "https://api.example.com/path"
        );
    }

    #[test]
    fn test_normalize_for_dedup_strips_tracking() {
        assert_eq!(
            normalize_for_dedup("https://www.example.com/?utm_source=test&id=1"),
            "https://example.com/?id=1"
        );
    }

    #[test]
    fn test_is_near_duplicate_same_url() {
        let a = make_result("ddg", 0, "Title A", "https://example.com/1");
        let b = make_result("bing", 0, "Different Title", "https://example.com/1");
        assert!(is_near_duplicate(&a, &b, 0.85));
    }

    #[test]
    fn test_is_near_duplicate_www_vs_non_www() {
        let a = make_result("ddg", 0, "Title", "https://www.example.com/1");
        let b = make_result("bing", 0, "Title", "https://example.com/1");
        assert!(is_near_duplicate(&a, &b, 0.85));
    }

    #[test]
    fn test_is_near_duplicate_fuzzy_title() {
        let a = make_result(
            "ddg",
            0,
            "Rust Programming Language",
            "https://example.com/a",
        );
        let b = make_result("bing", 0, "Rust Programming Lang", "https://example.com/b");
        assert!(is_near_duplicate(&a, &b, 0.85));
    }

    #[test]
    fn test_is_near_duplicate_below_threshold() {
        let a = make_result("ddg", 0, "Rust Programming", "https://example.com/a");
        let b = make_result("bing", 0, "Python Tutorial", "https://example.com/b");
        assert!(!is_near_duplicate(&a, &b, 0.85));
    }

    #[test]
    fn test_is_near_duplicate_empty_strings() {
        let a = make_result("ddg", 0, "", "https://example.com/a");
        let b = make_result("bing", 0, "", "https://example.com/b");
        assert!(!is_near_duplicate(&a, &b, 0.85)); // Both empty titles, but different URLs
    }
}
