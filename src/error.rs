//! Error types for rush-search.
//! Defines `AppError`, the unified error enum used across config, engines, fetch,
//! and safety layers. Implemented with `thiserror` and carries `From` conversions
//! for error types used in this codebase (io, serde_json, reqwest, url, etc.).

use serde_json::Error as SerdeJsonError;
use std::io::Error as IoError;
use url::ParseError as UrlParseError;

/// Unified application error.
///
/// Every recoverable failure in rush-search is represented here so that layers
/// above (aggregator, MCP tools) can decide how to handle each category without
/// panicking or leaking low-level error details.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Configuration could not be read or contained invalid values.
    #[error("config error: {0}")]
    ConfigError(String),

    /// A search engine failed (per-engine, aggregator must not crash).
    #[error("engine error ({engine}): {message}")]
    EngineError { engine: String, message: String },

    /// Fetching a web page failed.
    #[error("fetch error: {0}")]
    FetchError(String),

    /// An URL was rejected by the SSRF guard.
    #[error("unsafe URL: {0}")]
    UnsafeURLError(String),

    /// An I/O operation failed.
    #[error("io error: {0}")]
    IoError(#[from] IoError),

    /// Serializing/deserializing JSON failed.
    #[error("serialize error: {0}")]
    SerializeError(#[from] SerdeJsonError),

    /// Parsing a URL or similar failed.
    #[error("parse error: {0}")]
    ParseError(#[from] UrlParseError),
}

impl From<anyhow::Error> for AppError {
    fn from(err: anyhow::Error) -> Self {
        AppError::ConfigError(err.to_string())
    }
}

impl From<reqwest::Error> for AppError {
    fn from(err: reqwest::Error) -> Self {
        AppError::FetchError(err.to_string())
    }
}

impl From<toml::de::Error> for AppError {
    fn from(err: toml::de::Error) -> Self {
        AppError::ConfigError(err.to_string())
    }
}
