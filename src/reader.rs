//! Reader-mode extraction: extract main content from HTML and convert to Markdown.
//!
//! Uses `scraper` for CSS selector-based heuristic extraction, removing
//! navigation, headers, footers, ads, scripts, styles, and other non-content
//! elements. Converts the cleaned HTML to a simplified Markdown representation.

use crate::error::AppError;
use scraper::{ElementRef, Html, Selector};

/// Maximum element nesting interpreted structurally during extraction.
///
/// Nesting deeper than this is flattened to its descendant text (noise
/// subtrees excluded) instead of being descended into, so a page nested
/// arbitrarily deep cannot grow the call stack or the structural walk,
/// and following siblings are still processed.
const MAX_DOM_DEPTH: usize = 256;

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
    // Parse once and work on the resulting tree directly: noise
    // subtrees are skipped during traversal, so there is no need to
    // serialize and re-parse the document (which also multiplied the
    // parser cost of pathologically nested pages).
    let document = Html::parse_document(html);

    // Extract title from <title> tag first
    let title = extract_title(&document);

    // Find main content container
    let container = find_main_content(&document);

    // Convert to markdown
    let markdown = element_tree_to_markdown(container);

    // Also extract plain text content (for search snippets etc.)
    let content = normalized_filtered_text(&container);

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

/// Append every descendant text node of `element` (noise subtrees excluded)
/// in document order, without separators between elements.
///
/// Iterative preorder walk on an explicit stack, so arbitrarily deep
/// subtrees are flattened without growing the call stack.
fn append_flattened_text(element: &ElementRef<'_>, out: &mut String) {
    let mut stack: Vec<_> = element.children().collect();
    stack.reverse();
    while let Some(node) = stack.pop() {
        if let Some(text_node) = node.value().as_text() {
            out.push_str(&text_node.text);
            continue;
        }
        let Some(element_value) = node.value().as_element() else {
            continue;
        };
        if is_noise_element_value(element_value) {
            continue;
        }
        let mut children: Vec<_> = node.children().collect();
        children.reverse();
        stack.extend(children);
    }
}

/// Collect text nodes, skipping noise subtrees, on an explicit stack.
///
/// Document order and the trailing newline after each element subtree
/// match the previous recursive walk. Elements nested deeper than
/// [`MAX_DOM_DEPTH`] below `element` are flattened with
/// [`append_flattened_text`] instead of being descended into.
fn collect_filtered_text<'a>(element: &ElementRef<'a>, out: &mut String) {
    enum Task<N> {
        Node(N, usize),
        Newline,
    }

    let mut stack: Vec<Task<_>> = Vec::new();
    let mut root_children: Vec<_> = element.children().collect();
    root_children.reverse();
    for child in root_children {
        stack.push(Task::Node(child, 1));
    }

    while let Some(task) = stack.pop() {
        match task {
            Task::Newline => out.push('\n'),
            Task::Node(node, depth) => {
                if let Some(text_node) = node.value().as_text() {
                    out.push_str(&text_node.text);
                    continue;
                }
                let Some(element_value) = node.value().as_element() else {
                    continue;
                };
                if is_noise_element_value(element_value) {
                    continue;
                }
                let Some(child_ref) = ElementRef::wrap(node) else {
                    continue;
                };
                if depth > MAX_DOM_DEPTH {
                    append_flattened_text(&child_ref, out);
                    out.push('\n');
                    continue;
                }
                stack.push(Task::Newline);
                let mut children: Vec<_> = child_ref.children().collect();
                children.reverse();
                for child in children {
                    stack.push(Task::Node(child, depth + 1));
                }
            }
        }
    }
}

/// Text content of an element with noise subtrees removed.
fn element_text_filtered(element: &ElementRef) -> String {
    let mut out = String::new();
    collect_filtered_text(element, &mut out);
    out
}

/// Find the main content container using heuristic selectors.
///
/// Noise removal happens during traversal (`is_noise_element_value`),
/// so the selected element is used as-is.
fn find_main_content<'a>(document: &'a Html) -> ElementRef<'a> {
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
                return element;
            }
        }
    }

    // Fallback: use body, but we'll filter unwanted elements during markdown conversion
    if let Ok(selector) = Selector::parse("body") {
        if let Some(element) = document.select(&selector).next() {
            return element;
        }
    }

    // Ultimate fallback: whole document
    document.root_element()
}

/// Convert an element's children to markdown with inline formatting
/// (`strong`, `em`, `code`, `a`) while preserving plain text nodes.
///
/// Iterative walk on explicit task and buffer stacks: entering a
/// formatting wrapper pushes a fresh buffer plus a close task that wraps
/// the trimmed buffer, exactly mirroring the previous recursive version.
/// Elements nested deeper than [`MAX_DOM_DEPTH`] below `element` are
/// appended as flattened filtered text without their formatting wrappers.
fn element_to_markdown_inline<'a>(element: &ElementRef<'a>) -> String {
    enum CloseKind {
        Strong,
        Emphasis,
        Code,
        Link(String),
    }
    enum Task<N> {
        Node(N, usize),
        Close(Box<CloseKind>),
    }

    let mut buffers: Vec<String> = vec![String::new()];
    let mut stack: Vec<Task<_>> = Vec::new();
    let mut root_children: Vec<_> = element.children().collect();
    root_children.reverse();
    for child in root_children {
        stack.push(Task::Node(child, 1));
    }

    while let Some(task) = stack.pop() {
        match task {
            Task::Close(kind) => {
                let text = buffers.pop().unwrap_or_default();
                let trimmed = text.trim();
                let wrapped = match *kind {
                    CloseKind::Strong => {
                        if trimmed.is_empty() {
                            String::new()
                        } else {
                            format!("**{trimmed}**")
                        }
                    }
                    CloseKind::Emphasis => {
                        if trimmed.is_empty() {
                            String::new()
                        } else {
                            format!("*{trimmed}*")
                        }
                    }
                    CloseKind::Code => {
                        if trimmed.is_empty() {
                            String::new()
                        } else {
                            format!("`{trimmed}`")
                        }
                    }
                    CloseKind::Link(href) => {
                        if trimmed.is_empty() || href.is_empty() {
                            trimmed.to_string()
                        } else {
                            format!("[{trimmed}]({href})")
                        }
                    }
                };
                if let Some(parent) = buffers.last_mut() {
                    parent.push_str(&wrapped);
                }
            }
            Task::Node(node, depth) => {
                if let Some(text_node) = node.value().as_text() {
                    if let Some(current) = buffers.last_mut() {
                        current.push_str(&text_node.text);
                    }
                    continue;
                }
                let Some(child_element) = node.value().as_element() else {
                    continue;
                };
                if is_noise_element_value(child_element) {
                    continue;
                }
                let Some(child_ref) = ElementRef::wrap(node) else {
                    continue;
                };
                if depth > MAX_DOM_DEPTH {
                    let text = element_text_filtered(&child_ref);
                    if let Some(current) = buffers.last_mut() {
                        current.push_str(&text);
                    }
                    continue;
                }
                let tag = child_element.name();
                let (skip, kind): (bool, Option<CloseKind>) = match tag {
                    "strong" | "b" => (false, Some(CloseKind::Strong)),
                    "em" | "i" => (false, Some(CloseKind::Emphasis)),
                    "code" => {
                        // Inline code only; code inside <pre> is handled by the code-block branch.
                        let in_pre = child_ref
                            .parent()
                            .and_then(|parent| parent.value().as_element())
                            .map(|parent| parent.name() == "pre")
                            .unwrap_or(false);
                        (in_pre, Some(CloseKind::Code))
                    }
                    "a" => {
                        let href = child_element.attr("href").unwrap_or("").to_string();
                        (false, Some(CloseKind::Link(href)))
                    }
                    _ => (false, None),
                };
                if skip {
                    continue;
                }
                if let Some(kind) = kind {
                    stack.push(Task::Close(Box::new(kind)));
                    buffers.push(String::new());
                }
                let mut children: Vec<_> = child_ref.children().collect();
                children.reverse();
                for child in children {
                    stack.push(Task::Node(child, depth + 1));
                }
            }
        }
    }
    buffers.pop().unwrap_or_default()
}

/// Convert an element subtree to simplified Markdown.
fn element_tree_to_markdown(root: ElementRef<'_>) -> String {
    let mut markdown = String::new();
    let mut in_code_block = false;
    let mut code_block_lang = String::new();

    // Process elements in document order on an explicit stack. Generic
    // containers expand their children onto the stack (in reverse, so
    // popping preserves document order); block elements are handled
    // atomically from their subtree text. Elements deeper than
    // MAX_DOM_DEPTH are flattened to filtered text and not descended
    // into, so following siblings are still reached.
    let mut stack: Vec<(_, usize)> = vec![(*root, 0)];
    while let Some((node, depth)) = stack.pop() {
        if let Some(text_node) = node.value().as_text() {
            let text = text_node.text.trim();
            if !text.is_empty() {
                markdown.push_str(text);
                markdown.push('\n');
            }
            continue;
        }
        let Some(element_value) = node.value().as_element() else {
            continue;
        };
        if is_noise_element_value(element_value) {
            continue;
        }
        let Some(element_owned) = ElementRef::wrap(node) else {
            continue;
        };
        let element = &element_owned;
        if depth > MAX_DOM_DEPTH {
            let text = element_text_filtered(element);
            let text = text.trim();
            if !text.is_empty() {
                markdown.push_str(text);
                markdown.push('\n');
            }
            continue;
        }
        let tag_name = element.value().name();

        match tag_name {
            // Headings
            "h1" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("# {}\n\n", text));
                }
            }
            "h2" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("## {}\n\n", text));
                }
            }
            "h3" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("### {}\n\n", text));
                }
            }
            "h4" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("#### {}\n\n", text));
                }
            }
            "h5" | "h6" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                let text = element_text_filtered(element).trim().to_string();
                if !text.is_empty() {
                    markdown.push_str(&format!("##### {}\n\n", text));
                }
            }

            // Paragraphs - process inline children (strong, em, code, a)
            "p" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                let text = element_to_markdown_inline(element);
                if !text.trim().is_empty() {
                    markdown.push_str(&format!("{}\n\n", text.trim()));
                }
            }

            // Links
            "a" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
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

                if !is_in_pre {
                    let text = element_text_filtered(element);
                    if !text.trim().is_empty() {
                        markdown.push_str(&format!("`{}`", text.trim()));
                    }
                }
            }

            // Pre-formatted / code blocks
            "pre" => {
                if in_code_block {
                    markdown.push_str("```\n");
                }
                code_block_lang.clear();

                // Check for language class on <code> child
                if let Ok(code_selector) = Selector::parse("code") {
                    if let Some(code_el) = element.select(&code_selector).next() {
                        if let Some(class) = code_el.value().attr("class") {
                            if let Some(lang) = class.strip_prefix("language-") {
                                code_block_lang = lang.to_string();
                            }
                        }
                    }
                }

                let text = element.text().collect::<String>();
                if !text.trim().is_empty() {
                    markdown.push_str(&format!("```{}\n{}\n```\n\n", code_block_lang, text.trim()));
                }
                in_code_block = false;
            }

            // Unordered lists
            "ul" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                process_list(element, &mut markdown, false, 0);
                markdown.push('\n');
            }

            // Ordered lists
            "ol" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                process_list(element, &mut markdown, true, 0);
                markdown.push('\n');
            }

            // Blockquotes
            "blockquote" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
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
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                markdown.push_str("---\n\n");
            }

            // Line breaks
            "br" => {
                markdown.push('\n');
            }

            // Images - convert to markdown image syntax
            "img" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                let alt = element.value().attr("alt").unwrap_or("");
                let src = element.value().attr("src").unwrap_or("");
                if !src.is_empty() {
                    markdown.push_str(&format!("![{}]({})\n\n", alt, src));
                }
            }

            // Tables - simplified conversion
            "table" => {
                if in_code_block {
                    markdown.push_str("```\n");
                    in_code_block = false;
                }
                process_table(element, &mut markdown);
                markdown.push('\n');
            }

            // Skip unwanted elements entirely
            "script" | "style" | "nav" | "header" | "footer" | "aside" | "noscript" | "iframe"
            | "svg" | "canvas" | "form" | "input" | "button" | "select" | "option" | "textarea"
            | "label" => {
                // Skip these entirely
            }

            // Generic containers and unknown elements: walk children so
            // direct text nodes survive. The synthetic html/head/body
            // wrappers do not count toward the nesting depth.
            _ => {
                let mut children: Vec<_> = element.children().collect();
                children.reverse();
                for child in children {
                    let child_depth = match child.value().as_element() {
                        Some(child_element)
                            if matches!(child_element.name(), "html" | "body" | "head") =>
                        {
                            depth
                        }
                        _ => depth + 1,
                    };
                    stack.push((child, child_depth));
                }
            }
        }
    }

    // Clean up: normalize whitespace
    cleanup_markdown(&markdown)
}

/// Process list elements (ul/ol), recursing into nested lists with indentation.
///
/// Iterative on an explicit stack: expanding a list pushes its item
/// tasks interleaved with nested-list tasks in document order. Lists
/// nested deeper than [`MAX_DOM_DEPTH`] are flattened to a single line
/// of whitespace-collapsed descendant text instead of item lines, so
/// deeply nested lists neither grow the call stack nor emit
/// ever-deeper indentation.
fn process_list<'a>(element: &ElementRef<'a>, markdown: &mut String, ordered: bool, depth: usize) {
    enum ListTask<'a> {
        List(ElementRef<'a>, bool, usize),
        Item(ElementRef<'a>, bool, usize, usize),
    }

    let mut stack: Vec<ListTask<'a>> = vec![ListTask::List(*element, ordered, depth)];
    while let Some(task) = stack.pop() {
        match task {
            ListTask::List(list_element, list_ordered, list_depth) => {
                if list_depth > MAX_DOM_DEPTH {
                    let text = element_text_filtered(&list_element)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !text.is_empty() {
                        markdown.push_str(&text);
                        markdown.push('\n');
                    }
                    continue;
                }
                let Ok(li_selector) = Selector::parse(":scope > li") else {
                    continue;
                };
                let mut tasks: Vec<ListTask<'a>> = Vec::new();
                for (idx, li) in list_element.select(&li_selector).enumerate() {
                    tasks.push(ListTask::Item(li, list_ordered, idx, list_depth));
                    for child in li.children() {
                        let Some(element_value) = child.value().as_element() else {
                            continue;
                        };
                        let name = element_value.name();
                        if name != "ul" && name != "ol" {
                            continue;
                        }
                        if let Some(child_ref) = ElementRef::wrap(child) {
                            tasks.push(ListTask::List(child_ref, name == "ol", list_depth + 1));
                        }
                    }
                }
                for task in tasks.into_iter().rev() {
                    stack.push(task);
                }
            }
            ListTask::Item(li, item_ordered, idx, item_depth) => {
                let text = list_item_text(&li);
                if !text.is_empty() {
                    let indent = "  ".repeat(item_depth);
                    let prefix = if item_ordered {
                        format!("{}. ", idx + 1)
                    } else {
                        "- ".to_string()
                    };
                    markdown.push_str(&format!("{}{}{}\n", indent, prefix, text));
                }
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
///
/// Only rows and cells belonging to this table are emitted: a row must
/// have `element` as its nearest ancestor table and a cell must have
/// that row as its nearest ancestor row. For tables without nesting
/// this matches the previous descendant-select walk exactly; nested
/// tables contribute their text to the containing cell instead of
/// splicing their rows into this table, which keeps deeply nested
/// tables linear instead of quadratic in rows x cells.
fn process_table(element: &scraper::ElementRef, markdown: &mut String) {
    let mut rows = Vec::new();
    let root_node = **element;

    if let Ok(tr_selector) = Selector::parse("tr") {
        for tr in element.select(&tr_selector) {
            let mut ancestor = tr.parent();
            let mut own_table = false;
            while let Some(parent) = ancestor {
                if let Some(parent_element) = parent.value().as_element() {
                    if parent_element.name() == "table" {
                        own_table = parent == root_node;
                        break;
                    }
                }
                ancestor = parent.parent();
            }
            if !own_table {
                continue;
            }
            let tr_node = *tr;
            let mut cells = Vec::new();
            if let Ok(td_selector) = Selector::parse("td, th") {
                for td in tr.select(&td_selector) {
                    let mut ancestor = td.parent();
                    let mut own_row = false;
                    while let Some(parent) = ancestor {
                        if let Some(parent_element) = parent.value().as_element() {
                            if parent_element.name() == "tr" {
                                own_row = parent == tr_node;
                                break;
                            }
                        }
                        ancestor = parent.parent();
                    }
                    if !own_row {
                        continue;
                    }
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

/// Plain text of an element subtree (for snippets/search), skipping
/// noise subtrees, with whitespace normalized.
fn normalized_filtered_text(element: &ElementRef<'_>) -> String {
    let text = element_text_filtered(element);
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
        let document = Html::parse_document(html);
        let content = normalized_filtered_text(&document.root_element());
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

    fn extract_deep_chain_html(neutral: &str, depth: usize) -> ReaderOutput {
        let html = format!(
            "<html><body>{0}<p>DeepMiddleText</p>{1}<p>SiblingAfterText</p></body></html>",
            format!("<{neutral}>").repeat(depth),
            format!("</{neutral}>").repeat(depth)
        );
        extract_main_content(&html, "https://example.com").unwrap()
    }

    fn assert_deep_chain_output(output: &ReaderOutput) {
        assert!(
            output.markdown.contains("DeepMiddleText"),
            "deep text lost: {}",
            output.markdown
        );
        assert!(
            output.markdown.contains("SiblingAfterText"),
            "sibling after deep chain lost: {}",
            output.markdown
        );
        assert!(
            output.content.contains("DeepMiddleText"),
            "{}",
            output.content
        );
        assert!(
            output.content.contains("SiblingAfterText"),
            "{}",
            output.content
        );
    }

    #[test]
    fn test_reader_deep_div_chain() {
        // Pure <div> nesting at a depth the debug test suite can parse
        // quickly (see the ignored 100k test below).
        assert_deep_chain_output(&extract_deep_chain_html("div", 4_000));
    }

    #[test]
    fn test_reader_deep_span_chain_100k() {
        assert_deep_chain_output(&extract_deep_chain_html("span", 100_000));
    }

    #[test]
    #[ignore = "html5ever checks the p-in-button-scope for every <div> start tag by scanning the open-element stack, so parsing is O(depth^2): measured 31s for 16k divs in debug (~20min extrapolated at 100k). Run explicitly with --ignored, preferably --release."]
    fn test_reader_deep_div_chain_100k() {
        assert_deep_chain_output(&extract_deep_chain_html("div", 100_000));
    }

    #[test]
    fn test_reader_depth_boundary_255_256_257() {
        // The <p> sits at depth n+1 below the synthetic body wrapper:
        // depth 256 (n=255) keeps structural formatting, depth 257+
        // (n=256 and n=257) is flattened to plain text. The sibling
        // after the chain is structural in every case.
        for (n, structural) in [(255, true), (256, false), (257, false)] {
            let html = format!(
                "<html><body>{}<p><strong>DeepWord</strong></p>{}<p><strong>SiblingWord</strong></p></body></html>",
                "<div>".repeat(n),
                "</div>".repeat(n)
            );

            let output = extract_main_content(&html, "https://example.com").unwrap();
            assert!(
                output.markdown.contains("**SiblingWord**"),
                "n={n} sibling lost formatting: {}",
                output.markdown
            );
            assert!(
                output.markdown.contains("DeepWord"),
                "n={n} deep text lost: {}",
                output.markdown
            );
            if structural {
                assert!(
                    output.markdown.contains("**DeepWord**"),
                    "n={n} expected structural formatting: {}",
                    output.markdown
                );
            } else {
                assert!(
                    !output.markdown.contains("**DeepWord**"),
                    "n={n} expected flattened text: {}",
                    output.markdown
                );
            }
        }
    }

    #[test]
    fn test_reader_mixed_deep_tags() {
        let cycle = ["div", "span", "section", "article"];
        let mut html = String::from("<html><body><main>");
        let mut tags: Vec<&str> = Vec::new();
        for i in 0..4_000 {
            let tag = cycle[i % cycle.len()];
            tags.push(tag);
            html.push_str(&format!("<{tag}>"));
        }
        html.push_str("<p>MixedDeepText</p>");
        for tag in tags.iter().rev() {
            html.push_str(&format!("</{tag}>"));
        }
        html.push_str("<p>MixedSiblingText</p></main></body></html>");

        let output = extract_main_content(&html, "https://example.com").unwrap();
        assert!(
            output.markdown.contains("MixedDeepText"),
            "deep mixed text lost: {}",
            output.markdown
        );
        assert!(
            output.markdown.contains("MixedSiblingText"),
            "mixed sibling lost: {}",
            output.markdown
        );
        assert!(
            output.content.contains("MixedDeepText"),
            "{}",
            output.content
        );
        assert!(
            output.content.contains("MixedSiblingText"),
            "{}",
            output.content
        );
    }

    #[test]
    fn test_reader_deep_nested_list() {
        let depth = 1_000;
        let mut html = String::from("<html><body>");
        for _ in 0..depth {
            html.push_str("<ul><li>LevelItem");
        }
        html.push_str("DeepListText");
        html.push_str(&"</li></ul>".repeat(depth));
        html.push_str("<p>ListSibling</p></body></html>");

        let output = extract_main_content(&html, "https://example.com").unwrap();
        assert!(
            output.markdown.contains("- LevelItem"),
            "{}",
            output.markdown
        );
        assert!(
            output.markdown.contains("DeepListText"),
            "deepest list text lost: {}",
            output.markdown
        );
        assert!(
            output.markdown.contains("ListSibling"),
            "sibling after deep list lost: {}",
            output.markdown
        );
    }

    #[test]
    fn test_reader_deep_nested_table() {
        let depth = 1_000;
        let html = format!(
            "<html><body>{}DeepCellText{}<p>TableSibling</p></body></html>",
            "<table><tr><td>".repeat(depth),
            "</td></tr></table>".repeat(depth)
        );

        let output = extract_main_content(&html, "https://example.com").unwrap();
        assert!(
            output.markdown.contains("DeepCellText"),
            "deep cell text lost: {}",
            output.markdown
        );
        assert!(
            output.markdown.contains("TableSibling"),
            "sibling after deep table lost: {}",
            output.markdown
        );
    }

    #[test]
    fn test_reader_deep_inline_wrappers_flatten_past_cap() {
        let html = format!(
            "<html><body><p>{}InlineDeepText{}</p></body></html>",
            "<strong>".repeat(1_000),
            "</strong>".repeat(1_000)
        );

        let output = extract_main_content(&html, "https://example.com").unwrap();
        assert!(
            output.markdown.contains("InlineDeepText"),
            "deep inline text lost: {}",
            output.markdown
        );
        // 256 strong wrappers stay structural (2 asterisks per side
        // each); everything deeper is flattened to plain text.
        assert_eq!(output.markdown.matches("**").count(), 512);
    }

    #[test]
    fn test_reader_deep_inline_span_chain() {
        let html = format!(
            "<html><body><p>{}SpanDeepText{}</p></body></html>",
            "<span>".repeat(5_000),
            "</span>".repeat(5_000)
        );

        let output = extract_main_content(&html, "https://example.com").unwrap();
        assert!(
            output.markdown.contains("SpanDeepText"),
            "deep span text lost: {}",
            output.markdown
        );
    }
}
