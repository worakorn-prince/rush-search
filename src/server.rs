//! MCP server entry: `AppServer` with `ping`, `server_info`, `engines`, and `search` tools.
//! Implemented with rmcp 3.12.1 macros (`#[tool_router]`, `#[tool_handler]`).

use crate::VERSION;
use crate::aggregator::{Aggregator, AggregatorOptions};
use crate::categories::{SearchCategory, SearchFilters};
use crate::config::AppConfig;
use crate::engines::EngineRegistry;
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
}

impl Default for AppServer {
    fn default() -> Self {
        Self::new(AppConfig::default())
    }
}

impl AppServer {
    pub fn new(config: AppConfig) -> Self {
        let engine_registry = Arc::new(EngineRegistry::default_pool());

        Self {
            tool_router: Self::tool_router(),
            started_at: Instant::now(),
            engine_registry,
            config,
        }
    }

    /// Returns a reference to the loaded application configuration.
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// Returns a reference to the engine registry.
    pub fn engine_registry(&self) -> &EngineRegistry {
        &self.engine_registry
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
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string(&info).unwrap(),
        )]))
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
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string(&result).unwrap(),
        )]))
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

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string(&response).unwrap(),
        )]))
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
    let service = AppServer::new(config).serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}
