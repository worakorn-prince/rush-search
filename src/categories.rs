//! Search categories and result filters.
//! Defines `SearchCategory`, `SearchFilters`, and `matches_filters()` for
//! offline result filtering. `SearchResult` lives in `src/engines/base.rs`
//! and is re-exported here.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

pub use crate::engines::base::SearchResult;

/// Category of a search result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub enum SearchCategory {
    Web,
    News,
    Academic,
    Code,
    Reference,
    Finance,
    Security,
    Gov,
    Image,
    Other,
}

impl std::fmt::Display for SearchCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SearchCategory::Web => write!(f, "web"),
            SearchCategory::News => write!(f, "news"),
            SearchCategory::Academic => write!(f, "academic"),
            SearchCategory::Code => write!(f, "code"),
            SearchCategory::Reference => write!(f, "reference"),
            SearchCategory::Finance => write!(f, "finance"),
            SearchCategory::Security => write!(f, "security"),
            SearchCategory::Gov => write!(f, "gov"),
            SearchCategory::Image => write!(f, "image"),
            SearchCategory::Other => write!(f, "other"),
        }
    }
}

impl FromStr for SearchCategory {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "web" => Ok(SearchCategory::Web),
            "news" => Ok(SearchCategory::News),
            "academic" => Ok(SearchCategory::Academic),
            "code" => Ok(SearchCategory::Code),
            "reference" => Ok(SearchCategory::Reference),
            "finance" => Ok(SearchCategory::Finance),
            "security" => Ok(SearchCategory::Security),
            "gov" => Ok(SearchCategory::Gov),
            "image" => Ok(SearchCategory::Image),
            "other" => Ok(SearchCategory::Other),
            _ => Err(format!("unknown search category: {s}")),
        }
    }
}

/// Filters applied to search results.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SearchFilters {
    /// Only results in these categories are kept.
    pub categories: Option<Vec<SearchCategory>>,
    /// Only results whose host equals one of these domains or is a subdomain of it.
    pub include_domains: Option<Vec<String>>,
    /// Results whose host equals one of these domains or is a subdomain of it are dropped.
    pub exclude_domains: Option<Vec<String>>,
    /// Keep results whose title or snippet contains this text (case-insensitive).
    pub include_text: Option<String>,
    /// Drop results whose title or snippet contains this text (case-insensitive).
    pub exclude_text: Option<String>,
    /// Freshness hint: "วันนี้", "สัปดาห์นี้", "เดือนนี้", "ทั้งหมด".
    pub freshness: Option<String>,
}

/// Domain of a URL (host portion, lowercased).
fn domain_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .map(|u| u.host_str().unwrap_or("").to_lowercase())
}

/// Returns true if `haystack` contains `needle` case-insensitively.
fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn normalize_domain_pattern(pattern: &str) -> String {
    let mut normalized = pattern.trim().to_lowercase();
    if let Some(rest) = normalized.strip_prefix("*.") {
        normalized = rest.to_string();
    }
    normalized = normalized
        .trim_start_matches('.')
        .trim_end_matches('.')
        .trim()
        .to_string();
    normalized
}

fn domain_matches(host: &str, pattern: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_lowercase();
    let pattern = normalize_domain_pattern(pattern);
    if host.is_empty() || pattern.is_empty() {
        return false;
    }
    host == pattern || host.ends_with(&format!(".{pattern}"))
}

/// Freshness match against a result's publication timestamp.
/// Accepts "วันนี้" (last 24h), "สัปดาห์นี้" (last 7 days), "เดือนนี้"
/// (last 30 days), "ทั้งหมด" (no limit). Unknown labels accept everything.
/// Results without a timestamp fail the dated labels: a freshness filter
/// cannot claim an undated result is recent. The aggregator's relaxed
/// rescue pass still applies when strict filtering empties the result set.
fn matches_freshness(freshness: &str, published: Option<DateTime<Utc>>) -> bool {
    let max_age = match freshness.trim() {
        "วันนี้" => chrono::Duration::hours(24),
        "สัปดาห์นี้" => chrono::Duration::days(7),
        "เดือนนี้" => chrono::Duration::days(30),
        "ทั้งหมด" => return true,
        _ => return true,
    };
    let Some(published) = published else {
        return false;
    };
    Utc::now() - published <= max_age
}

pub(crate) fn freshness_cutoff_date(filters: Option<&SearchFilters>) -> Option<String> {
    let label = filters?.freshness.as_deref()?.trim();
    let days = match label {
        "วันนี้" => 1,
        "สัปดาห์นี้" => 7,
        "เดือนนี้" => 30,
        _ => return None,
    };
    Some(
        (Utc::now() - chrono::Duration::days(days))
            .format("%Y-%m-%d")
            .to_string(),
    )
}

pub(crate) fn freshness_df_value(filters: Option<&SearchFilters>) -> &'static str {
    match filters
        .and_then(|filters| filters.freshness.as_deref())
        .map(str::trim)
    {
        Some("วันนี้") => "d",
        Some("สัปดาห์นี้") => "w",
        Some("เดือนนี้") => "m",
        _ => "",
    }
}

/// Test whether a search result matches the given filters.
pub fn matches_filters(result: &SearchResult, filters: &SearchFilters) -> bool {
    // Category filter: result must be in the allowed set (if any).
    // Results without a category are treated as Web.
    if let Some(cats) = &filters.categories {
        let category = result.category.unwrap_or(SearchCategory::Web);
        if !cats.contains(&category) {
            return false;
        }
    }

    // Domain include/exclude filters.
    let domain = domain_of(&result.url).unwrap_or_default();
    if let Some(include) = &filters.include_domains {
        if !include.iter().any(|d| domain_matches(&domain, d)) {
            return false;
        }
    }
    if let Some(exclude) = &filters.exclude_domains {
        if exclude.iter().any(|d| domain_matches(&domain, d)) {
            return false;
        }
    }

    // Text filters: match against title + snippet (case-insensitive).
    let text = format!("{} {}", result.title, result.snippet);
    if let Some(needle) = &filters.include_text {
        if !contains_ci(&text, needle) {
            return false;
        }
    }
    if let Some(needle) = &filters.exclude_text {
        if contains_ci(&text, needle) {
            return false;
        }
    }

    // Freshness filter against the result's publication date.
    if let Some(freshness) = &filters.freshness {
        if !matches_freshness(freshness, result.published) {
            return false;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_result() -> SearchResult {
        SearchResult {
            title: "Rust Programming Language".to_string(),
            url: "https://www.rust-lang.org/learn".to_string(),
            snippet: "A language empowering everyone to build reliable software.".to_string(),
            engine: "duckduckgo".to_string(),
            rank: 1,
            category: Some(SearchCategory::Web),
            published: None,
        }
    }

    fn result_published(age: chrono::TimeDelta) -> SearchResult {
        SearchResult {
            published: Some(Utc::now() - age),
            ..sample_result()
        }
    }

    fn freshness_filters(label: &str) -> SearchFilters {
        SearchFilters {
            freshness: Some(label.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn test_category_display_and_from_str() {
        assert_eq!(SearchCategory::Web.to_string(), "web");
        assert_eq!(SearchCategory::News.to_string(), "news");
        assert_eq!(
            "academic".parse::<SearchCategory>().unwrap(),
            SearchCategory::Academic
        );
        assert!("CODE".parse::<SearchCategory>().unwrap() == SearchCategory::Code);
        assert!("not-a-category".parse::<SearchCategory>().is_err());
    }

    #[test]
    fn test_matches_filters_no_filters_passes() {
        let result = sample_result();
        assert!(matches_filters(&result, &SearchFilters::default()));
    }

    #[test]
    fn test_matches_filters_category_include() {
        let mut result = sample_result();
        let filters = SearchFilters {
            categories: Some(vec![SearchCategory::Web]),
            ..Default::default()
        };
        assert!(matches_filters(&result, &filters));

        result.category = Some(SearchCategory::News);
        assert!(!matches_filters(&result, &filters));
    }

    #[test]
    fn test_matches_filters_domain_include_exclude() {
        let result = sample_result();
        let filters = SearchFilters {
            include_domains: Some(vec!["rust-lang.org".to_string()]),
            ..Default::default()
        };
        assert!(matches_filters(&result, &filters));

        let filters = SearchFilters {
            include_domains: Some(vec!["example.com".to_string()]),
            ..Default::default()
        };
        assert!(!matches_filters(&result, &filters));

        let filters = SearchFilters {
            exclude_domains: Some(vec!["rust-lang.org".to_string()]),
            ..Default::default()
        };
        assert!(!matches_filters(&result, &filters));
    }

    #[test]
    fn test_matches_filters_text_include_exclude() {
        let result = sample_result();
        let filters = SearchFilters {
            include_text: Some("reliable".to_string()),
            ..Default::default()
        };
        assert!(matches_filters(&result, &filters));

        let filters = SearchFilters {
            include_text: Some("nonexistent".to_string()),
            ..Default::default()
        };
        assert!(!matches_filters(&result, &filters));

        let filters = SearchFilters {
            exclude_text: Some("reliable".to_string()),
            ..Default::default()
        };
        assert!(!matches_filters(&result, &filters));
    }

    #[test]
    fn test_matches_filters_case_insensitive() {
        let result = sample_result();
        let filters = SearchFilters {
            include_text: Some("RUST".to_string()),
            ..Default::default()
        };
        assert!(matches_filters(&result, &filters));
    }

    #[test]
    fn test_matches_filters_freshness_accepts_all() {
        let result = result_published(chrono::Duration::hours(2));
        for f in ["วันนี้", "สัปดาห์นี้", "เดือนนี้", "ทั้งหมด"]
        {
            let filters = SearchFilters {
                freshness: Some(f.to_string()),
                ..Default::default()
            };
            assert!(
                matches_filters(&result, &filters),
                "freshness '{f}' should pass"
            );
        }
    }

    #[test]
    fn test_matches_filters_category_none_treated_as_web() {
        let mut result = sample_result();
        result.category = None;
        let filters = SearchFilters {
            categories: Some(vec![SearchCategory::Web]),
            ..Default::default()
        };
        assert!(matches_filters(&result, &filters));

        let filters = SearchFilters {
            categories: Some(vec![SearchCategory::News]),
            ..Default::default()
        };
        assert!(!matches_filters(&result, &filters));
    }

    #[test]
    fn test_freshness_today_keeps_recent_drops_old() {
        let recent = result_published(chrono::Duration::hours(2));
        assert!(matches_filters(&recent, &freshness_filters("วันนี้")));

        let old = result_published(chrono::Duration::hours(30));
        assert!(!matches_filters(&old, &freshness_filters("วันนี้")));
    }

    #[test]
    fn test_freshness_week_keeps_recent_drops_old() {
        let recent = result_published(chrono::Duration::days(3));
        assert!(matches_filters(&recent, &freshness_filters("สัปดาห์นี้")));

        let old = result_published(chrono::Duration::days(10));
        assert!(!matches_filters(&old, &freshness_filters("สัปดาห์นี้")));
    }

    #[test]
    fn test_freshness_month_keeps_recent_drops_old() {
        let recent = result_published(chrono::Duration::days(20));
        assert!(matches_filters(&recent, &freshness_filters("เดือนนี้")));

        let old = result_published(chrono::Duration::days(40));
        assert!(!matches_filters(&old, &freshness_filters("เดือนนี้")));
    }

    #[test]
    fn test_freshness_all_and_unknown_accept_old_results() {
        let old = result_published(chrono::Duration::days(365));
        assert!(matches_filters(&old, &freshness_filters("ทั้งหมด")));
        assert!(matches_filters(&old, &freshness_filters("ไม่รู้จัก")));
    }

    #[test]
    fn test_freshness_without_date_fails_strict_labels() {
        let result = sample_result();
        for f in ["วันนี้", "สัปดาห์นี้", "เดือนนี้"]
        {
            assert!(
                !matches_filters(&result, &freshness_filters(f)),
                "undated result must fail strict freshness '{f}'"
            );
        }
        assert!(matches_filters(&result, &freshness_filters("ทั้งหมด")));
        assert!(matches_filters(&result, &freshness_filters("ไม่รู้จัก")));
    }

    #[test]
    fn test_matches_filters_domain_exact_or_subdomain_only() {
        fn result_with_url(url: &str) -> SearchResult {
            SearchResult {
                url: url.to_string(),
                ..sample_result()
            }
        }

        let include_github = SearchFilters {
            include_domains: Some(vec!["github.com".to_string()]),
            ..Default::default()
        };
        assert!(matches_filters(
            &result_with_url("https://github.com/rust-lang/rust"),
            &include_github
        ));
        assert!(matches_filters(
            &result_with_url("https://api.github.com/repos"),
            &include_github
        ));
        assert!(!matches_filters(
            &result_with_url("https://github.com.evil.example/phish"),
            &include_github
        ));
        assert!(!matches_filters(
            &result_with_url("https://notgithub.com/phish"),
            &include_github
        ));

        for pattern in [" .github.com ", "*.github.com", "GITHUB.COM."] {
            let filters = SearchFilters {
                include_domains: Some(vec![pattern.to_string()]),
                ..Default::default()
            };
            assert!(
                matches_filters(&result_with_url("https://api.github.com/repos"), &filters),
                "pattern {pattern:?} should match a github.com subdomain"
            );
            assert!(
                !matches_filters(&result_with_url("https://notgithub.com/phish"), &filters),
                "pattern {pattern:?} must not match notgithub.com"
            );
        }

        let exclude_github = SearchFilters {
            exclude_domains: Some(vec!["github.com".to_string()]),
            ..Default::default()
        };
        assert!(!matches_filters(
            &result_with_url("https://api.github.com/repos"),
            &exclude_github
        ));
        assert!(matches_filters(
            &result_with_url("https://github.com.evil.example/phish"),
            &exclude_github
        ));
        assert!(matches_filters(
            &result_with_url("https://notgithub.com/phish"),
            &exclude_github
        ));
    }
}
