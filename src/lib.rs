//! rush-search — Search MCP Server (Rust).
//! See `docs/architecture.md` for the design.

pub mod aggregator;
pub mod categories;
pub mod config;
pub mod dedup;
pub mod engines;
pub mod error;
pub mod health;
pub mod httpfetch;
pub mod ratelimit;
pub mod server;
pub mod sessions;

pub use aggregator::{Aggregator, AggregatorOptions, Freshness};
pub use config::AppConfig;
pub use dedup::{is_near_duplicate, normalize_for_dedup, title_similarity};
pub use engines::EngineRegistry;
pub use engines::base::{Engine, SearchResult, normalize_url};
pub use error::AppError;
pub use health::{CircuitBreaker, CircuitState};
pub use httpfetch::HttpFetcher;
pub use ratelimit::TokenBucket;
pub use server::{AppServer, serve_stdio};
pub use sessions::Session;

/// Crate version (from Cargo.toml).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
