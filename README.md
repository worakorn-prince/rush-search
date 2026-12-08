# rush-search

Search MCP Server (Rust) — a keyless, multi-engine web search, page fetch, and
document reading server exposing tools via the Model Context Protocol.

## Design source

See docs/architecture.md for the full architecture (aggregator with RRF
ranking, circuit breaker, SQLite cache with FTS5, SSRF guard, engine trait).

## Build

This project uses the Rust toolchain installed on drive D: (it is not on the
system PATH). Use the wrapper script for every cargo command:

`powershell
# From the repo root:
.\scripts\cargo.cmd build
.\scripts\cargo.cmd test
.\scripts\cargo.cmd clippy --all-targets -- -D warnings
.\scripts\cargo.cmd fmt
`

Or set the environment once per shell:

`powershell
. .\scripts\env.ps1
cargo build
`

## Run (stdio transport, default)

`powershell
.\scripts\cargo.cmd run
`

The server speaks JSON-RPC over stdin/stdout and is ready to be used by any
MCP client (e.g. OpenCode). Logging goes to stderr only so it never pollutes
the stdio channel.

## Task Progress

### TASK-001: MCP Server Foundation (DONE)
- MCP server with stdio transport using modelcontextprotocol-sdk
- search and etch tools registered
- Integration test: handshake + ping passes

### TASK-002: Configuration, Categories, Error Handling (DONE)
- AppConfig with env/.env/CLI priority, typed sections
- SearchFilters with category, domain, text, freshness
- AppError unified error enum with thiserror
- Review fixes: log_level config as source of truth, freshness filter implementation, removed From<anyhow::Error>

### TASK-003: Engine Trait, Registry, HTTP Plumbing (DONE - Verified 2026-12-09)
- Engine trait (object-safe, BoxFuture) + SearchResult struct in src/engines/base.rs
- EngineRegistry with an_out_search using 	okio::sync::Semaphore for concurrency control
- HttpFetcher with charset decode (encoding_rs), content-type validation, truncation
- Session for shared eqwest::Client with cookies, gzip, brotli
- TokenBucket rate limiter (global + per-engine buckets, async acquire/wait)
- CircuitBreaker state machine (Closed/Open/HalfOpen) with cooldown
- All unit tests offline (fake engine, ratelimit, circuit breaker, httpfetch loopback, normalize_url)
- 59 unit tests + 1 integration test passing
- clippy clean, fmt check passes

### TASK-004: Concrete Search Engines (PLANNED)
- DuckDuckGo, Bing, Mojeek implementations
- HTML parsing with scraper
- Register in EngineRegistry.default_pool()

### TASK-005: Aggregator & Ranking (PLANNED)
- RRF (Reciprocal Rank Fusion) merging
- Deduplication with normalize_url
- Category/domain/text/freshness filtering
- Circuit breaker integration
- Rescue with fallback engines

### TASK-006: Cache Layer (PLANNED)
- SQLite + FTS5 for result/content caching
- TTL and size limits
- Cache search tool

## Architecture Overview

`
MCP Client → MCP Server (stdio) → Tool Layer
    → Aggregator (fan-out, RRF, dedup, circuit breaker, rescue)
        → Engine Registry (trait Engine) → Search Engines
        → HTTP Fetcher / Session / Rate Limiter / Health
        → Cache (SQLite + FTS5)
`

## License

MIT — see LICENSE.
