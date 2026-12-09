# rush-search

Search MCP Server (Rust) — a keyless, multi-engine web search, page fetch, and
document reading server exposing tools via the Model Context Protocol (MCP).

## Design source

See `docs/architecture.md` for the full architecture (aggregator with RRF
ranking, circuit breaker, SQLite cache with FTS5, SSRF guard, engine trait).

## Build

This project uses the Rust toolchain installed on drive D: (it is not on the
system PATH). Use the wrapper script for every cargo command (target host is
`x86_64-pc-windows-gnu` / MinGW — no MSVC, CMake or NASM required):

```powershell
# From the repo root:
.\scripts\cargo.cmd build
.\scripts\cargo.cmd test
.\scripts\cargo.cmd clippy --all-targets -- -D warnings
.\scripts\cargo.cmd fmt
```

Or set the environment once per shell:

```powershell
. .\scripts\env.ps1
cargo build
```

## Run (stdio transport, default)

```powershell
.\scripts\cargo.cmd run
```

The server speaks JSON-RPC over stdin/stdout and is ready to be used by any MCP
client (e.g. OpenCode). Logging goes to stderr only so it never pollutes the
stdio channel.

## MCP tools

| Tool | Arguments | Description |
|------|-----------|-------------|
| `ping` | `echo?` | Connectivity check; returns `pong` (plus `echo`) and uptime in ms. |
| `server_info` | — | Returns server identity (`name`, `version`). |
| `engines` | — | Lists registered search engines with name, description and categories. |
| `search` | `query`, `max_results?`, `categories?`, `include_domains?`, `exclude_domains?`, `include_text?`, `exclude_text?`, `freshness?` | Fans out to engines concurrently, fuses results with RRF, deduplicates, filters, and returns ranked results with engine attribution. |
| `fetch` | `url`, `max_chars?` | Fetches one URL: SSRF guard → cache lookup → HTTP (manual redirects) → reader-mode extraction for HTML → cache → truncate. Returns `url`, `content` (Markdown), `content_type`, `title`, `metadata`, `hash`. |
| `fetch_batch` | `urls` (max 50), `max_chars?` | Fetches many URLs concurrently (bounded by `max_concurrent_fetch`); returns one entry per URL, each with content or an `error`. |

## Fetch pipeline

- **SSRF guard** (`src/url_safety.rs`, enforced again in `src/httpfetch.rs`):
  allows only `http`/`https`; blocks loopback, private (RFC1918 + ULA),
  link-local, reserved/multicast/unspecified/broadcast, and cloud metadata
  endpoints (`169.254.169.254`, metadata domains). IPv4-mapped IPv6
  (`::ffff:127.0.0.1`) and NAT64 (`64:ff9b::/96`) are normalized before the
  check. Metadata endpoints stay blocked even when private hosts are allowed.
- **Redirects**: the HTTP client never auto-follows. Every hop (up to 5) is
  validated by the SSRF guard *before* the request is sent, including
  `301/302/303/307/308` and relative `Location` values.
- **Reader-mode** (`src/reader.rs`): selects the main container
  (`main`, `article`, `[role=main]`, `#content`, `.post-content`, …), removes
  noise subtrees by tag, ARIA `role` and class token (ads, sidebar, widget,
  cookie, newsletter, promo, banner, social, share, related, comments, scripts,
  styles, nav, header, footer, …), preserves direct text nodes, converts
  headings/paragraphs/lists/blockquotes/tables/code/images/links to Markdown,
  and emits clean plain text for snippets.
- **Cache** (`src/cache.rs`): SQLite (bundled rusqlite) with WAL and an FTS5
  index kept in sync by triggers. Page rows are UPSERTed (stable rowid, no FTS
  drift) and the index is rebuilt once at startup to heal older databases.
  Entries expire by TTL (`cache_ttl_seconds`, default 24h) and the store is
  LRU-evicted to `cache_max_size_mb` (default 500 MB) after each write.

## Configuration

Priority: `RUSH_SEARCH_*` environment variables > `.env` file > defaults.

| Variable | Default | Meaning |
|----------|---------|---------|
| `RUSH_SEARCH_LOG_LEVEL` | `info` | stderr log level (`error`…`trace`). |
| `RUSH_SEARCH_CACHE_DIR` | `.rush-cache` | SQLite cache directory. |
| `RUSH_SEARCH_CACHE_TTL_SECONDS` | `86400` | Cache entry TTL (24h). |
| `RUSH_SEARCH_CACHE_MAX_SIZE_MB` | `500` | Cache size cap in MB. |
| `RUSH_SEARCH_MAX_CONCURRENT_FETCH` | `8` | Concurrent fetch/batch limit. |
| `RUSH_SEARCH_MAX_CONTENT_CHARS` | `100000` | Default character cap for fetched content. |
| `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS` | `false` | Escape hatch for loopback/private hosts (tests/local dev); metadata endpoints stay blocked. |

## Task Progress

### TASK-001: MCP Server Foundation (DONE)
- MCP server with stdio transport using the modelcontextprotocol SDK
- `ping` and `server_info` tools registered
- Integration test: handshake + ping passes

### TASK-002: Configuration, Categories, Error Handling (DONE)
- AppConfig with env/.env/CLI priority, typed sections
- SearchFilters with category, domain, text, freshness
- AppError unified error enum with thiserror
- Review fixes: log_level config as source of truth, freshness filter implementation, removed `From<anyhow::Error>`

### TASK-003: Engine Trait, Registry, HTTP Plumbing (DONE - Verified 2026-12-09)
- Engine trait (object-safe, BoxFuture) + SearchResult struct in `src/engines/base.rs`
- EngineRegistry with `fan_out_search` using `tokio::sync::Semaphore` for concurrency control
- HttpFetcher with charset decode (encoding_rs), content-type validation, truncation
- Session for shared `reqwest::Client` with cookies, gzip, brotli
- TokenBucket rate limiter (global + per-engine buckets, async acquire/wait)
- CircuitBreaker state machine (Closed/Open/HalfOpen) with cooldown
- All unit tests offline (fake engine, ratelimit, circuit breaker, httpfetch loopback, normalize_url)
- 59 unit tests + 1 integration test passing
- clippy clean, fmt check passes

### TASK-004: Concrete Search Engines (DONE)
- DuckDuckGo, Bing and Mojeek implementations
- HTML parsing with scraper
- Registered in `EngineRegistry::default_pool()`
- `engines` tool lists the pool

### TASK-005: Aggregator & Ranking (DONE)
- RRF (Reciprocal Rank Fusion) merging
- Deduplication with normalize_url
- Category/domain/text/freshness filtering
- Circuit breaker integration
- Rescue with fallback engines
- `search` tool exposed over MCP

### TASK-006: Cache Layer & Fetch Layer (DONE)
- SQLite + FTS5 result/content caching (WAL, UPSERT, startup FTS rebuild, TTL)
- Size limit enforced after every write (LRU eviction)
- SSRF guard + per-hop redirect validation in the HTTP layer
- Reader-mode extraction with tag/role/class noise filtering
- `fetch` and `fetch_batch` tools over MCP

## Architecture Overview

```
MCP Client → MCP Server (stdio) → Tool Layer
    → Aggregator (fan-out, RRF, dedup, circuit breaker, rescue)
        → Engine Registry (trait Engine) → Search Engines
        → HTTP Fetcher / Session / Rate Limiter / Health
        → Cache (SQLite + FTS5)
        → Reader-mode extraction
```

## License

MIT — see LICENSE.
