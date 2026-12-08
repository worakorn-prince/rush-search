//! rush-search — Search MCP Server (Rust).
//! See `docs/architecture.md` for the design.

pub mod categories;
pub mod config;
pub mod error;
pub mod server;
pub use config::AppConfig;
pub use error::AppError;
pub use server::{AppServer, serve_stdio};

/// Crate version (from Cargo.toml).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
