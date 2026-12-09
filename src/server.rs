//! MCP server entry: `AppServer` with `ping`, `server_info`, `engines`, `search`, `fetch`, and `fetch_batch` tools.
//! Implemented with rmcp 3.12.1 macros (`#[tool_router]`, `#[tool_handler]`).

use crate::VERSION;
use crate::aggregator::{Aggregator, AggregatorOptions};
use crate::cache::Cache;
use crate::categories::{SearchCategory, SearchFilters};
use crate::config::AppConfig;
use crate::engines::EngineRegistry;
use crate::error::AppError;
use crate::fetcher::Fetcher;
use crate::ratelimit::TokenBucket;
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
        let engine_registry = Arc::new(EngineRegistry::default_pool());

        // Create cache
        let cache = Arc::new(Cache::new(&config)?);

        // Create fetcher (owns its own redirect-safe HTTP client)
        let fetcher = Arc::new(Fetcher::new(&config, Arc::clone(&cache))?);

        Ok(Self {
            tool_router: Self::tool_router(),
            started_at: Instant::now(),
            engine_registry,
            config,
            cache,
            fetcher,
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
}

/// Arguments for the `fetch` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FetchArgs {
    /// URL to fetch.
    pub url: String,
    /// Maximum characters to return (optional, overrides config).
    #[serde(default)]
    pub max_chars: Option<usize>,
}

/// Arguments for the `fetch_batch` tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct FetchBatchArgs {
    /// URLs to fetch.
    pub urls: Vec<String>,
    /// Maximum characters per URL (optional, overrides config).
    #[serde(default)]
    pub max_chars: Option<usize>,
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
        description = "Search multiple engines concurrently, fuse results with RRF, deduplicate, and apply filters. Returns ranked results with engine attribution."
    )]
    async fn search(&self, params: Parameters<SearchArgs>) -> Result<CallToolResult, ErrorData> {
        let args = params.0;
        let query = args.query.clone();

        // Build aggregator options from search args
        let mut options: AggregatorOptions = args.into();
        options.concurrency_limit = self.config.network.max_concurrent_fetch;

        // Create a fresh aggregator with the query-specific options
        let rate_limiter = Arc::new(TokenBucket::from_config(&self.config));
        let aggregator = Aggregator::new(Arc::clone(&self.engine_registry), rate_limiter, options);

        let results = aggregator
            .search(&query)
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

        let total = items.len();
        let response = SearchResultResponse {
            results: items,
            query,
            total,
        };

        json_result(&response)
    }

    /// Fetch a single URL and return extracted content as Markdown.
    #[tool(
        name = "fetch",
        description = "Fetch a single URL and return the extracted main content as Markdown. Applies SSRF guard, reader-mode extraction for HTML, and caching."
    )]
    async fn fetch(&self, params: Parameters<FetchArgs>) -> Result<CallToolResult, ErrorData> {
        let args = params.0;
        let url = args.url;

        let page = self
            .fetcher
            .fetch_with_limit(&url, args.max_chars)
            .await
            .map_err(|e| ErrorData::new(rmcp::model::ErrorCode(-32603), e.to_string(), None))?;

        let result = FetchedPageResult::from(page);
        json_result(&result)
    }

    /// Fetch multiple URLs concurrently and return extracted content as Markdown.
    #[tool(
        name = "fetch_batch",
        description = "Fetch multiple URLs concurrently (bounded by max_concurrent_fetch) and return extracted main content as Markdown for each. Applies SSRF guard, reader-mode extraction for HTML, and caching."
    )]
    async fn fetch_batch(
        &self,
        params: Parameters<FetchBatchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = params.0;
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

        // Override max_chars if provided
        let results = self
            .fetcher
            .fetch_batch_with_limit(&urls, args.max_chars)
            .await;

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

#[tool_handler(router = self.tool_router)]
impl ServerHandler for AppServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(rmcp::model::Implementation::new("rush-search", VERSION))
    }
}

/// Bootstrap the stdio MCP server with the given configuration.
pub async fn serve_stdio(config: AppConfig) -> anyhow::Result<()> {
    let server = AppServer::new(config)?;
    let service = server.serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}
