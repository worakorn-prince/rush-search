//! DuckDuckGo HTML search engine implementation.
//! Uses the HTML endpoint at html.duckduckgo.com/html/ for JS-free scraping.

#![allow(unused_imports)]

use crate::categories::{SearchCategory, SearchFilters, freshness_df_value};
use crate::engines::base::SearchResult;
use crate::engines::base::{Engine, engine_parse_error, query_locale, unwrap_redirect_url};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use futures::future::BoxFuture;
use scraper::{Html, Selector};
use std::sync::Arc;

/// Base of the HTML endpoint, used to resolve relative result hrefs.
const DUCKDUCKGO_BASE_URL: &str = "https://html.duckduckgo.com/html/";

/// DuckDuckGo search engine using the HTML endpoint.
#[derive(Debug, Clone)]
pub struct DuckDuckGoEngine {
    fetcher: Arc<HttpFetcher>,
}

impl DuckDuckGoEngine {
    /// Create a new DuckDuckGo engine with the given HTTP fetcher.
    pub fn new(fetcher: Arc<HttpFetcher>) -> Self {
        Self { fetcher }
    }

    fn select_title(&self) -> Selector {
        Selector::parse(".result__title a").expect("valid selector")
    }

    fn select_snippet(&self) -> Selector {
        Selector::parse(".result__snippet").expect("valid selector")
    }
}

impl Engine for DuckDuckGoEngine {
    fn name(&self) -> &str {
        "duckduckgo"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Web]
    }

    fn description(&self) -> &str {
        "DuckDuckGo HTML search (no JavaScript required)"
    }

    fn build_url(
        &self,
        query: &str,
        _max_results: usize,
        filters: Option<&SearchFilters>,
    ) -> String {
        let encoded_query = urlencoding::encode(query);
        let kl = if query_locale(query) == "th" {
            "th-th"
        } else {
            "us-en"
        };
        format!(
            "https://html.duckduckgo.com/html/?q={}&kl={}&df={}",
            encoded_query,
            kl,
            freshness_df_value(filters)
        )
    }

    fn parse(&self, html: &str) -> Result<Vec<SearchResult>, AppError> {
        // Ok(empty) criteria (TASK-061): the results page structure is
        // present (`.results` container) or the page carries a known
        // no-results message, but no result entries were extracted.
        // Err criteria: CAPTCHA/anomaly markers, or neither results nor
        // any page/no-results marker (blocked page, changed structure,
        // blank document) — that is unreadable, not an empty success.
        let document = Html::parse_document(html);
        let mut results = Vec::new();

        let title_selector = self.select_title();
        let snippet_selector = self.select_snippet();

        // Find all result containers
        let result_containers: Vec<_> = document
            .select(&Selector::parse(".result").unwrap())
            .collect();

        for (rank, container) in result_containers.into_iter().enumerate() {
            // Extract title and link from .result__title a
            let title_elem = container.select(&title_selector).next();
            let (title, link) = match title_elem {
                Some(elem) => (
                    elem.text().collect::<String>().trim().to_string(),
                    elem.value().attr("href").unwrap_or("").to_string(),
                ),
                None => continue,
            };

            if title.is_empty() || link.is_empty() {
                continue;
            }

            // Extract snippet from .result__snippet (could be the same element or sibling)
            let snippet = container
                .select(&snippet_selector)
                .next()
                .map(|e| e.text().collect::<String>().trim().to_string())
                .unwrap_or_default();

            // Resolve relative hrefs and unwrap /l/?uddg= redirects,
            // then normalize for dedup.
            let normalized_url = unwrap_redirect_url(&link, DUCKDUCKGO_BASE_URL);

            results.push(SearchResult {
                title,
                url: normalized_url,
                snippet,
                engine: self.name().to_string(),
                rank: rank + 1,
                category: Some(SearchCategory::Web),
                published: None,
            });
        }

        if !results.is_empty() {
            return Ok(results);
        }
        let page_text = document
            .root_element()
            .text()
            .collect::<String>()
            .to_ascii_lowercase();
        const BLOCKED_MARKERS: [&str; 3] = ["captcha", "bots use duckduckgo", "unusual traffic"];
        if BLOCKED_MARKERS.iter().any(|m| page_text.contains(m)) {
            return Err(engine_parse_error(
                self.name(),
                "blocked or CAPTCHA page (no results readable)",
            ));
        }
        let has_results_container = document
            .select(&Selector::parse(".results").expect("valid selector"))
            .next()
            .is_some();
        if has_results_container || page_text.contains("no results") {
            return Ok(results);
        }
        Err(engine_parse_error(
            self.name(),
            "no DuckDuckGo results or recognizable page structure found",
        ))
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
        filters: Option<&'a SearchFilters>,
    ) -> BoxFuture<'a, Result<Vec<SearchResult>, AppError>> {
        Box::pin(async move {
            let url = self.build_url(query, max_results, filters);
            let response = self.fetcher.fetch_engine_text(&url).await?;
            let mut results = self.parse(&response)?;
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
    use crate::engines::base::SearchResult;
    use crate::httpfetch::HttpFetcher;
    use reqwest::Client;
    use std::sync::Arc;

    fn test_fetcher() -> Arc<HttpFetcher> {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("client builds");
        Arc::new(HttpFetcher::new(client, &AppConfig::default()))
    }

    #[test]
    fn test_parse_duckduckgo_fixture_page1() {
        let html = include_str!("../../tests/fixtures/duckduckgo/results_page_1.html");
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let results = engine.parse(html).expect("fixture page parses");

        assert!(
            results.len() >= 5,
            "expected at least 5 results, got {}",
            results.len()
        );

        for result in &results {
            assert!(!result.title.is_empty(), "title should not be empty");
            assert!(!result.url.is_empty(), "url should not be empty");
            assert_eq!(result.engine, "duckduckgo");
            assert!(result.rank > 0);
            assert_eq!(result.category, Some(SearchCategory::Web));
        }

        // Check first result content
        assert!(results[0].title.contains("Rust"));
        assert!(results[0].url.contains("rust-lang"));
    }

    #[test]
    fn test_parse_duckduckgo_fixture_page2() {
        let html = include_str!("../../tests/fixtures/duckduckgo/results_page_2.html");
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let results = engine.parse(html).expect("fixture page parses");

        assert!(
            results.len() >= 5,
            "expected at least 5 results, got {}",
            results.len()
        );

        for result in &results {
            assert!(!result.title.is_empty());
            assert!(!result.url.is_empty());
            assert_eq!(result.engine, "duckduckgo");
        }
    }

    #[test]
    fn test_parse_empty_html() {
        // A blank document carries neither results nor page structure:
        // unreadable (Err), not a successful empty answer.
        let html = "<html><body></body></html>";
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let err = engine.parse(html).expect_err("blank page must be Err");
        assert!(matches!(err, AppError::EngineError { engine, .. } if engine == "duckduckgo"));
    }

    #[test]
    fn test_parse_malformed_html() {
        // A lone result fragment without the `.results` page container or
        // any no-results marker is not a recognisable DuckDuckGo page.
        let html = "<div class=\"result\"><h2 class=\"result__title\"><a href=\"\">Incomplete";
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        assert!(engine.parse(html).is_err());
    }

    #[test]
    fn test_parse_captcha_page_is_err() {
        let html = "<html><body><p>Unfortunately, bots use DuckDuckGo too. \
                    Please solve the CAPTCHA below.</p></body></html>";
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let err = engine.parse(html).expect_err("captcha page must be Err");
        assert!(matches!(err, AppError::EngineError { engine, .. } if engine == "duckduckgo"));
    }

    #[test]
    fn test_parse_no_results_page_is_ok_empty() {
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        // Known no-results message inside the page structure.
        let with_message = "<html><body><div class=\"results\">\
            <p>No results found for \"zzzzqqqq\"</p></div></body></html>";
        assert!(
            engine
                .parse(with_message)
                .expect("genuine no-results page parses")
                .is_empty()
        );
        // Bare page structure with no entries is also a genuine empty.
        let bare_structure = "<html><body><div class=\"results\"></div></body></html>";
        assert!(
            engine
                .parse(bare_structure)
                .expect("empty results structure parses")
                .is_empty()
        );
    }

    #[test]
    fn test_build_url_encodes_query() {
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let url = engine.build_url("rust programming", 10, None);
        assert!(url.contains("rust+programming") || url.contains("rust%20programming"));
        assert!(url.contains("html.duckduckgo.com/html/"));
    }

    #[test]
    fn test_build_url_never_sends_s_param() {
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        for max_results in [1usize, 10, 50] {
            let url = engine.build_url("rust & c++ lang?", max_results, None);
            let parsed = url::Url::parse(&url).expect("build_url must produce a valid URL");
            let pairs: Vec<(String, String)> = parsed
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            assert!(
                pairs.iter().all(|(key, _)| key != "s"),
                "built URL must not carry an offset parameter: {url}"
            );
            let q = pairs
                .iter()
                .find(|(key, _)| key == "q")
                .map(|(_, value)| value.as_str());
            assert_eq!(q, Some("rust & c++ lang?"));
            assert_eq!(
                pairs
                    .iter()
                    .find(|(key, _)| key == "kl")
                    .map(|(_, value)| value.as_str()),
                Some("us-en")
            );
        }
    }

    #[test]
    fn test_build_url_duckduckgo_kl_follows_query_language() {
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        fn kl_param(url: &str) -> String {
            let parsed = url::Url::parse(url).expect("built URL parses");
            parsed
                .query_pairs()
                .find(|(key, _)| key == "kl")
                .map(|(_, value)| value.into_owned())
                .expect("kl param present")
        }

        assert_eq!(
            kl_param(&engine.build_url("rust programming", 10, None)),
            "us-en"
        );
        assert_eq!(
            kl_param(&engine.build_url("ค้นหาภาษาไทย", 10, None)),
            "th-th"
        );
        assert_eq!(
            kl_param(&engine.build_url("rust ภาษาไทย programming", 10, None)),
            "th-th"
        );
    }

    #[test]
    fn test_build_url_duckduckgo_freshness_pushdown() {
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        fn df_param(url: &str) -> String {
            let parsed = url::Url::parse(url).expect("built URL parses");
            parsed
                .query_pairs()
                .find(|(key, _)| key == "df")
                .map(|(_, value)| value.into_owned())
                .expect("df param present")
        }

        assert_eq!(
            df_param(&engine.build_url("rust programming", 10, None)),
            ""
        );
        let all = engine.build_url(
            "rust programming",
            10,
            Some(&SearchFilters {
                freshness: Some("ทั้งหมด".to_string()),
                ..Default::default()
            }),
        );
        assert_eq!(df_param(&all), "");

        for (label, expected_df) in [("วันนี้", "d"), ("สัปดาห์นี้", "w"), ("เดือนนี้", "m")]
        {
            let url = engine.build_url(
                "rust programming",
                10,
                Some(&SearchFilters {
                    freshness: Some(label.to_string()),
                    ..Default::default()
                }),
            );
            assert_eq!(df_param(&url), expected_df, "{label}: {url}");
        }
    }

    #[test]
    fn test_parse_unwraps_redirect_hrefs() {
        let html = r#"
            <div class="result">
              <h2 class="result__title"><a href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa%3Fx%3D1&amp;rut=abc123">Protocol Relative</a></h2>
              <a class="result__snippet" href="https://example.com/">Snippet one</a>
            </div>
            <div class="result">
              <h2 class="result__title"><a href="https://duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2Fb&amp;rut=def456">Full Redirect</a></h2>
              <a class="result__snippet" href="https://example.org/">Snippet two</a>
            </div>
            <div class="result">
              <h2 class="result__title"><a href="https://example.net/direct?utm_source=test">Direct Link</a></h2>
              <a class="result__snippet" href="https://example.net/">Snippet three</a>
            </div>
            <div class="result">
              <h2 class="result__title"><a href="/l/?uddg=https%3A%2F%2Fexample.net%2Frel">Relative Redirect</a></h2>
              <a class="result__snippet" href="https://example.net/">Snippet four</a>
            </div>
        "#;
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let results = engine.parse(html).expect("fixture page parses");
        assert_eq!(results.len(), 4);
        assert_eq!(results[0].url, "https://example.com/a?x=1");
        assert_eq!(results[1].url, "https://example.org/b");
        assert_eq!(results[2].url, "https://example.net/direct");
        assert_eq!(results[3].url, "https://example.net/rel");
    }

    #[test]
    fn test_parse_bad_uddg_falls_back_safely() {
        let html = r#"
            <div class="result">
              <h2 class="result__title"><a href="//duckduckgo.com/l/?uddg=javascript%3Aalert(1)&amp;rut=x">Bad Target</a></h2>
              <a class="result__snippet" href="https://example.com/">Snippet</a>
            </div>
            <div class="result">
              <h2 class="result__title"><a href="/about">Relative Direct</a></h2>
              <a class="result__snippet" href="https://example.com/">Snippet</a>
            </div>
        "#;
        let fetcher = test_fetcher();
        let engine = DuckDuckGoEngine::new(fetcher);
        let results = engine.parse(html).expect("fixture page parses");
        assert_eq!(results.len(), 2);
        assert!(
            results[0].url.starts_with("https://duckduckgo.com/l/"),
            "unsafe uddg target must fall back to the absolute wrapper, got {}",
            results[0].url
        );
        assert!(!results[0].url.starts_with("//"));
        assert_eq!(results[1].url, "https://html.duckduckgo.com/about");
    }
}
