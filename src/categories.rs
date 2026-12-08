//! Search categories and result filters.
//! Defines `SearchCategory`, `SearchResult` (placeholder for TASK-003 engine trait),
//! `SearchFilters`, and `matches_filters()` for offline result filtering.

use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// Category of a search result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

/// Placeholder search result (used by categories in TASK-002; TASK-003 will
/// replace this with the engine trait's shared `SearchResult`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub category: SearchCategory,
    pub engine: String,
}

/// Filters applied to search results.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SearchFilters {
    /// Only results in these categories are kept.
    pub categories: Option<Vec<SearchCategory>>,
    /// Only results whose domain contains one of these strings.
    pub include_domains: Option<Vec<String>>,
    /// Results whose domain contains one of these strings are dropped.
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

/// Freshness match — placeholder implementation (no date parsing in TASK-002).
/// Accepts "วันนี้", "สัปดาห์นี้", "เดือนนี้", "ทั้งหมด"; returns true for all
/// since result timestamps are not yet available (TASK-003 will add dates).
fn matches_freshness(_freshness: &str) -> bool {
    true
}

/// Test whether a search result matches the given filters.
pub fn matches_filters(result: &SearchResult, filters: &SearchFilters) -> bool {
    // Category filter: result must be in the allowed set (if any).
    if let Some(cats) = &filters.categories {
        if !cats.contains(&result.category) {
            return false;
        }
    }

    // Domain include/exclude filters.
    let domain = domain_of(&result.url).unwrap_or_default();
    if let Some(include) = &filters.include_domains {
        if !include.iter().any(|d| domain.contains(&d.to_lowercase())) {
            return false;
        }
    }
    if let Some(exclude) = &filters.exclude_domains {
        if exclude.iter().any(|d| domain.contains(&d.to_lowercase())) {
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

    // Freshness filter (placeholder: accepts all until dates exist).
    if let Some(freshness) = &filters.freshness {
        if !matches_freshness(freshness) {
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
            category: SearchCategory::Web,
            engine: "duckduckgo".to_string(),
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

        result.category = SearchCategory::News;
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
        let result = sample_result();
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
}
