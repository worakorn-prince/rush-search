//! MCP server entry: `AppServer` with `ping` and `server_info` tools.
//! Implemented with rmcp 3.12.1 macros (`#[tool_router]`, `#[tool_handler]`).

use crate::VERSION;
use crate::config::AppConfig;
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock, ErrorData, ServerCapabilities, ServerConfig};
use rmcp::transport::stdio;
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// The application server. Cloneable so rmcp can serve multiple connections.
#[derive(Debug, Clone)]
pub struct AppServer {
    tool_router: ToolRouter<Self>,
    started_at: Instant,
    config: AppConfig,
}

impl Default for AppServer {
    fn default() -> Self {
        Self::new(AppConfig::default())
    }
}

impl AppServer {
    pub fn new(config: AppConfig) -> Self {
        Self {
            tool_router: Self::tool_router(),
            started_at: Instant::now(),
            config,
        }
    }

    /// Returns a reference to the loaded application configuration.
    pub fn config(&self) -> &AppConfig {
        &self.config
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
