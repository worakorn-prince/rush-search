//! Structured-data extraction from HTML pages.
//!
//! Extracts the page title, canonical URL, Open Graph and Twitter Card
//! metadata, a general `meta[name]` map, every parseable JSON-LD block, and
//! microdata items. All values are whitespace-collapsed and trimmed, and maps
//! use [`BTreeMap`] so output ordering is deterministic.

use crate::formatting::OutputFormat;
use scraper::{ElementRef, Html, Selector};
use serde::Serialize;
use std::collections::BTreeMap;

/// Maximum element nesting below a microdata item whose `itemprop`
/// descendants are attributed to that item.
///
/// Properties deeper than this are not attributed (their nearest
/// `itemscope` ancestor, if any, still owns them when it is visited as
/// its own item), so arbitrarily deep nesting cannot grow the call
/// stack during collection; following siblings are still visited.
const MAX_DOM_DEPTH: usize = 256;

/// A single microdata item: its `itemtype` tokens and `itemprop` values.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MicrodataItem {
    /// Whitespace-separated tokens from `itemtype`.
    pub item_type: Vec<String>,
    /// Property name → collected values (document order).
    pub properties: BTreeMap<String, Vec<String>>,
}

/// Everything extracted from one HTML page.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct StructuredData {
    /// The requested URL (preserved as the caller supplied it).
    pub url: String,
    /// `<title>` text, whitespace-collapsed.
    pub title: Option<String>,
    /// First `link[rel~="canonical"]` `href`.
    pub canonical: Option<String>,
    /// `meta[property]` values for `og:*` and `article:*` keys.
    pub open_graph: BTreeMap<String, String>,
    /// `meta[name]` values for `twitter:*` keys.
    pub twitter: BTreeMap<String, String>,
    /// Non-Twitter `meta[name]` values that have content.
    pub meta: BTreeMap<String, String>,
    /// Every JSON-LD object/array flattened into a list.
    pub json_ld: Vec<serde_json::Value>,
    /// Number of `application/ld+json` blocks that failed to parse.
    pub invalid_json_ld: usize,
    /// Microdata items in document order.
    pub microdata: Vec<MicrodataItem>,
}

/// Collapse all whitespace runs to single spaces and trim the ends.
fn collapse_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Collect every element matching `selector` (empty on an invalid selector).
fn select_all<'a>(document: &'a Html, selector: &str) -> Vec<ElementRef<'a>> {
    let Ok(selector) = Selector::parse(selector) else {
        return Vec::new();
    };
    document.select(&selector).collect()
}

/// Full text of an element, whitespace-collapsed and trimmed.
fn element_text(element: &ElementRef<'_>) -> String {
    collapse_whitespace(&element.text().collect::<String>())
}

/// Insert `value` under `key` only if the key is absent (first value wins).
fn insert_first(map: &mut BTreeMap<String, String>, key: &str, value: &str) {
    if key.is_empty() || value.is_empty() {
        return;
    }
    map.entry(key.to_string())
        .or_insert_with(|| value.to_string());
}

/// Extract structured data from `html` for the given `url`.
pub fn extract_structured(url: &str, html: &str) -> StructuredData {
    let document = Html::parse_document(html);

    let title = select_all(&document, "title")
        .into_iter()
        .next()
        .map(|element| element_text(&element))
        .filter(|text| !text.is_empty());

    let canonical = select_all(&document, "link[rel~=\"canonical\"]")
        .into_iter()
        .filter_map(|element| element.value().attr("href"))
        .map(collapse_whitespace)
        .find(|href| !href.is_empty());

    let mut open_graph = BTreeMap::new();
    let mut twitter = BTreeMap::new();
    let mut meta = BTreeMap::new();

    for element in select_all(&document, "meta") {
        let value = element.value();
        let content = value
            .attr("content")
            .map(collapse_whitespace)
            .unwrap_or_default();

        if let Some(property) = value.attr("property") {
            let property = collapse_whitespace(property);
            let lower = property.to_ascii_lowercase();
            if lower.starts_with("og:") || lower.starts_with("article:") {
                insert_first(&mut open_graph, &property, &content);
            }
        }

        if let Some(name) = value.attr("name") {
            let name = collapse_whitespace(name);
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("twitter:") {
                insert_first(&mut twitter, &name, &content);
            } else {
                insert_first(&mut meta, &name, &content);
            }
        }
    }

    let mut json_ld = Vec::new();
    let mut invalid_json_ld = 0;
    for element in select_all(&document, "script[type]") {
        let script_type = element
            .value()
            .attr("type")
            .map(|value| collapse_whitespace(value).to_ascii_lowercase())
            .unwrap_or_default();
        if script_type != "application/ld+json" {
            continue;
        }
        let raw = element.text().collect::<String>();
        match serde_json::from_str::<serde_json::Value>(raw.trim()) {
            Ok(serde_json::Value::Array(items)) => json_ld.extend(items),
            Ok(value) => json_ld.push(value),
            Err(_) => invalid_json_ld += 1,
        }
    }

    let microdata = select_all(&document, "[itemscope][itemtype]")
        .into_iter()
        .map(|element| {
            let item_type = element
                .value()
                .attr("itemtype")
                .map(|value| {
                    collapse_whitespace(value)
                        .split_whitespace()
                        .map(|token| token.to_string())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut properties = BTreeMap::new();
            collect_properties(&element, &mut properties);
            MicrodataItem {
                item_type,
                properties,
            }
        })
        .collect();

    StructuredData {
        url: url.to_string(),
        title,
        canonical,
        open_graph,
        twitter,
        meta,
        json_ld,
        invalid_json_ld,
        microdata,
    }
}

/// Collect `itemprop` values from descendants of a microdata item.
///
/// Iterative preorder walk on an explicit stack (children pushed in
/// reverse, so popping preserves document order). Subtrees rooted at a
/// nested `itemscope` are not descended into, so their properties stay
/// attributed to the nested item. A nested scope that itself carries
/// `itemprop` is recorded as a property of the outer item, using the
/// same value priority as any other property. Descendants nested
/// deeper than [`MAX_DOM_DEPTH`] below the item are skipped entirely.
fn collect_properties<'a>(parent: &ElementRef<'a>, properties: &mut BTreeMap<String, Vec<String>>) {
    let mut stack: Vec<(ElementRef<'a>, usize)> = Vec::new();
    let mut root_children: Vec<_> = parent.children().collect();
    root_children.reverse();
    for child in root_children {
        if let Some(element) = ElementRef::wrap(child) {
            stack.push((element, 1));
        }
    }

    while let Some((element, depth)) = stack.pop() {
        if depth > MAX_DOM_DEPTH {
            continue;
        }
        let is_nested_scope = element.value().attr("itemscope").is_some();
        let itemprop = element
            .value()
            .attr("itemprop")
            .map(collapse_whitespace)
            .unwrap_or_default();

        if !itemprop.is_empty() {
            if let Some(value) = property_value(&element) {
                for name in itemprop.split_whitespace() {
                    properties
                        .entry(name.to_string())
                        .or_default()
                        .push(value.clone());
                }
            }
        }

        if !is_nested_scope {
            let mut children: Vec<_> = element.children().collect();
            children.reverse();
            for child in children {
                if let Some(child_element) = ElementRef::wrap(child) {
                    stack.push((child_element, depth + 1));
                }
            }
        }
    }
}

/// Value of a microdata property: `content` → `href` → `src` → `datetime` →
/// collapsed text.
fn property_value(element: &ElementRef<'_>) -> Option<String> {
    let value = element.value();
    for attribute in ["content", "href", "src", "datetime"] {
        if let Some(raw) = value.attr(attribute) {
            let collapsed = collapse_whitespace(raw);
            if !collapsed.is_empty() {
                return Some(collapsed);
            }
        }
    }
    let text = element_text(element);
    if text.is_empty() { None } else { Some(text) }
}

/// Render structured data as JSON or Markdown.
pub fn format_structured(data: &StructuredData, format: OutputFormat) -> String {
    match format {
        OutputFormat::Json => serde_json::to_string(data)
            .unwrap_or_else(|_| "{\"error\":\"serialization failed\"}".to_string()),
        OutputFormat::Markdown => format_markdown(data),
    }
}

/// Append one metadata section as a Markdown table.
fn push_map_table(out: &mut String, heading: &str, map: &BTreeMap<String, String>) {
    out.push_str(&format!("## {heading}\n\n"));
    if map.is_empty() {
        out.push_str("_none_\n\n");
        return;
    }
    out.push_str("| Key | Value |\n| --- | --- |\n");
    for (key, value) in map {
        out.push_str(&format!(
            "| {} | {} |\n",
            escape_table_cell(key),
            escape_table_cell(value)
        ));
    }
    out.push('\n');
}

/// Escape the pipe character so a value cannot break a Markdown table row.
fn escape_table_cell(value: &str) -> String {
    value.replace('|', "\\|")
}

/// Render structured data as readable Markdown.
fn format_markdown(data: &StructuredData) -> String {
    let mut out = String::from("# Structured Data\n\n");
    out.push_str(&format!("- URL: {}\n", data.url));
    if let Some(title) = &data.title {
        out.push_str(&format!("- Title: {title}\n"));
    }
    if let Some(canonical) = &data.canonical {
        out.push_str(&format!("- Canonical: {canonical}\n"));
    }
    out.push('\n');

    push_map_table(&mut out, "Open Graph", &data.open_graph);
    push_map_table(&mut out, "Twitter Card", &data.twitter);
    push_map_table(&mut out, "Meta", &data.meta);

    out.push_str(&format!("## JSON-LD ({} block(s))\n\n", data.json_ld.len()));
    if data.json_ld.is_empty() {
        out.push_str("_none_\n\n");
    } else {
        let pretty =
            serde_json::to_string_pretty(&data.json_ld).unwrap_or_else(|_| "[]".to_string());
        out.push_str("```json\n");
        out.push_str(&pretty);
        out.push_str("\n```\n\n");
    }
    if data.invalid_json_ld > 0 {
        out.push_str(&format!(
            "_invalid JSON-LD blocks skipped: {}_\n\n",
            data.invalid_json_ld
        ));
    }

    out.push_str(&format!(
        "## Microdata ({} item(s))\n\n",
        data.microdata.len()
    ));
    if data.microdata.is_empty() {
        out.push_str("_none_\n");
        return out;
    }
    for (index, item) in data.microdata.iter().enumerate() {
        let item_type = if item.item_type.is_empty() {
            "(no type)".to_string()
        } else {
            item.item_type.join(", ")
        };
        out.push_str(&format!("### Item {} — {}\n\n", index + 1, item_type));
        if item.properties.is_empty() {
            out.push_str("_no properties_\n\n");
            continue;
        }
        for (name, values) in &item.properties {
            out.push_str(&format!("- {name}: {}\n", values.join("; ")));
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html>
<head>
  <title>  Structured   Fixture  </title>
  <link rel="canonical" href="https://example.com/canonical">
  <meta property="og:title" content="OG Title">
  <meta property="og:type" content="article">
  <meta property="article:published_time" content="2026-01-01T00:00:00Z">
  <meta name="twitter:card" content="summary_large_image">
  <meta name="twitter:site" content="@example">
  <meta name="description" content="A fixture description">
  <meta name="viewport" content="width=device-width">
</head>
<body>
  <div itemscope itemtype="https://schema.org/Article">
    <span itemprop="headline">Microdata Headline</span>
    <a itemprop="url" href="https://example.com/a">link text</a>
    <meta itemprop="datePublished" content="2026-02-02">
  </div>
</body>
</html>"#;

    #[test]
    fn test_extract_title_canonical_og_twitter() {
        let data = extract_structured("https://example.com/page", PAGE);

        assert_eq!(data.url, "https://example.com/page");
        assert_eq!(data.title.as_deref(), Some("Structured Fixture"));
        assert_eq!(
            data.canonical.as_deref(),
            Some("https://example.com/canonical")
        );
        assert_eq!(
            data.open_graph.get("og:title").map(String::as_str),
            Some("OG Title")
        );
        assert_eq!(
            data.open_graph
                .get("article:published_time")
                .map(String::as_str),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(
            data.twitter.get("twitter:card").map(String::as_str),
            Some("summary_large_image")
        );
        assert_eq!(
            data.meta.get("description").map(String::as_str),
            Some("A fixture description")
        );
        assert_eq!(
            data.meta.get("viewport").map(String::as_str),
            Some("width=device-width")
        );
        // Twitter keys never leak into the general meta map.
        assert!(!data.meta.contains_key("twitter:card"));
    }

    #[test]
    fn test_extract_json_ld_object_and_array() {
        let html = r#"<html><head>
            <script type="application/ld+json">
                {"@context":"https://schema.org","@type":"Article","headline":"One"}
            </script>
            <script type="application/ld+json">
                [{"@type":"Person","name":"A"},{"@type":"Person","name":"B"}]
            </script>
        </head><body></body></html>"#;

        let data = extract_structured("https://example.com/jsonld", html);
        assert_eq!(data.invalid_json_ld, 0);
        assert_eq!(data.json_ld.len(), 3);
        assert_eq!(data.json_ld[0]["headline"], "One");
        assert_eq!(data.json_ld[1]["name"], "A");
        assert_eq!(data.json_ld[2]["name"], "B");
    }

    #[test]
    fn test_invalid_json_ld_is_counted_not_panicking() {
        let html = r#"<html><head>
            <script type="application/ld+json">{"@type":"Thing"}</script>
            <script type="application/ld+json">{not valid json</script>
        </head><body></body></html>"#;

        let data = extract_structured("https://example.com/broken", html);
        assert_eq!(data.invalid_json_ld, 1);
        assert_eq!(data.json_ld.len(), 1);
        assert_eq!(data.json_ld[0]["@type"], "Thing");
    }

    #[test]
    fn test_extract_microdata_basic() {
        let html = r#"<html><body>
            <div itemscope itemtype="https://schema.org/Article https://schema.org/NewsArticle">
                <h1 itemprop="headline">  Micro   Headline </h1>
                <a itemprop="url" href="https://example.com/article">Read</a>
                <img itemprop="image" src="https://example.com/img.png" alt="ignored">
                <time itemprop="datePublished" datetime="2026-02-02">Feb 2</time>
                <span itemprop="author name">Ada Lovelace</span>
            </div>
        </body></html>"#;

        let data = extract_structured("https://example.com/micro", html);
        assert_eq!(data.microdata.len(), 1);
        let item = &data.microdata[0];
        assert_eq!(
            item.item_type,
            vec![
                "https://schema.org/Article".to_string(),
                "https://schema.org/NewsArticle".to_string()
            ]
        );
        assert_eq!(
            item.properties.get("headline"),
            Some(&vec!["Micro Headline".to_string()])
        );
        assert_eq!(
            item.properties.get("url"),
            Some(&vec!["https://example.com/article".to_string()])
        );
        assert_eq!(
            item.properties.get("image"),
            Some(&vec!["https://example.com/img.png".to_string()])
        );
        assert_eq!(
            item.properties.get("datePublished"),
            Some(&vec!["2026-02-02".to_string()])
        );
        assert_eq!(
            item.properties.get("name"),
            Some(&vec!["Ada Lovelace".to_string()])
        );
        assert_eq!(
            item.properties.get("author"),
            Some(&vec!["Ada Lovelace".to_string()])
        );
    }

    #[test]
    fn test_microdata_skips_nested_scope() {
        let html = r#"<html><body>
            <div itemscope itemtype="https://schema.org/Product">
                <span itemprop="name">Outer Product</span>
                <div itemprop="offers" itemscope itemtype="https://schema.org/Offer">
                    <span itemprop="price">9.99</span>
                </div>
            </div>
        </body></html>"#;

        let data = extract_structured("https://example.com/nested", html);
        assert_eq!(data.microdata.len(), 2);

        let product = &data.microdata[0];
        assert_eq!(
            product.properties.get("name"),
            Some(&vec!["Outer Product".to_string()])
        );
        // The nested offer's properties do not leak into the outer item.
        assert!(!product.properties.contains_key("price"));
        // The nested scope is still a property of the outer item.
        assert!(product.properties.contains_key("offers"));

        let offer = &data.microdata[1];
        assert_eq!(
            offer.properties.get("price"),
            Some(&vec!["9.99".to_string()])
        );
    }

    #[test]
    fn test_format_structured_json_shape() {
        let data = extract_structured("https://example.com/page", PAGE);
        let out = format_structured(&data, OutputFormat::Json);
        let value: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");

        assert_eq!(value["url"], "https://example.com/page");
        assert_eq!(value["title"], "Structured Fixture");
        assert_eq!(value["canonical"], "https://example.com/canonical");
        assert_eq!(value["open_graph"]["og:title"], "OG Title");
        assert_eq!(value["twitter"]["twitter:card"], "summary_large_image");
        assert_eq!(value["meta"]["description"], "A fixture description");
        assert_eq!(value["invalid_json_ld"], 0);
        assert_eq!(
            value["microdata"][0]["properties"]["headline"][0],
            "Microdata Headline"
        );
    }

    #[test]
    fn test_format_structured_markdown_contains_sections() {
        let data = extract_structured("https://example.com/page", PAGE);
        let out = format_structured(&data, OutputFormat::Markdown);

        assert!(out.contains("# Structured Data"), "out: {out}");
        assert!(out.contains("Structured Fixture"), "out: {out}");
        assert!(out.contains("## Open Graph"), "out: {out}");
        assert!(out.contains("## Twitter Card"), "out: {out}");
        assert!(out.contains("## Meta"), "out: {out}");
        assert!(out.contains("## JSON-LD"), "out: {out}");
        assert!(out.contains("## Microdata"), "out: {out}");
        assert!(out.contains("Microdata Headline"), "out: {out}");
    }

    fn extract_deep_chain_structured(neutral: &str, depth: usize) -> StructuredData {
        let html = format!(
            "<html><head><title>Deep</title></head><body><div itemscope itemtype=\"https://schema.org/Article\">{0}<span itemprop=\"headline\">DeepHeadline</span>{1}<span itemprop=\"after\">AfterSibling</span></div></body></html>",
            format!("<{neutral}>").repeat(depth),
            format!("</{neutral}>").repeat(depth)
        );
        extract_structured("https://example.com/deep", &html)
    }

    fn assert_deep_chain_structured(data: &StructuredData) {
        assert_eq!(data.title.as_deref(), Some("Deep"));
        assert_eq!(data.microdata.len(), 1);
        let item = &data.microdata[0];
        // The headline sits far past MAX_DOM_DEPTH below the item and
        // is not attributed; the shallow sibling after the deep chain
        // is still collected.
        assert!(
            !item.properties.contains_key("headline"),
            "deep headline past the cap must not be attributed: {:?}",
            item.properties
        );
        assert_eq!(
            item.properties.get("after"),
            Some(&vec!["AfterSibling".to_string()])
        );
    }

    #[test]
    fn test_extract_structured_deep_div_chain() {
        assert_deep_chain_structured(&extract_deep_chain_structured("div", 4_000));
    }

    #[test]
    fn test_extract_structured_deep_span_chain_100k() {
        assert_deep_chain_structured(&extract_deep_chain_structured("span", 100_000));
    }

    #[test]
    #[ignore = "html5ever checks the p-in-button-scope for every <div> start tag by scanning the open-element stack, so parsing is O(depth^2): measured 31s for 16k divs in debug (~20min extrapolated at 100k). Run explicitly with --ignored, preferably --release."]
    fn test_extract_structured_deep_div_chain_100k() {
        assert_deep_chain_structured(&extract_deep_chain_structured("div", 100_000));
    }

    #[test]
    fn test_collect_properties_depth_boundary_255_256_257() {
        // The headline span sits at depth n+1 below the itemscope div:
        // depth 256 (n=255) is attributed, depth 257+ (n=256, n=257)
        // is past the cap. The sibling after the chain is attributed
        // in every case.
        for (n, attributed) in [(255, true), (256, false), (257, false)] {
            let html = format!(
                "<html><body><div itemscope itemtype=\"https://schema.org/Article\">{}<span itemprop=\"headline\">DeepHeadline</span>{}<span itemprop=\"after\">AfterSibling</span></div></body></html>",
                "<div>".repeat(n),
                "</div>".repeat(n)
            );

            let data = extract_structured("https://example.com/boundary", &html);
            assert_eq!(data.microdata.len(), 1, "n={n}");
            let item = &data.microdata[0];
            assert_eq!(
                item.properties.get("after"),
                Some(&vec!["AfterSibling".to_string()]),
                "n={n} sibling must always be attributed"
            );
            if attributed {
                assert_eq!(
                    item.properties.get("headline"),
                    Some(&vec!["DeepHeadline".to_string()]),
                    "n={n} headline at the cap must be attributed"
                );
            } else {
                assert!(
                    !item.properties.contains_key("headline"),
                    "n={n} headline past the cap must not be attributed: {:?}",
                    item.properties
                );
            }
        }
    }

    #[test]
    fn test_extract_structured_mixed_deep_tags() {
        let cycle = ["div", "span", "section", "article"];
        let mut html =
            String::from("<html><body><div itemscope itemtype=\"https://schema.org/Article\">");
        let mut tags: Vec<&str> = Vec::new();
        for i in 0..4_000 {
            let tag = cycle[i % cycle.len()];
            tags.push(tag);
            html.push_str(&format!("<{tag}>"));
        }
        html.push_str("<span itemprop=\"headline\">MixedDeepHeadline</span>");
        for tag in tags.iter().rev() {
            html.push_str(&format!("</{tag}>"));
        }
        html.push_str("<span itemprop=\"after\">MixedAfter</span></div></body></html>");

        let data = extract_structured("https://example.com/mixed-deep", &html);
        assert_eq!(data.microdata.len(), 1);
        let item = &data.microdata[0];
        assert_eq!(
            item.properties.get("after"),
            Some(&vec!["MixedAfter".to_string()])
        );
        assert!(!item.properties.contains_key("headline"));
    }
}
