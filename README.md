# rush-search

Search MCP Server (Rust) — a keyless, multi-engine web search, page fetch, and
research server that exposes its capabilities as tools over the Model Context
Protocol (MCP).

No API keys are required: it talks to public search engines, extracts the main
content of pages, and caches results locally.

## Features (MVP)

- **Search**: concurrent fan-out to DuckDuckGo, Bing and Mojeek (web),
  Wikipedia (reference), arXiv, Crossref, OpenAlex and PubMed (academic), and
  GitHub (code), fused with Reciprocal Rank Fusion (RRF), deduplicated,
  filtered, and attributed per engine. Circuit breaker + fallback-engine rescue
  when a primary engine fails.
- **Fetch**: single-URL fetch with an SSRF guard, manual redirect validation,
  reader-mode extraction, content hashing and SQLite caching.
- **Fetch batch**: concurrent multi-URL fetch (max 50 URLs).
- **Research**: search + fetch the top results' full content in one call.
- **Cache search**: full-text search (SQLite FTS5) the content of pages already
  fetched and cached, with whitespace-collapsed snippets.
- **Structured extraction**: JSON-LD, Open Graph, Twitter Card, canonical URL,
  `meta[name]` values and microdata items from an HTML page.
- **Compare**: fetch 2–10 URLs and compare their content — size, pairwise
  Jaccard similarity, terms shared by every page and terms unique to each page.
- **Document reading**: extract text from PDF/DOCX documents (`read_doc`) via
  URL (SSRF-guarded) or a local file inside the configured sandbox.
- **Output formats**: JSON (structured) or Markdown (human/LLM readable) per
  tool call.
- **Cache**: SQLite (bundled) with FTS5, WAL, TTL expiry and size-capped LRU
  eviction.
- **stdio MCP transport**: JSON-RPC over stdin/stdout; logs go to stderr only.
- **Admin page** (loopback-only, disabled by default): status/config HTTP page on `127.0.0.1:7878`.

## Quick start

### Prerequisites

This project uses the Rust toolchain installed on drive `D:` (it is not on the
system `PATH`). Target host is `x86_64-pc-windows-gnu` / MinGW — no MSVC,
CMake or NASM is required.

Use the wrapper script for every cargo command:

```powershell
# From the repo root:
.\scripts\cargo.cmd build
.\scripts\cargo.cmd build --release
.\scripts\cargo.cmd test
.\scripts\cargo.cmd clippy --all-targets -- -D warnings
.\scripts\cargo.cmd fmt --check
```

Or configure the environment once per shell:

```powershell
. .\scripts\env.ps1
cargo build --release
```

### ติดตั้งแบบกดครั้งเดียว (ทุกโปรเจกต์) — One-click install

Run the one-click installer once and `rush-search` is registered as a global MCP
server for every supported harness installed on this machine — OpenCode, Claude
Code, and Codex — so it is available from every project without editing any
config file by hand. Harnesses that are not installed on the machine are skipped
automatically with a Thai message explaining how to install them; the install
still succeeds for the harnesses that are present.

- **Windows**: double-click `bootstrap.bat` in the repo root (or run
  `.\bootstrap.bat` in PowerShell).
- **macOS/Linux**: run `./bootstrap.sh` from the repo root (`chmod +x bootstrap.sh`
  once if needed).
- Equivalent direct commands: `python scripts\bootstrap.py` (Windows) /
  `python3 scripts/bootstrap.py` (macOS/Linux). Add `--check` to only report the
  current status without changing anything.

Supported harnesses:

| Harness | Detected when | Registers via | Verify with |
|---------|---------------|---------------|-------------|
| OpenCode (original) | `opencode` on `PATH` | `opencode mcp add rush-search --global`, plus a patch to the global config below | `opencode mcp list` (or `/mcp` in the TUI) |
| Claude Code | `claude` on `PATH` | `claude mcp add --scope user --transport stdio --env ... rush-search -- <binary>` (skipped if already registered) | `claude mcp list` |
| Codex | `codex` on `PATH`, or the `~/.codex` folder exists | patches `~/.codex/config.toml` (`[mcp_servers.rush-search]` + env subtable) | `codex mcp list` (when the CLI is present) |

Options:

- `--harness all|opencode|claude|codex` (default `all` = only the harnesses
  detected on this machine). Naming a harness explicitly that is not installed
  stops with Thai install instructions and exit code 1; finding no harness at
  all also exits 1 with install instructions for all three.
- `--check` reports status per harness (CLI found? registered? what is missing)
  and changes nothing. In `all` mode a missing harness is reported as skipped,
  not as an error.
- `--snippet` prints the standard MCP JSON
  (`{"mcpServers": {"rush-search": {"command": ..., "args": [], "env": {...}}}}`)
  for copy-pasting into any other harness (Cursor, VS Code, Claude Desktop,
  Gemini, etc.) instead of writing into their config files directly.

Prerequisites:

- **Python 3** (`python` or, on Windows, the `py -3` launcher; `python3` on
  macOS/Linux).
- **At least one harness**: OpenCode CLI (`opencode` on `PATH`; see
  https://opencode.ai/docs/), Claude Code CLI (`claude` on `PATH`; see
  https://docs.claude.com/en/docs/claude-code/setup), or Codex (`codex` on
  `PATH`, e.g. `npm install -g @openai/codex`, or the Codex desktop app, which
  provides `~/.codex/config.toml`). A machine without Claude Code and/or Codex
  is fine — those harnesses are skipped automatically.
- **Rust toolchain** only for the first build, if `target\release\rush-search.exe`
  (or `target/release/rush-search` on macOS/Linux) does not exist yet.

What the installer does:

- Builds the release binary if it is missing (`scripts\cargo.cmd build --release`
  on Windows when that wrapper exists, otherwise `cargo build --release`).
- Creates `.rush-cache\` (cache + keystore) and `downloads\` in this repo if they
  do not exist yet.
- Registers `rush-search` once as a **global** MCP server for each detected
  harness, with the same environment everywhere: absolute paths for
  `RUSH_SEARCH_CACHE_DIR`, `RUSH_SEARCH_DOWNLOAD_DIR`,
  `RUSH_SEARCH_DOC_SANDBOX_DIR`, `RUSH_SEARCH_KEYSTORE_PATH` and
  `RUSH_SEARCH_LOG_LEVEL=warn`. It deliberately does **not** set
  `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS` (the default `false` is safer).
  - **OpenCode**: `opencode mcp add rush-search --global`, then patches the
    global OpenCode config (`~/.config/opencode/opencode.jsonc`, created if
    missing) so the `rush-search` block has `"cwd": "<this repo>"`,
    `"pool": true` and `"protocol": "legacy"`. The previous file is backed up to
    `opencode.jsonc.bak-bootstrap` first (an existing backup is never
    overwritten), and all other config values (model, skills, other MCP
    servers) are preserved.
  - **Claude Code**: checks `claude mcp list` first and registers at user scope
    (`--scope user`, usable from every project) only if `rush-search` is not
    already there. On Windows the `.cmd`/`.bat` shim is wrapped with `cmd /c`.
  - **Codex**: writes the `[mcp_servers.rush-search]` section (with `command`
    and `cwd`) plus the `[mcp_servers.rush-search.env]` subtable into
    `~/.codex/config.toml`, replacing only that section when it already exists.
    The previous file is backed up to `config.toml.bak-bootstrap` first (an
    existing backup is never overwritten) and every other value — including
    other MCP servers — is preserved. When the `codex` CLI is present the
    result is verified with `codex mcp list`.
- Is idempotent: running it again does not create duplicate servers, sections,
  or fields in any harness.

To remove the one-click install, delete the `rush-search` entry from each
harness you registered it with — the OpenCode global config
(`~/.config/opencode/opencode.jsonc`, the entry under `mcp.servers` on this
machine's config format), Claude Code (`claude mcp remove rush-search`), and
Codex (the `[mcp_servers.rush-search]` sections in `~/.codex/config.toml`) —
restart that harness, and optionally delete this repo's `.rush-cache\` and
`downloads\` folders.

### Run the server (stdio transport)

```powershell
.\scripts\cargo.cmd run --release
```

The server speaks JSON-RPC over stdin/stdout and is ready to be used by any MCP
client. It never writes to stdout except for MCP messages; all logging goes to
stderr.

### Example MCP client configuration

Point your MCP client (e.g. OpenCode) at the built binary:

```json
{
  "mcp": {
    "rush-search": {
      "type": "local",
      "command": ["D:\\Coding_Project\\rush-search\\target\\release\\rush-search.exe"],
      "environment": {
        "RUSH_SEARCH_LOG_LEVEL": "info"
      },
      "enabled": true
    }
  }
}
```

### Configuration

Priority: `RUSH_SEARCH_*` environment variables > `.env` file > defaults.
Copy `.env.example` to `.env` to get started:

```powershell
Copy-Item .env.example .env
```

`.env.example` is a starting template, not a mirror of the defaults: copying it
**overrides** several built-in defaults. For example it sets
`RUSH_SEARCH_FALLBACK_ENGINES=duckduckgo` (built-in default: `mojeek`) and
`RUSH_SEARCH_MAX_CONTENT_CHARS=200000` (built-in default: `100000`). Delete or
edit the lines you want the built-in defaults for.

### Smoke test (offline)

`tests/mcp_e2e.rs` spawns the binary, performs the full handshake, checks all
thirteen tools, fetches pages from a loopback HTTP server, and verifies argument
validation — with no external network access:

```powershell
.\scripts\cargo.cmd test --test mcp_e2e
```

## MCP tools

| Tool | Arguments | Default format | What it does |
|------|-----------|----------------|--------------|
| `ping` | `echo?` | text | Connectivity check; returns `pong` (plus `echo`) and `uptime_ms`. |
| `server_info` | — | JSON | Returns server identity: `{ "name": "rush-search", "version": "..." }`. |
| `engines` | — | JSON | Lists registered engines with `name`, `description`, `categories`. |
| `search` | `query`, `max_results?`, `categories?`, `include_domains?`, `exclude_domains?`, `include_text?`, `exclude_text?`, `freshness?`, `format?` | JSON | Fans out to engines concurrently, fuses with RRF, deduplicates, filters, and returns ranked results with engine attribution. |
| `fetch` | `url`, `max_chars?`, `format?` | JSON | SSRF guard → cache lookup → HTTP (manual redirects) → reader-mode extraction → cache → truncate. Returns `url`, `content`, `content_type`, `title`, `metadata`, `hash`. |
| `fetch_batch` | `urls` (1–50), `max_chars?`, `format?` | JSON | Fetches many URLs concurrently (bounded by `max_concurrent_fetch`); one entry per URL with content or an `error`. |
| `research` | `query`, `max_results?` (1–10), `max_chars?`, `format?` | Markdown | Searches, then fetches the extracted content of the top `max_results` pages in one pass; per-page failures are reported per item. |
| `cache_search` | `query`, `limit?` (1–50), `format?` | JSON | Full-text searches the content of pages already fetched and cached locally (SQLite FTS5). Returns only cached, unexpired pages with `url`, `title`, `content_type`, `fetched_at`, `expires_at`, `hash`, and a collapsed `snippet`. |
| `extract_structured` | `url`, `format?` | JSON | SSRF-guarded fetch (5 MiB cap) of an HTML page, returning `title`, `canonical`, `open_graph`, `twitter`, `meta`, parsed `json_ld` (with `invalid_json_ld` count) and `microdata` items. Rejects non-HTML content types. |
| `compare` | `urls` (2–10), `max_chars?`, `format?` | JSON | Fetches several URLs and compares their extracted content lexically: per-page `chars`/`words`/`tokens`/`ok`/`error`, pairwise Jaccard similarity, terms shared by every page (≤ 20) and terms unique to each page (≤ 10). Per-page fetch failures are reported without failing the report. |
| `download` | `url`, `filename?`, `max_bytes?` | JSON | SSRF-guarded download of a file (not a web page) into the server's download directory (`RUSH_SEARCH_DOWNLOAD_DIR`). Enforces the size cap (`RUSH_SEARCH_MAX_DOWNLOAD_BYTES`), sanitizes the filename, never overwrites (collisions become `name-1.ext`, `name-2.ext`, …), and returns `url`, `filename`, absolute `path`, `bytes`, `sha256`, `content_type`. |
| `read_doc` | `source`, `max_chars?`, `format?` | Markdown | Extracts text from a PDF or DOCX document. Accepts an http/https URL (SSRF-guarded) or a local file path inside `RUSH_SEARCH_DOC_SANDBOX_DIR`. Returns `source`, `kind` (`pdf`/`docx`), `title`, `text`, `chars`, `tokens`, `truncated`. Not for HTML pages (use `fetch`) or binary download (use `download`). |
| `paper_graph` | `identifier`, `direction?`, `limit?`, `format?` | JSON | Builds a citation graph (references/citations) for an academic work via OpenAlex. Returns `root`, `references`, `citations`, `truncated`. |

Tool argument notes:

- `max_results` for `search` defaults to `10`.
- `max_results` for `research` defaults to `5` and must be in `1..=10`.
- `limit` for `cache_search` defaults to `10` and must be in `1..=50`.
- `urls` for `compare` must contain `2..=10` non-blank URLs; `max_chars` must
  be at least `1` when given.
- `max_bytes` for `download` must be at least `1` and must not exceed
  `RUSH_SEARCH_MAX_DOWNLOAD_BYTES`; omitted means the configured cap. The
- `max_chars` for `read_doc` overrides `RUSH_SEARCH_MAX_CONTENT_CHARS` for that
  call only. Default output format is `markdown` (use `format=json` for JSON).
  `filename` argument is sanitized (last path segment, no separators, Unicode
  alphanumerics plus `.`/`-`/`_`, ≤ 100 chars).
- `categories` accepts any of the ten `SearchCategory` values: `academic`,
  `code`, `reference`, `finance`, `security`, `gov`, `image`, `news`, `web`,
  `other`. The default pool covers four category groups: DuckDuckGo, Bing and
  Mojeek tag every result as `web`; Wikipedia tags its results as `reference`;
  arXiv, Crossref, OpenAlex and PubMed tag theirs as `academic`; and GitHub
  tags its results as `code`. Filtering on a category no engine produces (for
  example `news`) returns no results.
- `freshness` accepts `"วันนี้"`, `"สัปดาห์นี้"`, `"เดือนนี้"`, `"ทั้งหมด"`
  (anything else is treated as `"ทั้งหมด"` / all).
- `format` accepts `"json"` or `"markdown"` (case-insensitive). Any other value
  is a validation error (`-32602`). `research` defaults to Markdown; the other
  data tools default to JSON.
- `max_chars` overrides `RUSH_SEARCH_MAX_CONTENT_CHARS` for that call only.

## Fetch pipeline

- **SSRF guard** (`src/url_safety.rs`, enforced again in `src/httpfetch.rs`):
  allows only `http`/`https`; blocks loopback, private (RFC1918 + ULA),
  link-local, reserved/multicast/unspecified/broadcast, and cloud metadata
  endpoints (`169.254.169.254`, metadata domains). IPv4-mapped IPv6
  (`::ffff:127.0.0.1`) and NAT64 (`64:ff9b::/96`) are normalized before the
  check. Metadata **IP literals** (`169.254.169.254`, `…250`, `…253`) stay
  blocked even when private hosts are allowed; metadata **domains**
  (`metadata.google.internal`, `metadata.azure.com`, …) are blocked only while
  `allow_private_hosts` is `false`.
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
- **Truncation**: content longer than the effective character cap is cut and a
  notice stating how many characters were dropped is appended.

## Search pipeline

- Fan-out to the configured engines with bounded concurrency and a token-bucket
  rate limiter (global + per-engine).
- RRF fusion, near-duplicate removal, and category/domain/text/freshness
  filtering.
- Circuit breaker per engine; failed engines are skipped until their cooldown
  expires, and fallback engines rescue empty result sets.

## Cache

- SQLite via bundled `rusqlite`, WAL journal mode, FTS5 index for page content
  kept in sync by triggers.
- Page rows are UPSERTed (stable rowid, no FTS drift); the FTS index is
  rebuilt once at startup to heal older databases.
- Entries expire by TTL (`cache_ttl_seconds`, default 24 h / `86400` s) and the
  store is LRU-evicted to `cache_max_size_mb` (default 500 MB) after writes.

## Keystore (credentials)

The keystore holds `key → value` string pairs in a JSON file (default
`.rush-cache/keystore.json`, configurable via `RUSH_SEARCH_KEYSTORE_PATH`). The
file is hot-reloaded automatically when its modification time changes, and is
written atomically (temp file + rename) so a crash never leaves a half-written
file.

Current mapping:

| Key | Environment variable |
|-----|----------------------|
| `github_token` | `RUSH_SEARCH_GITHUB_TOKEN` |

Resolution order: the environment variable wins if set and non-empty; otherwise
the value from the keystore file is used. Secret values are never logged.

Example keystore file:

```json
{
  "github_token": "ghp_...your-token..."
}
```

## GitHub rate limits

GitHub is queried anonymously by default, which GitHub throttles aggressively
(roughly 10 requests/minute per IP). Set `RUSH_SEARCH_GITHUB_TOKEN` (or the
`github_token` entry in the keystore) to send an authenticated
`Authorization: Bearer` request, which gives a substantially higher rate limit
and more reliable results. When no token is configured the engine still works
unauthenticated; failures are contained per engine by the circuit breaker.

## Configuration reference

| Variable | Default | Meaning |
|----------|---------|---------|
| `RUSH_SEARCH_LOG_LEVEL` | `info` | stderr log level (`error`…`trace`). |
| `RUSH_SEARCH_CACHE_DIR` | `.rush-cache` | SQLite cache directory. |
| `RUSH_SEARCH_CACHE_TTL_SECONDS` | `86400` | Cache entry TTL (24 h). |
| `RUSH_SEARCH_CACHE_MAX_SIZE_MB` | `500` | Cache size cap in MB. |
| `RUSH_SEARCH_DEFAULT_ENGINES` | `duckduckgo,bing,mojeek` | Engines used for search (comma-separated). |
| `RUSH_SEARCH_FALLBACK_ENGINES` | `mojeek` | Rescue engines when primary results are empty. |
| `RUSH_SEARCH_ENGINE_COOLDOWN_SECONDS` | `300` | Circuit-breaker cooldown per engine. |
| `RUSH_SEARCH_REQUEST_TIMEOUT_SECONDS` | `30` | Per-request timeout. |
| `RUSH_SEARCH_USER_AGENT` | `rush-search/0.1.0` | User-Agent for HTTP requests. |
| `RUSH_SEARCH_MAX_CONCURRENT_FETCH` | `8` | Concurrent fetch/batch limit. |
| `RUSH_SEARCH_RATE_LIMIT_PER_MIN` | `60` | Requests per minute (per engine and global). |
| `RUSH_SEARCH_MAX_CONTENT_CHARS` | `100000` | Default character cap for fetched content. |
| `RUSH_SEARCH_DOWNLOAD_DIR` | `./downloads` | Directory the `download` tool writes into (created on demand). |
| `RUSH_SEARCH_MAX_DOWNLOAD_BYTES` | `52428800` | Maximum bytes per `download` call (50 MiB). |
| `RUSH_SEARCH_DOC_SANDBOX_DIR` | *(unset)* | Directory allowed for local `read_doc` file access. Local reading is disabled unless this is set. |
| `RUSH_SEARCH_MAX_DOC_BYTES` | `20971520` | Maximum bytes per `read_doc` call (20 MiB). |
| `RUSH_SEARCH_OPENALEX_BASE_URL` | `https://api.openalex.org` | Base URL for OpenAlex API requests used by `paper_graph`. |
| `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS` | `false` | Escape hatch for loopback/private hosts (tests/local dev); metadata IP literals stay blocked. |
| `RUSH_SEARCH_KEYSTORE_PATH` | `.rush-cache/keystore.json` | Path to the JSON keystore file (`key → value` strings, hot-reloaded on change). |
| `RUSH_SEARCH_GITHUB_TOKEN` | *(unset)* | GitHub personal access token. When set, the `github` engine sends `Authorization: Bearer` and gets a higher rate limit. Takes precedence over the keystore `github_token` entry. |
| `RUSH_SEARCH_PREWARM` | `true` | When `true`, the server cleans expired cache entries and enforces the size limit on startup. Never fails server start. |
| `RUSH_SEARCH_BROWSER_HEADLESS` | `true` | Reserved for the phase-2 browser backend. |
| `RUSH_SEARCH_BROWSER_POOL_SIZE` | `2` | Reserved for the phase-2 browser backend. |
| `RUSH_SEARCH_BROWSER_HEADLESS` | `true` | Reserved for the phase-2 browser backend. |
| `RUSH_SEARCH_BROWSER_POOL_SIZE` | `2` | Reserved for the phase-2 browser backend. |
| `RUSH_SEARCH_BROWSER_TIMEOUT_SECONDS` | `60` | Reserved for the phase-2 browser backend. |
| `RUSH_SEARCH_BROWSER_ENABLED` | `false` | When `true`, enables the browser fallback renderer for pages needing JavaScript. Requires Chromium/Chrome/Edge on the host. |
| `RUSH_SEARCH_CHROMIUM_PATH` | *(unset)* | Path to the Chromium/Chrome/Edge executable. When unset, the server searches `PATH` and standard install locations. |
| `RUSH_SEARCH_AGENT_BACKEND` | `off` | Summarization backend: `off`, `api`, `claude-code`, or `codex`. |
| `RUSH_SEARCH_AGENT_API_URL` | `https://api.openai.com/v1/chat/completions` | LLM API endpoint used when `agent_backend=api`. |
| `RUSH_SEARCH_AGENT_API_KEY` | *(unset)* | LLM API key used when `agent_backend=api`; also readable from keystore key `agent_api_key`. |
| `RUSH_SEARCH_AGENT_MODEL` | `gpt-4o-mini` | LLM model used when `agent_backend=api`. |
| `RUSH_SEARCH_AGENT_TIMEOUT_SECONDS` | `60` | LLM request timeout in seconds when `agent_backend=api`. |
| `RUSH_SEARCH_PAPER_BASE_URL` | `https://api.openalex.org` | Base URL for the `paper_graph` tool's citation lookups. |
| `RUSH_SEARCH_ADMIN_ENABLED` | `false` | When `true`, enables the loopback-only admin HTTP page. No authentication; accepts loopback addresses only. |
| `RUSH_SEARCH_ADMIN_BIND` | `127.0.0.1:7878` | Bind address for the admin HTTP page. Must be a loopback address (e.g. `127.0.0.1:7878` or `[::1]:7878`). |

## Admin page

The admin page is a small, loopback-only HTTP interface for checking server
status and viewing (redacted) configuration. It is **disabled by default** and
has **no authentication** — it only accepts loopback addresses so it cannot be
reached from the network without a proxy in front of it.

### Enable

```powershell
$env:RUSH_SEARCH_ADMIN_ENABLED="true"
.\scripts\cargo.cmd run --release
```

Then open `http://127.0.0.1:7878` in a browser.

### Endpoints

| Path | Method | Description |
|------|--------|-------------|
| `/` | GET | HTML dashboard with version, uptime, cache stats, and engine list. |
| `/api/status` | GET | JSON: version, uptime_seconds, cache stats, engine names. |
| `/api/config` | GET | JSON: redacted configuration (no secrets/tokens/keys). |
| `/healthz` | GET | Plain text `ok` with HTTP 200. |

All responses include `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`. No CORS headers are set.

## Architecture overview

```
MCP Client → MCP Server (stdio) → Tool Layer
    → Aggregator (fan-out, RRF, dedup, circuit breaker, rescue)
        → Engine Registry (trait Engine) → Search Engines
        → HTTP Fetcher / Session / Rate Limiter / Health
        → Cache (SQLite + FTS5)
        → Reader-mode extraction
        → Research (search + fetch combined)
    → Formatting layer (JSON / Markdown, truncation, token estimate)
```

See `docs/architecture.md` for the full design.

## Known limitations (MVP)

- **S7 — synchronous cache in async paths**: `rusqlite` is synchronous and
  shared behind a `Mutex`; cache access can serialize under heavy concurrent
  load. Planned: `spawn_blocking` or a dedicated connection pool in a later
  phase.
- **N2 — DNS rebinding**: the SSRF guard validates URLs (and literal IPs), but
  hostnames are not re-resolved and pinned between the check and the request,
  so a DNS-rebinding attacker with a cooperating resolver could still reach an
  internal address. Mitigation is planned for a later phase.
- **PDF/DOCX text extraction is basic**: `read_doc` extracts the text layer
  from PDF/DOCX files; scanned PDFs without a text layer (no OCR) are not
  supported. Browser rendering is phase-2 scope.
- **Downloads are single-shot**: `download` only fetches files that pass the
  SSRF guard, writes them into the configured download directory and never
  resumes or retries partial transfers (no HTTP range/resume support yet).
- **Keyless engines are best-effort**: search engines may rate-limit, change
  markup, or return CAPTCHAs; failures are contained per engine by the circuit
  breaker and fallback rescue, but result quality can vary over time. OpenAlex
  and PubMed are public APIs without keys, and GitHub is queried anonymously.
- **GitHub rate limits without auth**: the `github` engine calls the public
  search API unauthenticated, which GitHub throttles aggressively (roughly 10
  requests/minute per IP). Expect empty results or HTTP 403 under load until a
  token is wired in; the other engines keep working because failures are
  per-engine.

## License

MIT — see LICENSE.
