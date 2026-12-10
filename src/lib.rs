//! rush-search — Search MCP Server (Rust).
//! See `docs/architecture.md` for the design.

pub mod admin;
pub mod agent;
pub mod aggregator;
pub mod browser;
pub mod cache;
pub mod cache_search;
pub mod categories;
pub mod compare;
pub mod config;
pub mod dedup;
pub mod doctor;
pub mod documents;
pub mod download;
pub mod engines;
pub mod error;
pub mod fetcher;
pub mod formatting;
pub mod health;
pub mod httpfetch;
pub mod keystore;
pub mod paper_graph;
pub mod prewarm;
pub mod ratelimit;
pub mod reader;
pub mod research;
pub mod server;
pub mod sessions;
pub mod structured;
pub mod thai;
pub mod url_safety;

pub use agent::{Backend, format_answer, parse_backend, summarize};
pub use aggregator::{Aggregator, AggregatorOptions, EngineStat, EngineStats, Freshness};
pub use cache::{Cache, CacheStats, CachedPage};
pub use cache_search::{CacheSearchItem, CacheSearchOptions, format_cache_search, search_cached};
pub use compare::{
    CompareOptions, CompareReport, ComparedPage, PairSimilarity, UniqueTerms, compare,
    compare_pages, format_compare,
};
pub use config::AppConfig;
pub use dedup::{is_near_duplicate, normalize_for_dedup, title_similarity};
pub use documents::{
    DocKind, ReadDocOptions, ReadDocResult, detect_kind, extract_docx_text, extract_pdf_text,
    format_read_doc, read_doc, read_doc_bytes,
};
pub use download::{DownloadOptions, DownloadResult, download, sanitize_filename, unique_path};
pub use engines::EngineRegistry;
pub use engines::base::{Engine, SearchResult, normalize_url};
pub use error::AppError;
pub use fetcher::{FetchedPage, Fetcher};
pub use formatting::OutputFormat;
pub use health::{CircuitBreaker, CircuitState};
pub use httpfetch::HttpFetcher;
pub use keystore::Keystore;
pub use paper_graph::{
    Direction, PaperGraph, PaperGraphOptions, PaperNode, fetch_paper_graph, format_paper_graph,
    parse_work, resolve_identifier,
};
pub use prewarm::PrewarmReport;
pub use ratelimit::TokenBucket;
pub use reader::{ReaderOutput, extract_main_content};
pub use research::{ResearchItem, ResearchOptions, format_research, research};
pub use server::{AppServer, serve_stdio, serve_stdio_with_engine_stats};
pub use sessions::Session;
pub use structured::{MicrodataItem, StructuredData, extract_structured, format_structured};
pub use thai::{has_thai, loose_form, normalize_thai_input, segment_for_index, word_tokens};
pub use url_safety::is_safe_url;

/// Crate version (from Cargo.toml).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
