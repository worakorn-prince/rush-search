//! Bing search engine implementation.
//! Uses www.bing.com/search for HTML scraping.

#![allow(unused_imports)]

use crate::categories::{SearchCategory, SearchFilters};
use crate::engines::base::SearchResult;
use crate::engines::base::{Engine, engine_parse_error, query_locale, unwrap_redirect_url};
use crate::error::AppError;
use crate::httpfetch::HttpFetcher;
use futures::future::BoxFuture;
use scraper::{Html, Selector};
use std::sync::Arc;
use urlencoding;

/// Base of the search endpoint, used to resolve relative result hrefs.
const BING_BASE_URL: &str = "https://www.bing.com/search";

/// Bing search engine using the HTML endpoint.
#[derive(Debug, Clone)]
pub struct BingEngine {
    fetcher: Arc<HttpFetcher>,
}

impl BingEngine {
    /// Create a new Bing engine with the given HTTP fetcher.
    pub fn new(fetcher: Arc<HttpFetcher>) -> Self {
        Self { fetcher }
    }

    fn select_algo(&self) -> Selector {
        Selector::parse(".b_algo").expect("valid selector")
    }

    fn select_title_link(&self) -> Selector {
        Selector::parse("h2 a").expect("valid selector")
    }

    fn select_snippet(&self) -> Selector {
        Selector::parse(".b_caption p").expect("valid selector")
    }
}

impl Engine for BingEngine {
    fn name(&self) -> &str {
        "bing"
    }

    fn categories(&self) -> Vec<SearchCategory> {
        vec![SearchCategory::Web]
    }

    fn description(&self) -> &str {
        "Bing HTML search"
    }

    fn build_url(
        &self,
        query: &str,
        max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        let encoded_query = urlencoding::encode(query);
        let count = max_results.clamp(1, 50);
        let (cc, setlang) = if query_locale(query) == "th" {
            ("th", "th")
        } else {
            ("us", "en")
        };
        let url = format!(
            "https://www.bing.com/search?q={}&count={}&cc={}&setlang={}",
            encoded_query, count, cc, setlang
        );
        url
    }

    fn parse(&self, html: &str) -> Result<Vec<SearchResult>, AppError> {
        // Ok(empty) criteria (TASK-061): the results page structure is
        // present (`#b_results`) or the page carries a known no-results
        // message, but no `.b_algo` entries were extracted. Err criteria:
        // CAPTCHA/human-verification markers, or neither results nor any
        // page/no-results marker (blocked page, changed structure, blank
        // document) — unreadable, not an empty success.
        let document = Html::parse_document(html);
        let mut results = Vec::new();

        let algo_selector = self.select_algo();
        let title_link_selector = self.select_title_link();
        let snippet_selector = self.select_snippet();

        for (rank, algo) in document.select(&algo_selector).enumerate() {
            // Extract title and URL from h2 a
            let title_link = match algo.select(&title_link_selector).next() {
                Some(elem) => elem,
                None => continue,
            };

            let title = title_link.text().collect::<String>().trim().to_string();
            let link = title_link.value().attr("href").unwrap_or("").to_string();

            if title.is_empty() || link.is_empty() {
                continue;
            }

            // Extract snippet from .b_caption p
            let snippet = algo
                .select(&snippet_selector)
                .next()
                .map(|e| e.text().collect::<String>().trim().to_string())
                .unwrap_or_default();

            // Resolve relative hrefs and unwrap /ck/a redirects,
            // then normalize for dedup.
            let normalized_url = unwrap_redirect_url(&link, BING_BASE_URL);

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
        const BLOCKED_MARKERS: [&str; 4] = [
            "captcha",
            "are you a robot",
            "verify you are a human",
            "verify you're a human",
        ];
        if BLOCKED_MARKERS.iter().any(|m| page_text.contains(m)) {
            return Err(engine_parse_error(
                self.name(),
                "blocked or CAPTCHA page (no results readable)",
            ));
        }
        let has_results_container = document
            .select(&Selector::parse("#b_results").expect("valid selector"))
            .next()
            .is_some();
        if has_results_container || page_text.contains("no results") {
            return Ok(results);
        }
        Err(engine_parse_error(
            self.name(),
            "no Bing results or recognizable page structure found",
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
    fn test_parse_bing_fixture_page1() {
        let html = include_str!("../../tests/fixtures/bing/results_page_1.html");
        let fetcher = test_fetcher();
        let engine = BingEngine::new(fetcher);
        let results = engine.parse(html).expect("fixture page parses");

        assert!(
            results.len() >= 5,
            "expected at least 5 results, got {}",
            results.len()
        );

        for result in &results {
            assert!(!result.title.is_empty(), "title should not be empty");
            assert!(!result.url.is_empty(), "url should not be empty");
            assert_eq!(result.engine, "bing");
            assert!(result.rank > 0);
            assert_eq!(result.category, Some(SearchCategory::Web));
        }

        // Check first result content
        assert!(results[0].title.contains("Rust"));
        assert!(results[0].url.contains("rust-lang"));
    }

    #[test]
    fn test_parse_bing_fixture_page2() {
        let html = include_str!("../../tests/fixtures/bing/results_page_2.html");
        let fetcher = test_fetcher();
        let engine = BingEngine::new(fetcher);
        let results = engine.parse(html).expect("fixture page parses");

        assert!(
            results.len() >= 5,
            "expected at least 5 results, got {}",
            results.len()
        );

        for result in &results {
            assert!(!result.title.is_empty());
            assert!(!result.url.is_empty());
            assert_eq!(result.engine, "bing");
        }
    }

    #[test]
    fn test_parse_empty_html() {
        // A blank document carries neither results nor page structure:
        // unreadable (Err), not a successful empty answer.
        let html = "<html><body></body></html>";
        let fetcher = test_fetcher();
        let engine = BingEngine::new(fetcher);
        let err = engine.parse(html).expect_err("blank page must be Err");
        assert!(matches!(err, AppError::EngineError { engine, .. } if engine == "bing"));
    }

    #[test]
    fn test_parse_malformed_html() {
        // A lone result fragment without the `#b_results` page container
        // or any no-results marker is not a recognisable Bing page.
        let html = "<div class=\"b_algo\"><h2><a href=\"\">Incomplete";
        let fetcher = test_fetcher();
        let engine = BingEngine::new(fetcher);
        assert!(engine.parse(html).is_err());
    }

    #[test]
    fn test_parse_captcha_page_is_err() {
        let html = "<html><body><p>Please verify you are a human. \
                    Solve the CAPTCHA to continue.</p></body></html>";
        let fetcher = test_fetcher();
        let engine = BingEngine::new(fetcher);
        let err = engine.parse(html).expect_err("captcha page must be Err");
        assert!(matches!(err, AppError::EngineError { engine, .. } if engine == "bing"));
    }

    #[test]
    fn test_parse_no_results_page_is_ok_empty() {
        let fetcher = test_fetcher();
        let engine = BingEngine::new(fetcher);
        // Known no-results message inside the page structure.
        let with_message = "<html><body><div id=\"b_results\">\
            <p>There are no results for zzzzqqqq</p></div></body></html>";
        assert!(
            engine
                .parse(with_message)
                .expect("genuine no-results page parses")
                .is_empty()
        );
        // Bare page structure with no entries is also a genuine empty.
        let bare_structure = "<html><body><div id=\"b_results\"></div></body></html>";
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
        let engine = BingEngine::new(fetcher);
        let url = engine.build_url("rust programming", 10, None);
        assert!(url.contains("rust+programming") || url.contains("rust%20programming"));
        assert!(url.contains("www.bing.com/search"));
        assert!(url.contains("cc=us"));
        assert!(url.contains("setlang=en"));
        assert!(!url.contains("cc=th"));
    }

    #[test]
    fn test_build_url_bing_locale_follows_query_language() {
        let fetcher = test_fetcher();
        let engine = BingEngine::new(fetcher);
        fn cc_setlang(url: &str) -> (String, String) {
            let parsed = url::Url::parse(url).expect("built URL parses");
            let find = |wanted: &str| {
                parsed
                    .query_pairs()
                    .find(|(key, _)| key == wanted)
                    .map(|(_, value)| value.into_owned())
                    .expect("locale param present")
            };
            (find("cc"), find("setlang"))
        }

        assert_eq!(
            cc_setlang(&engine.build_url("rust programming", 10, None)),
            ("us".to_string(), "en".to_string())
        );
        assert_eq!(
            cc_setlang(&engine.build_url("ค้นหาภาษาไทย", 10, None)),
            ("th".to_string(), "th".to_string())
        );
        assert_eq!(
            cc_setlang(&engine.build_url("rust ภาษาไทย programming", 10, None)),
            ("th".to_string(), "th".to_string())
        );
    }

    #[test]
    fn test_parse_unwraps_ck_a_redirect() {
        let html = r#"
            <div class="b_algo">
              <h2><a href="https://www.bing.com/ck/a?!&amp;p=abc&amp;u=a1aHR0cHM6Ly9leGFtcGxlLmNvbS9iaW5nP3g9MQ&amp;ntb=1">Ck A Result</a></h2>
              <div class="b_caption"><p>Snippet one</p></div>
            </div>
            <div class="b_algo">
              <h2><a href="https://www.bing.com/ck/a?u=https%3A%2F%2Fexample.org%2Fdirect%3Fy%3D2">Direct U Result</a></h2>
              <div class="b_caption"><p>Snippet two</p></div>
            </div>
            <div class="b_algo">
              <h2><a href="https://www.rust-lang.org/">Ordinary Result</a></h2>
              <div class="b_caption"><p>Snippet three</p></div>
            </div>
            <div class="b_algo">
              <h2><a href="https://www.bing.com/ck/a?u=a1!!!broken!!!">Broken Result</a></h2>
              <div class="b_caption"><p>Snippet four</p></div>
            </div>
        "#;
        let fetcher = test_fetcher();
        let engine = BingEngine::new(fetcher);
        let results = engine.parse(html).expect("fixture page parses");
        assert_eq!(results.len(), 4);
        assert_eq!(results[0].url, "https://example.com/bing?x=1");
        assert_eq!(results[1].url, "https://example.org/direct?y=2");
        assert_eq!(results[2].url, "https://www.rust-lang.org/");
        assert!(
            results[3].url.starts_with("https://www.bing.com/ck/a"),
            "undecodable u must fall back to the normalized wrapper, got {}",
            results[3].url
        );
    }
}
