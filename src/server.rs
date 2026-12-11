//! MCP server entry: `AppServer` with `ping`, `server_info`, `engines`, `search`, `fetch`,
//! `fetch_batch`, `research`, `cache_search`, `extract_structured`, `compare`, `download`,
//! and `read_doc` tools.
//! Implemented with rmcp 3.12.1 macros (`#[tool_router]`, `#[tool_handler]`).

use crate::VERSION;
use crate::agent::{Backend, format_answer, parse_backend, rank_pages_by_query_limited, summarize};
use crate::aggregator::{Aggregator, AggregatorOptions, EngineStats};
use crate::cache::Cache;
use crate::cache_search::{
    CacheSearchItem, CacheSearchOptions, format_cache_search, search_cached,
};
use crate::categories::{SearchCategory, SearchFilters};
use crate::compare::{CompareOptions, compare, format_compare};
use crate::config::AppConfig;
use crate::documents::{ReadDocOptions, format_read_doc, read_doc};
use crate::download::{DownloadOptions, download as download_file};
use crate::engines::EngineRegistry;
use crate::error::AppError;
use crate::fetcher::{FetchOptions, FetchedPage, Fetcher};
use crate::formatting::{
    OutputFormat, SearchResultView, estimate_tokens, format_fetched_page, format_search_results,
};
use crate::httpfetch::HttpFetcher;
use crate::keystore::Keystore;
use crate::paper_graph::{
    Direction, PaperGraphOptions, fetch_paper_graph_with_config, format_paper_graph,
    resolve_identifier,
};
use crate::prewarm::prewarm;
use crate::ratelimit::TokenBucket;
use crate::research::{ResearchOptions, format_research};
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock, ErrorData, ServerCapabilities, ServerConfig};
use rmcp::transport::stdio;
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;

/// The application server. Cloneable so rmcp can serve multiple connections.
#[derive(Debug, Clone)]
pub struct AppServer {
    tool_router: ToolRouter<Self>,
    started_at: Instant,
    config: AppConfig,
    engine_registry: Arc<EngineRegistry>,
    cache: Arc<Cache>,
    fetcher: Arc<Fetcher>,
    keystore: Arc<Keystore>,
    aggregator: Arc<Aggregator>,
    engine_stats: Arc<EngineStats>,
}

impl Default for AppServer {
    fn default() -> Self {
        // Test-only convenience: production code goes through `AppServer::new`
        // and propagates construction errors instead of panicking.
        Self::new(AppConfig::default()).expect("default AppServer is test-only")
    }
}

impl AppServer {
    /// Build the server, propagating configuration/cache/session errors.
    pub fn new(config: AppConfig) -> Result<Self, AppError> {
        Self::new_with_engine_stats(config, Arc::new(EngineStats::new()))
    }

    /// Build the server recording into the shared `engine_stats` (the same
    /// handle the admin page reports from).
    pub fn new_with_engine_stats(
        config: AppConfig,
        engine_stats: Arc<EngineStats>,
    ) -> Result<Self, AppError> {
        let engine_registry = Arc::new(EngineRegistry::pool_with_config(&config));

        // Create cache
        let cache = Arc::new(Cache::new(&config)?);

        // Startup prewarm (never fails the server start)
        if config.cache.prewarm_enabled {
            if let Err(e) = prewarm(&cache) {
                tracing::warn!(error = %e, "cache prewarm failed, continuing without prewarm");
            }
        }

        // Create fetcher (owns its own redirect-safe HTTP client)
        let fetcher = Arc::new(Fetcher::new(&config, Arc::clone(&cache))?);

        // One long-lived aggregator for the whole server lifetime: its
        // circuit breakers and rate limiter persist across requests.
        // Per-request choices are passed via `search_with_options`.
        let aggregator = Arc::new(
            Aggregator::new_with_engine_stats(
                Arc::clone(&engine_registry),
                Arc::new(TokenBucket::from_config(&config)),
                &config.health,
                AggregatorOptions::default(),
                Arc::clone(&engine_stats),
            )
            .with_search_cache(Arc::clone(&cache)),
        );

        Ok(Self {
            tool_router: Self::tool_router(),
            started_at: Instant::now(),
            engine_registry,
            config: config.clone(),
            cache,
            fetcher,
            keystore: Arc::new(Keystore::new(config.keystore.path.clone())),
            aggregator,
            engine_stats,
        })
    }

    /// Returns a reference to the loaded application configuration.
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// Returns a reference to the engine registry.
    pub fn engine_registry(&self) -> &EngineRegistry {
        &self.engine_registry
    }

    /// Returns a reference to the cache.
    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    /// Returns a reference to the fetcher.
    pub fn fetcher(&self) -> &Fetcher {
        &self.fetcher
    }

    /// Returns a reference to the keystore.
    pub fn keystore(&self) -> &Keystore {
        &self.keystore
    }

    /// Shared per-engine statistics recorded by every search aggregator
    /// built from this server. Pass the same handle into the admin page
    /// (`AdminState` / `start_admin_with_engine_stats`) so `/api/status`
    /// reports the live counters.
    pub fn engine_stats(&self) -> Arc<EngineStats> {
        Arc::clone(&self.engine_stats)
    }

    /// The single long-lived aggregator shared by every search, research
    /// and ask request. Its circuit breakers and rate limiter persist
    /// across requests; pass the same handle into the admin page
    /// (`start_admin_with_aggregator`) so `/api/status` reports live
    /// circuit states.
    pub fn aggregator(&self) -> Arc<Aggregator> {
        Arc::clone(&self.aggregator)
    }
}

/// Arguments for the `ping` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PingArgs {
    #[serde(default)]
    echo: Option<String>,
}

/// Result shape for `server_info`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ServerInfoResult {
    name: String,
    version: String,
}

/// Engine information returned by the `engines` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EngineInfo {
    name: String,
    description: String,
    categories: Vec<String>,
}

/// Result shape for `engines` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EnginesResult {
    engines: Vec<EngineInfo>,
}

/// Arguments for the `search` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchArgs {
    /// Search query string.
    pub query: String,
    /// Maximum number of results to return (default: 10).
    #[serde(default)]
    pub max_results: Option<usize>,
    /// Filter by categories.
    #[serde(default)]
    pub categories: Option<Vec<SearchCategory>>,
    /// Include only results from these domains.
    #[serde(default)]
    pub include_domains: Option<Vec<String>>,
    /// Exclude results from these domains.
    #[serde(default)]
    pub exclude_domains: Option<Vec<String>>,
    /// Include only results containing this text (case-insensitive).
    #[serde(default)]
    pub include_text: Option<String>,
    /// Exclude results containing this text (case-insensitive).
    #[serde(default)]
    pub exclude_text: Option<String>,
    /// Freshness filter: "วันนี้", "สัปดาห์นี้", "เดือนนี้", "ทั้งหมด".
    #[serde(default)]
    pub freshness: Option<String>,
    /// Output format: "json" (default) or "markdown".
    #[serde(default)]
    pub format: Option<String>,
}

/// Arguments for the `fetch` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FetchArgs {
    /// URL to fetch.
    pub url: String,
    /// Maximum characters to return (optional, overrides config).
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Force browser rendering as the primary result when the browser
    /// backend is enabled and available (default false).
    #[serde(default)]
    pub force_browser: bool,
    /// Output format: "json" (default) or "markdown".
    #[serde(default)]
    pub format: Option<String>,
}

/// Arguments for the `fetch_batch` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FetchBatchArgs {
    /// URLs to fetch.
    pub urls: Vec<String>,
    /// Maximum characters per URL (optional, overrides config).
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Force browser rendering as the primary result when the browser
    /// backend is enabled and available (default false).
    #[serde(default)]
    pub force_browser: bool,
    /// Output format: "json" (default) or "markdown".
    #[serde(default)]
    pub format: Option<String>,
}

/// Arguments for the `research` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ResearchArgs {
    /// Search query string.
    pub query: String,
    /// Number of pages to fetch (1..=10, default: 5).
    #[serde(default)]
    pub max_results: Option<usize>,
    /// Maximum characters per fetched page (optional, overrides config).
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Output format: "markdown" (default) or "json".
    #[serde(default)]
    pub format: Option<String>,
}

/// Arguments for the `cache_search` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CacheSearchArgs {
    /// Text to search inside cached pages.
    pub query: String,
    /// Maximum results (1..=50, default 10).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Output format: "json" (default) or "markdown".
    #[serde(default)]
    pub format: Option<String>,
}

/// Arguments for the `extract_structured` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExtractStructuredArgs {
    /// URL of the HTML page to inspect.
    pub url: String,
    /// Output format: "json" (default) or "markdown".
    #[serde(default)]
    pub format: Option<String>,
}

/// Arguments for the `compare` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CompareArgs {
    /// URLs to compare (2..=10).
    pub urls: Vec<String>,
    /// Maximum characters per URL (optional, overrides config).
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Output format: "json" (default) or "markdown".
    #[serde(default)]
    pub format: Option<String>,
}

/// Arguments for the `download` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DownloadArgs {
    /// URL of the file to download.
    pub url: String,
    /// Optional file name to save as (sanitized; collisions get a numeric suffix).
    #[serde(default)]
    pub filename: Option<String>,
    /// Maximum bytes to download (optional, defaults to the configured cap).
    #[serde(default)]
    pub max_bytes: Option<u64>,
    /// Resume an interrupted download from the existing `.part` file via
    /// HTTP Range when available (default false: always start over).
    #[serde(default)]
    pub resume: bool,
}

/// Arguments for the `read_doc` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ReadDocArgs {
    /// URL (http/https) or local file path inside the doc sandbox.
    #[serde(default)]
    pub source: Option<String>,
    /// Maximum characters to return (optional, defaults to RUSH_SEARCH_MAX_CONTENT_CHARS).
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Output format: "json" or "markdown" (default markdown).
    #[serde(default)]
    pub format: Option<String>,
}

/// Arguments for the `ask` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AskArgs {
    /// Search query string.
    pub query: String,
    /// Maximum number of pages to summarize (1..=5, default: 3).
    #[serde(default)]
    pub max_results: Option<usize>,
    /// Output format: "markdown" (default) or "json".
    #[serde(default)]
    pub format: Option<String>,
}

/// One source cited in an `ask` answer.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AskSource {
    pub title: String,
    pub url: String,
}

/// Structured JSON result for `ask`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AskResult {
    pub query: String,
    pub answer: String,
    pub sources: Vec<AskSource>,
}

/// Arguments for the `paper_graph` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PaperGraphArgs {
    /// DOI, arXiv ID, OpenAlex ID, or URL of the academic work.
    pub identifier: String,
    /// Direction: "references", "citations", or "both" (default "both").
    #[serde(default)]
    pub direction: Option<String>,
    /// Maximum number of references/citations to return (1..=50, default 20).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Output format: "json" (default) or "markdown".
    #[serde(default)]
    pub format: Option<String>,
}

/// Result shape for `fetch` and `fetch_batch` tools.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FetchedPageResult {
    pub url: String,
    pub content: String,
    pub content_type: String,
    pub title: Option<String>,
    pub metadata: std::collections::HashMap<String, String>,
    pub hash: String,
}

impl From<crate::fetcher::FetchedPage> for FetchedPageResult {
    fn from(page: crate::fetcher::FetchedPage) -> Self {
        Self {
            url: page.url,
            content: page.content,
            content_type: page.content_type,
            title: page.title,
            metadata: page.metadata,
            hash: page.hash,
        }
    }
}

/// Serialize a tool result into a successful text `CallToolResult`.
///
/// Serialization failures become a JSON-RPC internal error instead of a panic.
fn json_result<T: Serialize>(value: &T) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string(value).map_err(|e| {
        ErrorData::new(
            rmcp::model::ErrorCode(-32603),
            format!("failed to serialize tool result: {e}"),
            None,
        )
    })?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

/// Wrap a pre-rendered text body into a successful `CallToolResult`.
fn text_result(text: String) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

/// Map the optional `format` argument to an [`OutputFormat`].
///
/// An unparsable value becomes a JSON-RPC invalid-params error (`-32602`).
fn parse_output_format(
    raw: Option<&str>,
    default: OutputFormat,
) -> Result<OutputFormat, ErrorData> {
    match raw {
        None => Ok(default),
        Some(value) => OutputFormat::parse(value)
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32602), e.to_string(), None)),
    }
}

impl From<SearchArgs> for AggregatorOptions {
    fn from(args: SearchArgs) -> Self {
        let filters = SearchFilters {
            categories: args.categories,
            include_domains: args.include_domains,
            exclude_domains: args.exclude_domains,
            include_text: args.include_text,
            exclude_text: args.exclude_text,
            freshness: args.freshness,
        };

        Self {
            max_results: args.max_results.unwrap_or(10),
            filters: Some(filters),
            ..Default::default()
        }
    }
}

/// Search result item for MCP response.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchResultItem {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub engine: String,
    pub rank: usize,
    pub category: String,
    pub published: Option<String>,
}

/// Result shape for `search` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchResultResponse {
    pub results: Vec<SearchResultItem>,
    pub query: String,
    pub total: usize,
}

/// Map MCP search result items into the render-only view used by the Markdown
/// formatter, preserving every field (title, url, snippet, engine, rank,
/// category, published).
fn search_views(items: Vec<SearchResultItem>) -> Vec<SearchResultView> {
    items
        .into_iter()
        .map(|item| SearchResultView {
            title: item.title,
            url: item.url,
            snippet: item.snippet,
            engine: item.engine,
            rank: item.rank,
            category: item.category,
            published: item.published,
        })
        .collect()
}

#[tool_router(router = tool_router)]
impl AppServer {
    /// Respond with `pong`. Useful for connectivity checks.
    /// Accepts an optional `echo` field which is appended after `pong:`.
    #[tool(
        name = "ping",
        description = "Respond with `pong`. Optionally accepts `echo` (string) to append after `pong:`. Returns uptime_ms."
    )]
    async fn ping(&self, params: Parameters<PingArgs>) -> Result<CallToolResult, ErrorData> {
        let echo = params.0.echo.as_deref().unwrap_or("");
        let uptime_ms = self.started_at.elapsed().as_millis();
        let text = if echo.is_empty() {
            format!("pong (uptime_ms={})", uptime_ms)
        } else {
            format!("pong: {echo} (uptime_ms={})", uptime_ms)
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    /// Return server identity.
    #[tool(
        name = "server_info",
        description = "Return server identity (name, version). No arguments."
    )]
    async fn server_info(&self) -> Result<CallToolResult, ErrorData> {
        let info = ServerInfoResult {
            name: "rush-search".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        };
        json_result(&info)
    }

    /// List all available search engines with their descriptions and categories.
    #[tool(
        name = "engines",
        description = "List all registered search engines with their names, descriptions, and categories."
    )]
    async fn engines(&self) -> Result<CallToolResult, ErrorData> {
        let engines: Vec<EngineInfo> = self
            .engine_registry
            .iter()
            .map(|engine| EngineInfo {
                name: engine.name().to_string(),
                description: engine.description().to_string(),
                categories: engine.categories().iter().map(|c| c.to_string()).collect(),
            })
            .collect();

        let result = EnginesResult { engines };
        json_result(&result)
    }

    /// Search across multiple engines with RRF fusion, dedup, and filtering.
    #[tool(
        name = "search",
        description = "Use when you need ranked links plus snippets across multiple engines (RRF fusion, dedup, filters). Returns JSON by default; pass format=\"markdown\" for readable text. Do not use when you need full page content — use `research` or `fetch` instead."
    )]
    async fn search(&self, params: Parameters<SearchArgs>) -> Result<CallToolResult, ErrorData> {
        let args = params.0;
        let query = args.query.clone();
        let format = parse_output_format(args.format.as_deref(), OutputFormat::Json)?;

        // Build aggregator options from search args
        let mut options: AggregatorOptions = args.into();
        options.concurrency_limit = self.config.network.max_concurrent_fetch;

        let results = self
            .aggregator
            .search_with_options(&query, &options)
            .await
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        let items: Vec<SearchResultItem> = results
            .into_iter()
            .map(|r| SearchResultItem {
                title: r.title,
                url: r.url,
                snippet: r.snippet,
                engine: r.engine,
                rank: r.rank,
                category: r
                    .category
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "web".to_string()),
                published: r.published.map(|dt| dt.to_rfc3339()),
            })
            .collect();

        match format {
            OutputFormat::Json => {
                let total = items.len();
                let response = SearchResultResponse {
                    results: items,
                    query,
                    total,
                };
                json_result(&response)
            }
            OutputFormat::Markdown => {
                let views = search_views(items);
                text_result(format_search_results(
                    &query,
                    &views,
                    OutputFormat::Markdown,
                ))
            }
        }
    }

    /// Fetch a single URL and return extracted content as Markdown.
    #[tool(
        name = "fetch",
        description = "Use when you already have one URL and need its extracted main content. Applies SSRF guard, reader-mode extraction for HTML, and caching. Pass force_browser=true to prefer the headless-browser render when the browser backend is enabled and available (falls back to the HTTP result otherwise). Returns JSON by default; pass format=\"markdown\" for readable text. For several URLs use `fetch_batch`; to search-and-fetch use `research`."
    )]
    async fn fetch(&self, params: Parameters<FetchArgs>) -> Result<CallToolResult, ErrorData> {
        let args = params.0;
        let format = parse_output_format(args.format.as_deref(), OutputFormat::Json)?;
        let url = args.url;

        let page = self
            .fetcher
            .fetch_with_options(
                &url,
                &FetchOptions {
                    max_chars: args.max_chars,
                    force_browser: args.force_browser,
                },
            )
            .await
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        match format {
            OutputFormat::Json => {
                let result = FetchedPageResult::from(page);
                json_result(&result)
            }
            OutputFormat::Markdown => {
                text_result(format_fetched_page(&page, OutputFormat::Markdown))
            }
        }
    }

    /// Fetch multiple URLs concurrently and return extracted content as Markdown.
    #[tool(
        name = "fetch_batch",
        description = "Use when you have several known URLs and need their extracted content in one call (bounded by max_concurrent_fetch, max 50 URLs). Applies SSRF guard, reader-mode extraction for HTML, and caching. Pass force_browser=true to prefer the headless-browser render per URL when the browser backend is enabled and available (falls back to the HTTP result otherwise). Returns a JSON array by default; pass format=\"markdown\" for readable text."
    )]
    async fn fetch_batch(
        &self,
        params: Parameters<FetchBatchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = params.0;
        let format = parse_output_format(args.format.as_deref(), OutputFormat::Json)?;
        let urls = args.urls;

        if urls.is_empty() {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                "urls array must not be empty".to_string(),
                None,
            ));
        }

        if urls.len() > 50 {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                "maximum 50 URLs allowed per batch".to_string(),
                None,
            ));
        }

        // Override max_chars / force_browser if provided
        let results = self
            .fetcher
            .fetch_batch_with_options(
                &urls,
                &FetchOptions {
                    max_chars: args.max_chars,
                    force_browser: args.force_browser,
                },
            )
            .await;

        match format {
            OutputFormat::Markdown => {
                let mut out = format!("# Fetched {} page(s)\n", urls.len());
                for (url, result) in urls.iter().zip(results.iter()) {
                    out.push('\n');
                    match result {
                        Ok(page) => {
                            let heading = page.title.as_deref().unwrap_or(url);
                            out.push_str(&format!("## {heading}\n\n"));
                            out.push_str(&format!("URL: {url}\n\n"));
                            out.push_str(&page.content);
                            out.push_str(&format!(
                                "\n\n_content_type: {} · chars: {} · ~{} tokens_\n",
                                page.content_type,
                                page.content.chars().count(),
                                estimate_tokens(&page.content)
                            ));
                        }
                        Err(e) => {
                            out.push_str(&format!("## {url}\n\nError: {e}\n"));
                        }
                    }
                }
                text_result(out)
            }
            OutputFormat::Json => {
                // Convert results to a serializable format that includes errors
                #[derive(Serialize)]
                struct FetchBatchResponseItem {
                    url: String,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    content: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    content_type: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    title: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    metadata: Option<std::collections::HashMap<String, String>>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    hash: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    error: Option<String>,
                }

                let response: Vec<FetchBatchResponseItem> = urls
                    .into_iter()
                    .zip(results.into_iter())
                    .map(|(url, result)| match result {
                        Ok(page) => FetchBatchResponseItem {
                            url,
                            content: Some(page.content),
                            content_type: Some(page.content_type),
                            title: page.title,
                            metadata: Some(page.metadata),
                            hash: Some(page.hash),
                            error: None,
                        },
                        Err(e) => FetchBatchResponseItem {
                            url,
                            content: None,
                            content_type: None,
                            title: None,
                            metadata: None,
                            hash: None,
                            error: Some(e.to_string()),
                        },
                    })
                    .collect();

                json_result(&response)
            }
        }
    }

    /// Search and fetch the top results' content in one pass.
    #[tool(
        name = "research",
        description = "Use when you want search results AND their full page content in a single call (search + fetch combined). Fetches up to max_results pages (1..=10) and returns markdown by default; pass format=\"json\" for structured data. Do not use when you only need links/snippets (use `search`) or already have a URL (use `fetch`)."
    )]
    async fn research(
        &self,
        params: Parameters<ResearchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = params.0;

        if args.query.trim().is_empty() {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                "query must not be empty".to_string(),
                None,
            ));
        }

        let max_results = args.max_results.unwrap_or(5);
        if !(1..=10).contains(&max_results) {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                format!("max_results must be between 1 and 10 (got {max_results})"),
                None,
            ));
        }

        let format = parse_output_format(args.format.as_deref(), OutputFormat::Markdown)?;

        let options = AggregatorOptions {
            max_results,
            concurrency_limit: self.config.network.max_concurrent_fetch,
            ..Default::default()
        };

        let research_options = ResearchOptions {
            max_pages: max_results,
            max_chars_per_page: args.max_chars,
        };

        let items = crate::research::research_with_search_options(
            &self.aggregator,
            &self.fetcher,
            &args.query,
            &research_options,
            &options,
        )
        .await
        .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        text_result(format_research(&args.query, &items, format))
    }

    /// Full-text search the content of pages already cached locally (SQLite FTS5).
    #[tool(
        name = "cache_search",
        description = "Use when you want to full-text search the content of pages already fetched and cached locally (SQLite FTS5). Returns only cached, unexpired pages. Do not use for live web search (use `search`) or fetching a new URL (use `fetch`)."
    )]
    async fn cache_search(
        &self,
        params: Parameters<CacheSearchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = params.0;

        if args.query.trim().is_empty() {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                "query must not be empty".to_string(),
                None,
            ));
        }

        let limit = args.limit.unwrap_or(10);
        if !(1..=50).contains(&limit) {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                format!("limit must be between 1 and 50 (got {limit})"),
                None,
            ));
        }

        let format = parse_output_format(args.format.as_deref(), OutputFormat::Json)?;

        let options = CacheSearchOptions { limit };
        let items = search_cached(&self.cache, &args.query, &options)
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        match format {
            OutputFormat::Json => {
                #[derive(Serialize)]
                struct CacheSearchResponse<'a> {
                    query: &'a str,
                    total: usize,
                    results: &'a [CacheSearchItem],
                }

                let response = CacheSearchResponse {
                    query: &args.query,
                    total: items.len(),
                    results: &items,
                };
                json_result(&response)
            }
            OutputFormat::Markdown => text_result(format_cache_search(
                &args.query,
                &items,
                OutputFormat::Markdown,
            )),
        }
    }

    /// Extract JSON-LD, Open Graph, Twitter Card and microdata from an HTML page.
    #[tool(
        name = "extract_structured",
        description = "Use when you need page metadata and structured data (JSON-LD, Open Graph, Twitter Card, microdata) from an HTML page. Fetches the HTML with the SSRF guard (5 MiB cap) and returns JSON by default or readable markdown; non-HTML content types are rejected. Do not use for the page's main text (use `fetch`) or for live search (use `search`)."
    )]
    async fn extract_structured(
        &self,
        params: Parameters<ExtractStructuredArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = params.0;

        if args.url.trim().is_empty() {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                "url must not be empty".to_string(),
                None,
            ));
        }

        let format = parse_output_format(args.format.as_deref(), OutputFormat::Json)?;

        let fetcher = HttpFetcher::from_config(&self.config)
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        let (html, content_type) = fetcher
            .fetch_text_with_type(&args.url, 5 * 1024 * 1024)
            .await
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        if let Some(content_type) = content_type {
            let mime = content_type
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if mime != "text/html" && mime != "application/xhtml+xml" {
                return Err(ErrorData::new(
                    rmcp::model::ErrorCode(-32603),
                    format!("unsupported content-type \"{mime}\": expected HTML"),
                    None,
                ));
            }
        }

        let data = crate::structured::extract_structured(&args.url, &html);
        match format {
            OutputFormat::Json => json_result(&data),
            OutputFormat::Markdown => {
                text_result(crate::structured::format_structured(&data, format))
            }
        }
    }

    /// Fetch 2–10 URLs and compare their content.
    #[tool(
        name = "compare",
        description = "Use when you need to compare several pages (2–10 URLs) and see how similar or different their content is: per-page size, pairwise Jaccard similarity, terms shared by every page, and terms unique to each page. This is a lexical comparison, not an AI summary. For a single page's content use `fetch`."
    )]
    async fn compare(&self, params: Parameters<CompareArgs>) -> Result<CallToolResult, ErrorData> {
        let args = params.0;

        if !(2..=10).contains(&args.urls.len()) {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                format!(
                    "urls must contain between 2 and 10 entries (got {})",
                    args.urls.len()
                ),
                None,
            ));
        }

        if args.urls.iter().any(|url| url.trim().is_empty()) {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                "urls must not contain empty entries".to_string(),
                None,
            ));
        }

        if let Some(max_chars) = args.max_chars {
            if max_chars < 1 {
                return Err(ErrorData::new(
                    rmcp::model::ErrorCode(-32602),
                    format!("max_chars must be at least 1 (got {max_chars})"),
                    None,
                ));
            }
        }

        let format = parse_output_format(args.format.as_deref(), OutputFormat::Json)?;
        let options = CompareOptions {
            max_chars: args.max_chars,
        };
        let report = compare(&self.fetcher, &args.urls, &options).await;

        match format {
            OutputFormat::Json => json_result(&report),
            OutputFormat::Markdown => text_result(format_compare(&report, format)),
        }
    }

    /// Download a file into the server's sandboxed download directory.
    #[tool(
        name = "download",
        description = "Use when you need to save a file (not HTML) into the server's download folder. Applies the SSRF guard on every redirect hop, enforces the configured size cap (RUSH_SEARCH_MAX_DOWNLOAD_BYTES), never overwrites an existing file (collisions get a numeric suffix), and returns the absolute path, byte count, SHA-256 and content type. Pass resume=true to continue an interrupted transfer from the existing `.part` file via HTTP Range. Do not use for web page content — use `fetch` instead."
    )]
    async fn download(
        &self,
        params: Parameters<DownloadArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = params.0;

        if args.url.trim().is_empty() {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                "url must not be empty".to_string(),
                None,
            ));
        }

        if let Some(max_bytes) = args.max_bytes {
            if max_bytes == 0 {
                return Err(ErrorData::new(
                    rmcp::model::ErrorCode(-32602),
                    "max_bytes must be at least 1 (got 0)".to_string(),
                    None,
                ));
            }
            let configured_max = self.config.safety.max_download_bytes;
            if max_bytes > configured_max {
                return Err(ErrorData::new(
                    rmcp::model::ErrorCode(-32602),
                    format!(
                        "max_bytes must not exceed RUSH_SEARCH_MAX_DOWNLOAD_BYTES ({configured_max}); got {max_bytes}"
                    ),
                    None,
                ));
            }
        }

        let fetcher = HttpFetcher::from_config(&self.config)
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        let options = DownloadOptions {
            max_bytes: args.max_bytes,
            resume: args.resume,
        };
        let result = download_file(
            &fetcher,
            &self.config,
            &args.url,
            args.filename.as_deref(),
            &options,
        )
        .await
        .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        json_result(&result)
    }

    /// Read text from a PDF or DOCX document (URL via SSRF guard or local file in sandbox).
    #[tool(
        name = "read_doc",
        description = "Use when you need to extract text from a PDF or DOCX document. Accepts an http/https URL (SSRF-guarded) or a local file path inside RUSH_SEARCH_DOC_SANDBOX_DIR. Scanned PDFs without a text layer fall back to OCR when the external `pdftoppm` and `tesseract` tools are installed. Returns extracted text with size and truncation info. Not for HTML pages (use `fetch`) or binary download (use `download`)."
    )]
    async fn read_doc(&self, params: Parameters<ReadDocArgs>) -> Result<CallToolResult, ErrorData> {
        let args = params.0;

        let source = args.source.as_deref().unwrap_or("");
        if source.trim().is_empty() {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                "source must not be empty".to_string(),
                None,
            ));
        }

        if let Some(max_chars) = args.max_chars {
            if max_chars == 0 {
                return Err(ErrorData::new(
                    rmcp::model::ErrorCode(-32602),
                    "max_chars must be at least 1 (got 0)".to_string(),
                    None,
                ));
            }
        }

        let format = parse_output_format(args.format.as_deref(), OutputFormat::Markdown)?;

        let fetcher = HttpFetcher::from_config(&self.config)
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        let options = ReadDocOptions {
            max_chars: args.max_chars,
        };
        let result = read_doc(&fetcher, &self.config, source, &options)
            .await
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        match format {
            OutputFormat::Json => json_result(&result),
            OutputFormat::Markdown => text_result(format_read_doc(&result, format)),
        }
    }

    /// Return the references and/or citations of an academic work via OpenAlex (Crossref/Semantic Scholar fallbacks).
    #[tool(
        name = "paper_graph",
        description = "Use when you need to see the works that cite or are cited by a DOI, arXiv ID, OpenAlex work, or title text. Data comes primarily from the OpenAlex API, with Crossref root and Semantic Scholar references/citations fallbacks when OpenAlex has no match; this is not full-text search (use `search`) and not web-page metadata (use `extract_structured`). Returns JSON by default; pass format=\"markdown\" for readable text."
    )]
    async fn paper_graph(
        &self,
        params: Parameters<PaperGraphArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = params.0;

        if args.identifier.trim().is_empty() {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                "identifier must not be empty".to_string(),
                None,
            ));
        }

        let direction = match args.direction.as_deref() {
            None | Some("") => Direction::Both,
            Some(value) => Direction::parse_str(value).ok_or_else(|| {
                ErrorData::new(
                    rmcp::model::ErrorCode(-32602),
                    format!(
                        "unknown direction '{value}': expected 'references', 'citations', or 'both'"
                    ),
                    None,
                )
            })?,
        };

        let limit = args.limit.unwrap_or(20);
        if !(1..=50).contains(&limit) {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                format!("limit must be between 1 and 50 (got {limit})"),
                None,
            ));
        }

        let format = parse_output_format(args.format.as_deref(), OutputFormat::Json)?;

        // Known identifier forms are resolved for OpenAlex; free-text input
        // passes through so the Crossref title-search fallback can handle it.
        let resolved = resolve_identifier(&args.identifier)
            .unwrap_or_else(|_| args.identifier.trim().to_string());

        let options = PaperGraphOptions { limit };
        let fetcher = HttpFetcher::from_config(&self.config)
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        let graph = fetch_paper_graph_with_config(
            &fetcher,
            &self.config.paper,
            &resolved,
            direction,
            &options,
        )
        .await
        .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        match format {
            OutputFormat::Json => json_result(&graph),
            OutputFormat::Markdown => text_result(format_paper_graph(&graph, format)),
        }
    }

    /// Summarize search results with citations via the configured agent backend.
    #[tool(
        name = "ask",
        description = "Use when you want a concise summary with source citations. A larger candidate pool of fetched pages is ranked by query relevance (title matches outweigh content matches) before summarization, so citation [1] is the most relevant source. Requires an agent backend (RUSH_SEARCH_AGENT_BACKEND=api|claude-code|codex) and an API key or CLI tool. Returns Markdown by default; pass format=\"json\" for structured output. For raw search results use `search` or `research`."
    )]
    async fn ask(&self, params: Parameters<AskArgs>) -> Result<CallToolResult, ErrorData> {
        let args = params.0;

        if args.query.trim().is_empty() {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                "query must not be empty".to_string(),
                None,
            ));
        }

        let max_results = args.max_results.unwrap_or(3);
        if !(1..=5).contains(&max_results) {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32602),
                format!("max_results must be between 1 and 5 (got {max_results})"),
                None,
            ));
        }

        let format = match args.format.as_deref() {
            None | Some("") => OutputFormat::Markdown,
            Some("markdown") => OutputFormat::Markdown,
            Some("json") => OutputFormat::Json,
            Some(other) => {
                return Err(ErrorData::new(
                    rmcp::model::ErrorCode(-32602),
                    format!("unknown format '{other}': expected 'markdown' or 'json'"),
                    None,
                ));
            }
        };

        // Validate the backend before any search, so an off backend never hits an engine.
        let backend = match parse_backend(&self.config.agent.agent_backend) {
            Ok(b) => b,
            Err(_) => {
                return Err(ErrorData::new(
                    rmcp::model::ErrorCode(-32603),
                    "agent backend is off; set RUSH_SEARCH_AGENT_BACKEND=api|claude-code|codex"
                        .to_string(),
                    None,
                ));
            }
        };
        if backend == Backend::Off {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode(-32603),
                "agent backend is off; set RUSH_SEARCH_AGENT_BACKEND=api|claude-code|codex"
                    .to_string(),
                None,
            ));
        }

        // Candidate pool: search/fetch up to 3x `max_results` pages (bounded
        // by the existing search ceiling of 10), rank them by query
        // relevance, then keep the top `max_results` for summarization.
        let candidate_count = (max_results * 3).min(10);
        let options = AggregatorOptions {
            max_results: candidate_count,
            concurrency_limit: self.config.network.max_concurrent_fetch,
            ..Default::default()
        };
        let search_results = self
            .aggregator
            .search_with_options(&args.query, &options)
            .await
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        let limited: Vec<_> = search_results.into_iter().take(candidate_count).collect();
        let mut candidates: Vec<FetchedPage> = Vec::new();
        if !limited.is_empty() {
            let urls: Vec<String> = limited.iter().map(|r| r.url.clone()).collect();
            let fetched = self.fetcher.fetch_batch_with_limit(&urls, None).await;
            candidates.extend(fetched.into_iter().filter_map(|r| r.ok()));
        }
        let pages = rank_pages_by_query_limited(&args.query, &candidates, max_results);

        let http = HttpFetcher::from_config(&self.config)
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;
        let answer = summarize(&http, &self.config, &self.keystore, &args.query, &pages)
            .await
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        match format {
            OutputFormat::Json => {
                let mut sources: Vec<AskSource> = Vec::new();
                for p in &pages {
                    let title = match &p.title {
                        Some(t) => t.clone(),
                        None => p.url.clone(),
                    };
                    sources.push(AskSource {
                        title,
                        url: p.url.clone(),
                    });
                }
                let result = AskResult {
                    query: args.query,
                    answer,
                    sources,
                };
                json_result(&result)
            }
            OutputFormat::Markdown => text_result(format_answer(&args.query, &answer, &pages)),
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for AppServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(rmcp::model::Implementation::new("rush-search", VERSION))
    }
}

/// Bootstrap the stdio MCP server with the given configuration.
pub async fn serve_stdio(config: AppConfig) -> anyhow::Result<()> {
    serve_stdio_with_engine_stats(config, Arc::new(EngineStats::new())).await
}

/// Bootstrap the stdio MCP server recording into the shared `engine_stats`
/// (the same handle handed to the admin page).
pub async fn serve_stdio_with_engine_stats(
    config: AppConfig,
    engine_stats: Arc<EngineStats>,
) -> anyhow::Result<()> {
    let server = AppServer::new_with_engine_stats(config, engine_stats)?;
    serve_stdio_with_server(server).await
}

/// Bootstrap the stdio MCP server from an already-built [`AppServer`]
/// (so callers can share its aggregator/engine_stats with the admin page).
pub async fn serve_stdio_with_server(server: AppServer) -> anyhow::Result<()> {
    let service = server.serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_server_engine_stats_handle_is_shared() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let mut config = AppConfig::default();
        config.cache.cache_dir = temp.path().to_path_buf();
        config.cache.prewarm_enabled = false;
        let server = AppServer::new(config).expect("server builds");

        let first = server.engine_stats();
        let second = server.engine_stats();
        assert!(Arc::ptr_eq(&first, &second));

        first.record_failure("bing", "boom");
        let stat = second.get("bing").expect("failure recorded");
        assert_eq!(stat.failures, 1);
        assert_eq!(stat.last_error.as_deref(), Some("boom"));
    }

    #[test]
    fn test_app_server_aggregator_handle_is_shared() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let mut config = AppConfig::default();
        config.cache.cache_dir = temp.path().to_path_buf();
        config.cache.prewarm_enabled = false;
        let server = AppServer::new(config).expect("server builds");

        let first = server.aggregator();
        let second = server.aggregator();
        assert!(Arc::ptr_eq(&first, &second));

        let cloned = server.clone();
        assert!(Arc::ptr_eq(&first, &cloned.aggregator()));

        assert!(Arc::ptr_eq(&first.engine_stats(), &server.engine_stats()));

        let snapshots = first.circuit_snapshots();
        assert!(!snapshots.is_empty(), "default engines have breakers");
        assert!(
            snapshots
                .iter()
                .all(|(_, state, _)| state.as_str() == "closed"),
            "fresh breakers start closed: {snapshots:?}"
        );
    }

    #[test]
    fn test_app_server_propagates_config_to_registry_and_aggregator() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let mut config = AppConfig::default();
        config.cache.cache_dir = temp.path().to_path_buf();
        config.cache.prewarm_enabled = false;
        config.keystore.path = temp.path().join("keys.json");
        config.network.request_timeout_seconds = 9;
        config.network.user_agent = "task047-server-agent".to_string();
        config.health.engine_cooldown_seconds = 42;
        config.health.engine_failure_threshold = 5;
        let server = AppServer::new(config).expect("server builds");

        assert_eq!(server.config().health.engine_cooldown_seconds, 42);
        assert_eq!(server.config().network.request_timeout_seconds, 9);

        let fetcher = server
            .engine_registry()
            .fetcher()
            .expect("pool fetcher from config");
        assert_eq!(fetcher.config().network.request_timeout_seconds, 9);
        assert_eq!(fetcher.config().network.user_agent, "task047-server-agent");

        let aggregator = server.aggregator();
        let breaker = aggregator
            .circuit_breaker("duckduckgo")
            .expect("duckduckgo breaker");
        assert_eq!(breaker.cooldown(), std::time::Duration::from_secs(42));
        assert_eq!(breaker.failure_threshold(), 5);
    }

    #[test]
    fn test_search_views_preserves_all_fields() {
        let items = vec![
            SearchResultItem {
                title: "Alpha".to_string(),
                url: "https://example.com/a".to_string(),
                snippet: "alpha snippet".to_string(),
                engine: "duckduckgo".to_string(),
                rank: 1,
                category: "web".to_string(),
                published: Some("2026-01-02T03:04:05+00:00".to_string()),
            },
            SearchResultItem {
                title: "Bravo".to_string(),
                url: "https://example.com/b".to_string(),
                snippet: String::new(),
                engine: "bing".to_string(),
                rank: 2,
                category: "news".to_string(),
                published: None,
            },
        ];

        let views = search_views(items);
        assert_eq!(views.len(), 2);

        assert_eq!(views[0].title, "Alpha");
        assert_eq!(views[0].url, "https://example.com/a");
        assert_eq!(views[0].snippet, "alpha snippet");
        assert_eq!(views[0].engine, "duckduckgo");
        assert_eq!(views[0].rank, 1);
        assert_eq!(views[0].category, "web");
        assert_eq!(
            views[0].published.as_deref(),
            Some("2026-01-02T03:04:05+00:00")
        );

        assert_eq!(views[1].title, "Bravo");
        assert_eq!(views[1].url, "https://example.com/b");
        assert_eq!(views[1].snippet, "");
        assert_eq!(views[1].engine, "bing");
        assert_eq!(views[1].rank, 2);
        assert_eq!(views[1].category, "news");
        assert!(views[1].published.is_none());
    }

    #[test]
    fn test_search_views_render_into_markdown() {
        let items = vec![SearchResultItem {
            title: "Alpha".to_string(),
            url: "https://example.com/a".to_string(),
            snippet: "alpha snippet".to_string(),
            engine: "duckduckgo".to_string(),
            rank: 1,
            category: "web".to_string(),
            published: None,
        }];

        let views = search_views(items);
        let out = format_search_results("rust", &views, OutputFormat::Markdown);
        assert!(
            out.contains("1. [Alpha](https://example.com/a)"),
            "out: {out}"
        );
        assert!(out.contains("engine: duckduckgo"), "out: {out}");
        assert!(out.contains("category: web"), "out: {out}");
    }
}
