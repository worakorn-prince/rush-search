//! Reader-mode extraction: extract main content from HTML and convert to Markdown.
//!
//! Uses `scraper` for CSS selector-based heuristic extraction, removing
//! navigation, headers, footers, ads, scripts, styles, and other non-content
//! elements. Converts the cleaned HTML to a simplified Markdown representation.

use crate::error::AppError;
use scraper::{ElementRef, Html, Selector};

/// Output from reader-mode extraction.
#[derive(Debug, Clone)]
pub struct ReaderOutput {
    /// Page title extracted from `<title>` or main heading.
    pub title: Option<String>,
    /// Main content as plain text (with basic structure preserved).
    pub content: String,
    /// Main content converted to Markdown.
    pub markdown: String,
}

/// Extract main content from HTML using heuristic CSS selectors.
///
/// Process:
/// 1. Parse HTML with `scraper`.
/// 2. Remove unwanted elements (scripts, styles, nav, header, footer, ads, etc.).
/// 3. Find the main content container using a priority list of selectors.
/// 4. Fall back to `<body>` if no specific container found.
/// 5. Convert remaining HTML to Markdown.
pub fn extract_main_content(html: &str, _url: &str) -> Result<ReaderOutput, AppError> {
    let document = Html::parse_document(html);

    // Extract title from <title> tag first
    let title = extract_title(&document);

    // Remove unwanted elements globally
    let cleaned_html = remove_unwanted_elements(&document);

    // Re-parse cleaned HTML for content extraction
    let cleaned_doc = Html::parse_document(&cleaned_html);

    // Find main content container
    let content_html = find_main_content(&cleaned_doc);

    // Convert to markdown
    let markdown = html_to_markdown(&content_html);

    // Also extract plain text content (for search snippets etc.)
    let content = extract_text_content(&content_html);

    Ok(ReaderOutput {
        title,
        content,
        markdown,
    })
}

/// Extract page title from `<title>` or first `<h1>`.
fn extract_title(document: &Html) -> Option<String> {
    // Try <title> first
    if let Ok(selector) = Selector::parse("title") {
        if let Some(el) = document.select(&selector).next() {
            let text = el.text().collect::<String>().trim().to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }

    // Fallback to first <h1>
    if let Ok(selector) = Selector::parse("h1") {
        if let Some(el) = document.select(&selector).next() {
            let text = el.text().collect::<String>().trim().to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
    }

    None
}

/// Tags whose whole subtree never carries main content.
fn is_noise_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "style"
            | "noscript"
            | "iframe"
            | "svg"
            | "canvas"
            | "form"
            | "input"
            | "button"
            | "select"
            | "option"
            | "textarea"
            | "label"
            | "nav"
            | "header"
            | "footer"
            | "aside"
            | "head"
            | "title"
            | "meta"
            | "link"
    )
}

/// True when an element (and therefore its whole subtree) is non-content noise.
///
/// Checks the tag name, the ARIA `role` attribute, and individual class tokens
/// (case-insensitively) against the reader-mode block lists.
fn is_noise_element_value(element: &scraper::node::Element) -> bool {
    let tag = element.name().to_ascii_lowercase();
    if is_noise_tag(&tag) {
        return true;
    }
    if let Some(role) = element.attr("role") {
        let role = role.to_ascii_lowercase();
        if matches!(
            role.as_str(),
            "navigation" | "banner" | "contentinfo" | "complementary" | "search"
        ) {
            return true;
        }
    }
    for class in element.classes() {
        let class = class.to_ascii_lowercase();
        if matches!(
            class.as_str(),
            "ads"
                | "ad"
                | "advertisement"
                | "adsense"
                | "sidebar"
                | "widget"
                | "cookie"
                | "newsletter"
                | "promo"
                | "banner"
                | "social"
                | "share"
                | "related"
                | "comments"
        ) {
            return true;
        }
    }
    false
}

/// [`is_noise_element_value`] for a wrapped node.
fn is_noise_element(element: &ElementRef) -> bool {
    is_noise_element_value(element.value())
}

/// Recursively collect text nodes, skipping noise subtrees.
fn collect_filtered_text(element: &ElementRef, out: &mut String) {
    for child in element.children() {
        if let Some(text_node) = child.value().as_text() {
            out.push_str(&text_node.text);
            continue;
        }
        let Some(element_value) = child.value().as_element() else {
            continue;
        };
        if is_noise_element_value(element_value) {
            continue;
        }
        if let Some(child_ref) = ElementRef::wrap(child) {
            collect_filtered_text(&child_ref, out);
            out.push('\n');
        }
    }
}

/// Text content of an element with noise subtrees removed.
fn element_text_filtered(element: &ElementRef) -> String {
    let mut out = String::new();
    collect_filtered_text(element, &mut out);
    out
}

/// Remove unwanted elements from the document and return cleaned HTML.
fn remove_unwanted_elements(document: &Html) -> String {
    // `scraper` does not support DOM mutation, so noise removal happens during
    // traversal (`is_noise_element`). This keeps the whole document here; the
    // content finder below narrows it to the main container.
    document.html()
}

/// Find the main content container using heuristic selectors.
fn find_main_content(document: &Html) -> String {
    // Priority list of selectors for main content areas
    let content_selectors = [
        "main",
        "article",
        "[role=\"main\"]",
        "#content",
        "#main",
        "#main-content",
        ".content",
        ".main-content",
        ".post",
        ".post-content",
        ".entry-content",
        ".article-content",
        ".article-body",
        ".story-body",
        ".post-body",
        ".entry",
        ".blog-post",
        "[itemprop=\"articleBody\"]",
        ".td-post-content",
    ];

    for selector_str in &content_selectors {
        if let Ok(selector) = Selector::parse(selector_str) {
            if let Some(element) = document.select(&selector).next() {
                // Found a main content container; return its inner HTML
                return element.html();
            }
        }
    }

    // Fallback: use body, but we'll filter unwanted elements during markdown conversion
    if let Ok(selector) = Selector::parse("body") {
        if let Some(element) = document.select(&selector).next() {
            return element.html();
        }
    }

    // Ultimate fallback: whole document
    document.html()
}

/// Convert an element's children to markdown with inline formatting
/// (`strong`, `em`, `code`, `a`) while preserving plain text nodes.
fn element_to_markdown_inline(element: &ElementRef) -> String {
    let mut markdown = String::new();
    for child in element.children() {
        if let Some(text_node) = child.value().as_text() {
            markdown.push_str(&text_node.text);
            continue;
        }
        let Some(child_element) = child.value().as_element() else {
            continue;
        };
        if is_noise_element_value(child_element) {
            continue;
        }
        let Some(child_ref) = ElementRef::wrap(child) else {
            continue;
        };
        let tag = child_element.name();
        match tag {
            "strong" | "b" => {
                let text = element_to_markdown_inline(&child_ref);
                if !text.trim().is_empty() {
                    markdown.push_str(&format!("**{}**", text.trim()));
                }
            }
            "em" | "i" => {
                let text = element_to_markdown_inline(&child_ref);
                if !text.trim().is_empty() {
                    markdown.push_str(&format!("*{}*", text.trim()));
                }
            }
            "code" => {
                // Inline code only; code inside <pre> is handled by the code-block branch.
                let in_pre = child_ref
                    .parent()
                    .and_then(|parent| parent.value().as_element())
                    .map(|parent| parent.name() == "pre")
                    .unwrap_or(false);
                if !in_pre {
                    let text = element_to_markdown_inline(&child_ref);
                    if !text.trim().is_empty() {
                        markdown.push_str(&format!("`{}`", text.trim()));
                    }
                }
            }
            "a" => {
                let text = element_to_markdown_inline(&child_ref);
                let href = child_element.attr("href").unwrap_or("");
                if !text.trim().is_empty() && !href.is_empty() {
                    markdown.push_str(&format!("[{}]({})", text.trim(), href));
                } else {
                    markdown.push_str(text.trim());
                }
            }
            _ => {
                // Unknown inline wrapper: keep its text content.
                markdown.push_str(&element_to_markdown_inline(&child_ref));
            }
        }
    }
    markdown
}

/// Convert HTML to simplified Markdown.
fn html_to_markdown(html: &str) -> String {
    let document = Html::parse_document(html);
    let mut markdown = String::new();
    let mut in_code_block = false;
    let mut code_block_lang = String::new();

    // Process elements in document order using a recursive function
    fn process_element(
        element: &scraper::ElementRef,
        markdown: &mut String,
        in_code_block: &mut bool,
        code_block_lang: &mut String,
    ) {
        if is_noise_element(element) {
            return;
        }
        let tag_name = element.value().name();

        match tag_name {
            // Headings
            "h1" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("# {}\n\n", text));
                }
            }
            "h2" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("## {}\n\n", text));
                }
            }
            "h3" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("### {}\n\n", text));
                }
            }
            "h4" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("#### {}\n\n", text));
                }
            }
            "h5" | "h6" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("##### {}\n\n", text));
                }
            }

            // Paragraphs - process inline children (strong, em, code, a)
            "p" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                let text = element_to_markdown_inline(element);
                if !text.trim().is_empty() {
                    markdown.push_str(&format!("{}\n\n", text.trim()));
                }
            }

            // Links
            "a" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                let href = element.value().attr("href").unwrap_or("");
                if !text.is_empty() && !href.is_empty() {
                    markdown.push_str(&format!("[{}]({})", text, href));
                } else if !text.is_empty() {
                    markdown.push_str(&text);
                }
            }

            // Strong/Bold
            "strong" | "b" => {
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("**{}**", text));
                }
            }

            // Emphasis/Italic
            "em" | "i" => {
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("*{}*", text));
                }
            }

            // Inline code
            "code" => {
                // Check if this is a code block (inside <pre>)
                let parent = element.parent();
                let is_in_pre = parent
                    .and_then(|p| p.value().as_element())
                    .map(|e| e.name() == "pre")
                    .unwrap_or(false);

                if is_in_pre {
                    // Handled by <pre> case
                    return;
                }
                let text = element_text_filtered(element);
                if !text.trim().is_empty() {
                    markdown.push_str(&format!("`{}`", text.trim()));
                }
            }

            // Pre-formatted / code blocks
            "pre" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                }
                *in_code_block = true;
                code_block_lang.clear();

                // Check for language class on <code> child
                if let Ok(code_selector) = Selector::parse("code") {
                    if let Some(code_el) = element.select(&code_selector).next() {
                        if let Some(class) = code_el.value().attr("class") {
                            if let Some(lang) = class.strip_prefix("language-") {
                                *code_block_lang = lang.to_string();
                            }
                        }
                    }
                }

                let text = element.text().collect::<String>();
                if !text.trim().is_empty() {
                    markdown.push_str(&format!("```{}\n{}\n```\n\n", code_block_lang, text.trim()));
                }
                *in_code_block = false;
            }

            // Unordered lists
            "ul" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                process_list(element, markdown, false, 0);
                markdown.push('\n');
            }

            // Ordered lists
            "ol" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                process_list(element, markdown, true, 0);
                markdown.push('\n');
            }

            // Blockquotes
            "blockquote" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    for line in text.lines() {
                        markdown.push_str(&format!("> {}\n", line.trim()));
                    }
                    markdown.push('\n');
                }
            }

            // Horizontal rule
            "hr" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                markdown.push_str("---\n\n");
            }

            // Line breaks
            "br" => {
                markdown.push('\n');
            }

            // Images - convert to markdown image syntax
            "img" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                let alt = element.value().attr("alt").unwrap_or("");
                let src = element.value().attr("src").unwrap_or("");
                if !src.is_empty() {
                    markdown.push_str(&format!("![{}]({})\n\n", alt, src));
                }
            }

            // Tables - simplified conversion
            "table" => {
                if *in_code_block {
                    markdown.push_str("```\n");
                    *in_code_block = false;
                }
                process_table(element, markdown);
                markdown.push('\n');
            }

            // Skip unwanted elements entirely
            "script" | "style" | "nav" | "header" | "footer" | "aside" | "noscript" | "iframe"
            | "svg" | "canvas" | "form" | "input" | "button" | "select" | "option" | "textarea"
            | "label" => {
                // Skip these entirely
            }

            // Generic containers - walk children so direct text nodes survive.
            "div" | "span" | "section" | "main" | "article" | "body" | "html" | "td" | "th"
            | "tr" | "thead" | "tbody" | "tfoot" | "caption" | "figure" | "figcaption"
            | "details" | "summary" | "dialog" => {
                process_children(element, markdown, in_code_block, code_block_lang);
            }

            // Unknown elements - treat like a generic container.
            _ => {
                process_children(element, markdown, in_code_block, code_block_lang);
            }
        }
    }

    // Recurse into an element's children: text nodes are kept, element children
    // are dispatched through `process_element` (which skips noise subtrees).
    fn process_children(
        element: &scraper::ElementRef,
        markdown: &mut String,
        in_code_block: &mut bool,
        code_block_lang: &mut String,
    ) {
        for child in element.children() {
            if let Some(text_node) = child.value().as_text() {
                let text = text_node.text.trim();
                if !text.is_empty() {
                    markdown.push_str(text);
                    markdown.push('\n');
                }
                continue;
            }
            let Some(element_value) = child.value().as_element() else {
                continue;
            };
            if is_noise_element_value(element_value) {
                continue;
            }
            if let Some(child_ref) = ElementRef::wrap(child) {
                process_element(&child_ref, markdown, in_code_block, code_block_lang);
            }
        }
    }

    // Start processing from the root element
    let root = document.root_element();
    process_element(
        &root,
        &mut markdown,
        &mut in_code_block,
        &mut code_block_lang,
    );

    // Clean up: normalize whitespace
    cleanup_markdown(&markdown)
}

/// Process list elements (ul/ol), recursing into nested lists with indentation.
fn process_list(element: &scraper::ElementRef, markdown: &mut String, ordered: bool, depth: usize) {
    let Ok(li_selector) = Selector::parse(":scope > li") else {
        return;
    };
    let indent = "  ".repeat(depth);
    for (idx, li) in element.select(&li_selector).enumerate() {
        let text = list_item_text(&li);
        if !text.is_empty() {
            let prefix = if ordered {
                format!("{}. ", idx + 1)
            } else {
                "- ".to_string()
            };
            markdown.push_str(&format!("{}{}{}\n", indent, prefix, text));
        }
        for child in li.children() {
            let Some(element_value) = child.value().as_element() else {
                continue;
            };
            let name = element_value.name();
            if name != "ul" && name != "ol" {
                continue;
            }
            if let Some(child_ref) = ElementRef::wrap(child) {
                process_list(&child_ref, markdown, name == "ol", depth + 1);
            }
        }
    }
}

/// Own text of a list item, excluding any nested `ul`/`ol` subtrees.
fn list_item_text(li: &scraper::ElementRef) -> String {
    let mut out = String::new();
    for child in li.children() {
        if let Some(text_node) = child.value().as_text() {
            out.push_str(&text_node.text);
            continue;
        }
        let Some(element_value) = child.value().as_element() else {
            continue;
        };
        let name = element_value.name();
        if name == "ul" || name == "ol" {
            continue;
        }
        if is_noise_element_value(element_value) {
            continue;
        }
        if let Some(child_ref) = ElementRef::wrap(child) {
            out.push_str(&element_text_filtered(&child_ref));
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Process table elements (simplified).
fn process_table(element: &scraper::ElementRef, markdown: &mut String) {
    let mut rows = Vec::new();

    if let Ok(tr_selector) = Selector::parse("tr") {
        for tr in element.select(&tr_selector) {
            let mut cells = Vec::new();
            if let Ok(td_selector) = Selector::parse("td, th") {
                for td in tr.select(&td_selector) {
                    let text = element_text_filtered(&td).trim().to_string();
                    cells.push(text);
                }
            }
            if !cells.is_empty() {
                rows.push(cells);
            }
        }
    }

    if rows.is_empty() {
        return;
    }

    // Determine column count from first row
    let col_count = rows[0].len().max(1);

    // Header row
    let header = &rows[0];
    markdown.push('|');
    for cell in header.iter().take(col_count) {
        markdown.push_str(&format!(" {} |", cell));
    }
    markdown.push_str("\n|");
    for _ in 0..col_count {
        markdown.push_str(" --- |");
    }
    markdown.push('\n');

    // Data rows
    for row in rows.iter().skip(1) {
        markdown.push('|');
        for cell in row.iter().take(col_count) {
            markdown.push_str(&format!(" {} |", cell));
        }
        markdown.push('\n');
    }
}

/// Extract plain text content (for snippets/search), skipping noise subtrees.
fn extract_text_content(html: &str) -> String {
    let document = Html::parse_document(html);
    let root = document.root_element();
    let text = element_text_filtered(&root);
    // Normalize whitespace
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Clean up markdown: normalize whitespace, remove excessive blank lines.
fn cleanup_markdown(markdown: &str) -> String {
    let mut result = String::new();
    let mut prev_blank = false;

    for line in markdown.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            if !prev_blank {
                result.push('\n');
                prev_blank = true;
            }
        } else {
            result.push_str(trimmed);
            result.push('\n');
            prev_blank = false;
        }
    }

    // Trim trailing whitespace
    result.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_simple_article() {
        let html = r#"
            <html>
                <head><title>Test Article</title></head>
                <body>
                    <header><nav>Navigation</nav></header>
                    <main>
                        <article>
                            <h1>Main Title</h1>
                            <p>This is the first paragraph.</p>
                            <p>This is the second paragraph with <strong>bold</strong> text.</p>
                            <h2>Subheading</h2>
                            <p>Content under subheading.</p>
                        </article>
                    </main>
                    <footer>Footer content</footer>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.title.is_some());
        assert_eq!(output.title.unwrap(), "Test Article");
        assert!(output.markdown.contains("# Main Title"));
        assert!(output.markdown.contains("first paragraph"));
        assert!(output.markdown.contains("**bold**"));
        assert!(output.markdown.contains("## Subheading"));
        assert!(!output.markdown.contains("Navigation"));
        assert!(!output.markdown.contains("Footer content"));
    }

    #[test]
    fn test_extract_with_code_blocks() {
        let html = r#"
            <html>
                <body>
                    <main>
                        <h1>Code Example</h1>
                        <p>Here is some code:</p>
                        <pre><code class="language-rust">fn main() { println!("hello"); }</code></pre>
                        <p>And inline <code>code</code> here.</p>
                    </main>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("```rust"));
        assert!(output.markdown.contains("fn main()"));
        assert!(output.markdown.contains("`code`"));
    }

    #[test]
    fn test_extract_with_lists() {
        let html = r#"
            <html>
                <body>
                    <main>
                        <h1>List Example</h1>
                        <ul>
                            <li>Item 1</li>
                            <li>Item 2</li>
                        </ul>
                        <ol>
                            <li>First</li>
                            <li>Second</li>
                        </ol>
                    </main>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("- Item 1"));
        assert!(output.markdown.contains("- Item 2"));
        assert!(output.markdown.contains("1. First"));
        assert!(output.markdown.contains("2. Second"));
    }

    #[test]
    fn test_extract_with_links() {
        let html = r#"
            <html>
                <body>
                    <main>
                        <p>Visit <a href="https://rust-lang.org">Rust</a> for more info.</p>
                    </main>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("[Rust](https://rust-lang.org)"));
    }

    #[test]
    fn test_extract_removes_scripts_and_styles() {
        let html = r#"
            <html>
                <head>
                    <title>Test</title>
                    <script>alert('bad');</script>
                    <style>body { color: red; }</style>
                </head>
                <body>
                    <main>
                        <p>Good content</p>
                        <script>document.write('bad');</script>
                    </main>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("Good content"));
        assert!(!output.markdown.contains("alert"));
        assert!(!output.markdown.contains("color: red"));
    }

    #[test]
    fn test_extract_fallback_to_body() {
        let html = r#"
            <html>
                <body>
                    <div class="unknown-wrapper">
                        <h1>Title</h1>
                        <p>Content in unknown wrapper</p>
                    </div>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("# Title"));
        assert!(output.markdown.contains("Content in unknown wrapper"));
    }

    #[test]
    fn test_extract_handles_images() {
        let html = r#"
            <html>
                <body>
                    <main>
                        <p>Image below:</p>
                        <img src="/image.png" alt="Test image">
                    </main>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("![Test image](/image.png)"));
    }

    #[test]
    fn test_extract_handles_blockquote() {
        let html = r#"
            <html>
                <body>
                    <main>
                        <blockquote>
                            <p>This is a quote.</p>
                            <p>Second paragraph.</p>
                        </blockquote>
                    </main>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("> This is a quote."));
        assert!(output.markdown.contains("> Second paragraph."));
    }

    #[test]
    fn test_extract_handles_table() {
        let html = r#"
            <html>
                <body>
                    <main>
                        <table>
                            <tr><th>Name</th><th>Value</th></tr>
                            <tr><td>Foo</td><td>1</td></tr>
                            <tr><td>Bar</td><td>2</td></tr>
                        </table>
                    </main>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("| Name | Value |"));
        assert!(output.markdown.contains("| --- | --- |"));
        assert!(output.markdown.contains("| Foo | 1 |"));
        assert!(output.markdown.contains("| Bar | 2 |"));
    }

    #[test]
    fn test_extract_handles_horizontal_rule() {
        let html = r#"
            <html>
                <body>
                    <main>
                        <p>Before</p>
                        <hr>
                        <p>After</p>
                    </main>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("---"));
        assert!(output.markdown.contains("Before"));
        assert!(output.markdown.contains("After"));
    }

    #[test]
    fn test_extract_with_class_based_selectors() {
        let html = r#"
            <html>
                <body>
                    <div class="content">
                        <h1 class="post-title">Article Title</h1>
                        <div class="post-content">
                            <p>Article content here.</p>
                        </div>
                    </div>
                    <div class="sidebar">Sidebar content</div>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("# Article Title"));
        assert!(output.markdown.contains("Article content here"));
        assert!(!output.markdown.contains("Sidebar content"));
    }

    #[test]
    fn test_empty_html() {
        let html = "<html><body></body></html>";
        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.title.is_none());
        assert!(output.markdown.trim().is_empty());
    }

    #[test]
    fn test_extract_text_content() {
        let html = "<html><body><main><h1>Title</h1><p>Paragraph with <strong>bold</strong> text.</p></main></body></html>";
        let content = extract_text_content(html);
        assert!(content.contains("Title"));
        assert!(content.contains("Paragraph"));
        assert!(content.contains("bold"));
        assert!(content.contains("text"));
    }

    #[test]
    fn test_reader_removes_class_and_role_noise() {
        let html = r#"
            <html>
                <body>
                    <div class="ads">BUY NOW</div>
                    <span class="advertisement">AD</span>
                    <div role="banner">BANNER</div>
                    <div role="navigation">NAV</div>
                    <div class="sidebar">SIDEBAR</div>
                    <div class="widget">WIDGET</div>
                    <main>
                        <p>Real content stays here.</p>
                        <div class="ads">BUY NOW</div>
                        <p>More <span class="advertisement">AD</span> real text.</p>
                        <div role="banner">BANNER</div>
                    </main>
                </body>
            </html>
        "#;

        let output = extract_main_content(html, "https://example.com").unwrap();
        for noise in ["BUY NOW", "AD", "BANNER", "NAV", "SIDEBAR", "WIDGET"] {
            assert!(
                !output.markdown.contains(noise),
                "markdown leaked {noise:?}: {}",
                output.markdown
            );
            assert!(
                !output.content.contains(noise),
                "content leaked {noise:?}: {}",
                output.content
            );
        }
        assert!(output.markdown.contains("Real content stays here."));
        assert!(output.markdown.contains("real text"));
        assert!(output.content.contains("Real content stays here."));
        assert!(output.content.contains("real text"));
    }

    #[test]
    fn test_reader_text_content_excludes_scripts() {
        let html = "<html><head><title>T</title></head><body><script>SECRET_TOKEN</script><style>.x{}</style><p>Real text</p></body></html>";
        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(
            !output.content.contains("SECRET_TOKEN"),
            "{}",
            output.content
        );
        assert!(!output.content.contains(".x{}"), "{}", output.content);
        assert!(output.content.contains("Real text"), "{}", output.content);
        assert!(!output.markdown.contains("SECRET_TOKEN"));
        assert!(!output.markdown.contains(".x{}"));
        assert!(output.markdown.contains("Real text"));
    }

    #[test]
    fn test_reader_preserves_direct_text_nodes() {
        let html = "<html><body><div>Plain sentence in div.</div><span>Span text.</span><p>Para text.</p></body></html>";
        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(
            output.markdown.contains("Plain sentence in div."),
            "{}",
            output.markdown
        );
        assert!(
            output.markdown.contains("Span text."),
            "{}",
            output.markdown
        );
        assert!(
            output.markdown.contains("Para text."),
            "{}",
            output.markdown
        );
        assert!(output.content.contains("Plain sentence in div."));
        assert!(output.content.contains("Span text."));
        assert!(output.content.contains("Para text."));
    }

    #[test]
    fn test_reader_nested_list_not_duplicated() {
        let html =
            "<html><body><ul><li>One</li><li>Two<ul><li>Nested</li></ul></li></ul></body></html>";
        let output = extract_main_content(html, "https://example.com").unwrap();
        assert!(output.markdown.contains("- One"), "{}", output.markdown);
        assert!(output.markdown.contains("- Two"), "{}", output.markdown);
        assert_eq!(
            output.markdown.matches("Nested").count(),
            1,
            "nested item should appear exactly once: {}",
            output.markdown
        );
    }
}
