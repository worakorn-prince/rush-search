ภาษาไทย: [README.th.md](README.th.md)

# rush-search

Search MCP Server (Rust) — a keyless, multi-engine web search, page fetch, and
research server that exposes its capabilities as tools over the Model Context
Protocol (MCP).

No API keys are required: it talks to public search engines, extracts the main
content of pages, and caches results locally. It currently exposes 14 tools
backed by 9 engines: duckduckgo, bing, mojeek, wikipedia, arxiv, crossref,
openalex, pubmed, and github.

## Features (MVP)

- **Search**: concurrent fan-out to DuckDuckGo, Bing and Mojeek (web),
  Wikipedia (reference), arXiv, Crossref, OpenAlex and PubMed (academic), and
  GitHub (code), fused with Reciprocal Rank Fusion (RRF), deduplicated,
  filtered, and attributed per engine. Circuit breaker + fallback-engine rescue
  when a primary engine fails.
- **Fetch**: single-URL fetch with an SSRF guard, manual redirect validation,
  reader-mode extraction, content hashing and SQLite caching.
- **Fetch batch**: concurrent multi-URL fetch (max 50 URLs).
- **Browser fallback (optional, off by default)**: pages that need JavaScript
  can be rendered with an external Chromium/Chrome/Edge binary when
  `RUSH_SEARCH_BROWSER_ENABLED=true`.
- **Research**: search + fetch the top results' full content in one call.
- **Ask**: concise summary with source citations, via the configured agent
  backend (`RUSH_SEARCH_AGENT_BACKEND=api|claude-code|codex`; off by default).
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

## Install & Get Started

Choose any one of the following methods. After building, the executable is at
`target/release/rush-search.exe` (Windows) or
`target/release/rush-search` (macOS/Linux).

### Method 1: Tell your agent to install it (recommended for most users)

Copy the text below and paste it to your agent (OpenCode / Claude Code /
Codex) as-is:

```text
Please install rush-search (Search MCP Server) on this machine by following these steps in order:

1. Clone this project (if it is not on this machine yet) or open the existing rush-search project folder.
2. Build a release build from the project folder:
   - Windows: scripts\cargo.cmd build --release
   - macOS/Linux: cargo build --release
3. Run the one-click bootstrap installer: on Windows double-click bootstrap.bat or run .\bootstrap.bat; on macOS/Linux run ./bootstrap.sh.
4. Verify that the harness I am using (OpenCode / Claude Code / Codex) can see the rush-search server, using that harness's `mcp list` command (for example `opencode mcp list`, `claude mcp list`, or `codex mcp list`).
5. Confirm that calling the MCP tool named `ping` succeeds (it must return `pong`).
6. Report the result: whether the build passed, which harness(es) it was registered with, whether `ping` passed, and — if any step hit a problem — the cause and how to fix it.

Note: if you need to edit any configuration file outside the project folder (for example the global config of OpenCode, Claude Code, or Codex) and your harness asks for permission, ask me to confirm first before making any change. Never edit configuration outside the project without asking me first.
```

### Method 2: Install via Bootstrap (one-click)

- **Windows**: double-click `bootstrap.bat` in the repo root (or run
  `.\bootstrap.bat` in PowerShell)
- **macOS/Linux**: run `./bootstrap.sh` from the repo root
  (`chmod +x bootstrap.sh` once first if needed)

The equivalent direct command: `python scripts\bootstrap.py` (Windows) /
`python3 scripts/bootstrap.py` (macOS/Linux)

The installer automatically: builds a release binary if none exists, creates
the `.rush-cache\` (cache + keystore) and `downloads\` folders if they do not
exist, then registers `rush-search` as a global MCP server with every harness
found on this machine — OpenCode, Claude Code and Codex — with the same
environment everywhere: absolute paths for `RUSH_SEARCH_CACHE_DIR`,
`RUSH_SEARCH_DOWNLOAD_DIR`, `RUSH_SEARCH_DOC_SANDBOX_DIR`,
`RUSH_SEARCH_KEYSTORE_PATH` and `RUSH_SEARCH_LOG_LEVEL=warn`, deliberately
leaving `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS` unset (the default `false` is
safer). Details per harness:

- **OpenCode**: runs `opencode mcp add rush-search --global`, then patches
  the global config so the `rush-search` block has `"cwd"` set to this repo
  folder, `"pool": true` and `"protocol": "legacy"` (the original file is
  backed up to `opencode.jsonc.bak-bootstrap` first, without overwriting an
  existing backup, and all other config values are preserved)
- **Claude Code**: checks `claude mcp list` first, then registers at user
  scope (`--scope user`, usable from any project) only when `rush-search` is
  not already registered (on Windows it automatically wraps `.cmd`/`.bat`
  shims with `cmd /c`)
- **Codex**: writes the `[mcp_servers.rush-search]` section (with `command`
  and `cwd`) and the `[mcp_servers.rush-search.env]` subtable into
  `~/.codex/config.toml` (the original file is backed up to
  `config.toml.bak-bootstrap` first, without overwriting an existing backup,
  and all other values are preserved), then verifies with `codex mcp list`
  when the CLI is present

Installation is idempotent: running it again never creates duplicate
servers/sections/fields in any harness. Harnesses that are not found on this
machine are skipped automatically with an explanatory message, and
installation for the remaining harnesses still succeeds.

Minimum prerequisites:

- **Python 3** (`python`, or the `py -3` launcher on Windows; `python3` on
  macOS/Linux)
- **At least one harness program**: the OpenCode CLI (`opencode` on `PATH`;
  see https://opencode.ai/docs/) or the Claude Code CLI (`claude` on `PATH`;
  see https://docs.claude.com/en/docs/claude-code/setup) or Codex (`codex`
  on `PATH`, e.g. `npm install -g @openai/codex`, or the Codex desktop app,
  which provides a `~/.codex` folder) — a machine without Claude Code
  and/or Codex still works; missing harnesses are skipped automatically
- **A Rust toolchain** only for the first build, if
  `target\release\rush-search.exe` (or `target/release/rush-search` on
  macOS/Linux) does not exist yet

Supported harnesses:

| Harness | Detected when | Registers via | Verify with |
|---------|---------------|---------------|-------------|
| OpenCode (original) | `opencode` on `PATH` | `opencode mcp add rush-search --global`, plus a patch to the global config below | `opencode mcp list` (or `/mcp` in the TUI) |
| Claude Code | `claude` on `PATH` | `claude mcp add --scope user --transport stdio --env ... rush-search -- <binary>` (skipped if already registered) | `claude mcp list` |
| Codex | `codex` on `PATH`, or the `~/.codex` folder exists | patches `~/.codex/config.toml` (`[mcp_servers.rush-search]` + env subtable) | `codex mcp list` (when the CLI is present) |

Optional flags:

- `--check` reports the current status per harness (CLI found? already
  registered? what is missing?) without changing anything. In `all` mode a
  harness that is not found is reported as skipped, not as an error.
- `--harness all|opencode|claude|codex` (default `all` = only the harnesses
  found on this machine). If you name a harness explicitly but this machine
  does not have it, the installer stops with install instructions and exit
  code 1 (the same as when no harness is found at all in `all` mode).
- `--snippet` prints the standard MCP JSON
  (`{"mcpServers": {"rush-search": {"command": ..., "args": [], "env": {...}}}}`)
  for copying into another harness (Cursor, VS Code, Claude Desktop,
  Gemini, etc.) instead of writing directly to that harness's config file.

One-click uninstall: remove the `rush-search` entry from each harness it was
registered with — the OpenCode global config
(`~/.config/opencode/opencode.jsonc`, the entry under `mcp.servers` in this
machine's config format), Claude Code (`claude mcp remove rush-search`) and
Codex (the `[mcp_servers.rush-search]` section in `~/.codex/config.toml`) —
then restart that harness, and delete this repo's `.rush-cache\` and
`downloads\` folders if you wish.

### Method 3: Manual installation

#### Step 1: Build a release binary

A Rust toolchain is required first. This project uses the Rust toolchain
installed on drive `D:` (not on the system `PATH`) with target host
`x86_64-pc-windows-gnu` / MinGW — no MSVC, CMake or NASM is needed. On
Windows, use the wrapper script in this repo for every cargo command:

```powershell
# From the repo root (Windows):
.\scripts\cargo.cmd build --release
```

```bash
# macOS/Linux:
cargo build --release
```

Or set up the environment once per shell on Windows, then call `cargo`
directly:

```powershell
. .\scripts\env.ps1
cargo build --release
```

After building, the executable is at `target\release\rush-search.exe`
(Windows) or `target/release/rush-search` (macOS/Linux).

#### Step 2: Create the `.env` file

Copy the `.env.example` template to `.env` and adjust the values you need:

```powershell
Copy-Item .env.example .env
```

```bash
cp .env.example .env
```

Note: `.env.example` is a starting template, not a mirror of the built-in
defaults — copying it **overrides** several built-in defaults, such as
`RUSH_SEARCH_FALLBACK_ENGINES=duckduckgo` (built-in default: `mojeek`) and
`RUSH_SEARCH_MAX_CONTENT_CHARS=200000` (built-in default: `100000`). Delete
or edit any line whose built-in default you want to keep. See the
[Configuration reference](#configuration-reference) for details.

#### Step 3: Register with a harness

Replace `<repo>` in the commands below with the absolute path of this
project folder, e.g. `D:\Coding_Project\rush-search` on Windows, and use
only the harness you use.

OpenCode (global registration):

```powershell
opencode mcp add rush-search --global --env RUSH_SEARCH_CACHE_DIR=<repo>\.rush-cache --env RUSH_SEARCH_DOWNLOAD_DIR=<repo>\downloads --env RUSH_SEARCH_DOC_SANDBOX_DIR=<repo>\downloads --env RUSH_SEARCH_KEYSTORE_PATH=<repo>\.rush-cache\keystore.json --env RUSH_SEARCH_LOG_LEVEL=warn -- <repo>\target\release\rush-search.exe
```

Claude Code (user-scope registration `--scope user`, usable from any project):

```powershell
claude mcp add --scope user --transport stdio --env RUSH_SEARCH_CACHE_DIR=<repo>\.rush-cache --env RUSH_SEARCH_DOWNLOAD_DIR=<repo>\downloads --env RUSH_SEARCH_DOC_SANDBOX_DIR=<repo>\downloads --env RUSH_SEARCH_KEYSTORE_PATH=<repo>\.rush-cache\keystore.json --env RUSH_SEARCH_LOG_LEVEL=warn rush-search -- <repo>\target\release\rush-search.exe
```

Codex (add to `~/.codex/config.toml`):

```toml
[mcp_servers.rush-search]
command = "<repo>\\target\\release\\rush-search.exe"
cwd = "<repo>"

[mcp_servers.rush-search.env]
RUSH_SEARCH_CACHE_DIR = "<repo>\\.rush-cache"
RUSH_SEARCH_DOWNLOAD_DIR = "<repo>\\downloads"
RUSH_SEARCH_DOC_SANDBOX_DIR = "<repo>\\downloads"
RUSH_SEARCH_KEYSTORE_PATH = "<repo>\\.rush-cache\\keystore.json"
RUSH_SEARCH_LOG_LEVEL = "warn"
```

On macOS/Linux, replace `\` with `/` and `rush-search.exe` with
`rush-search` in every command/example above.

#### Step 4: Verify

Restart the harness you use and check that its MCP list shows `rush-search`
(`opencode mcp list` / `claude mcp list` / `codex mcp list`). Then call the
`ping` tool; it must return `pong` for the installation to be considered
successful.

## MCP Client setup

The server communicates over stdio (JSON-RPC on stdin/stdout) and works with
any MCP client: nothing other than MCP messages may be written to stdout,
and all logs go to stderr.

### Run the server directly (stdio transport)

```powershell
.\scripts\cargo.cmd run --release
```

```bash
cargo run --release
```

### JSON config example for other harnesses

For harnesses that use the standard `mcpServers` format, point the client
at the built binary (the same snippet is produced by `bootstrap.py
--snippet` in Method 2):

```json
{
  "mcpServers": {
    "rush-search": {
      "command": "<repo>\\target\\release\\rush-search.exe",
      "args": [],
      "env": {
        "RUSH_SEARCH_CACHE_DIR": "<repo>\\.rush-cache",
        "RUSH_SEARCH_DOWNLOAD_DIR": "<repo>\\downloads",
        "RUSH_SEARCH_DOC_SANDBOX_DIR": "<repo>\\downloads",
        "RUSH_SEARCH_KEYSTORE_PATH": "<repo>\\.rush-cache\\keystore.json",
        "RUSH_SEARCH_LOG_LEVEL": "warn"
      }
    }
  }
}
```

### Configuration precedence

Priority: `RUSH_SEARCH_*` environment variables > `.env` file > defaults.
See the full variable table in the
[Configuration reference](#configuration-reference).

## MCP Tools (14)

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
| `ask` | `query`, `max_results?` (1–5), `format?` | Markdown | Summarizes the top search results' fetched pages into a concise answer with source citations, via the configured agent backend (`RUSH_SEARCH_AGENT_BACKEND=api|claude-code|codex`). Requires an agent backend and an API key or CLI tool; for raw search results use `search` or `research`. |

Tool argument notes:

- `max_results` for `search` defaults to `10`.
- `max_results` for `research` defaults to `5` and must be in `1..=10`.
- `max_results` for `ask` defaults to `3` and must be in `1..=5`.
- `limit` for `cache_search` defaults to `10` and must be in `1..=50`.
- `urls` for `compare` must contain `2..=10` non-blank URLs; `max_chars` must
  be at least `1` when given.
- `max_bytes` for `download` must be at least `1` and must not exceed
  `RUSH_SEARCH_MAX_DOWNLOAD_BYTES`; omitted means the configured cap. The
  `filename` argument is sanitized (last path segment, no separators, Unicode
  alphanumerics plus `.`/`-`/`_`, ≤ 100 chars).
- `max_chars` for `read_doc` overrides `RUSH_SEARCH_MAX_CONTENT_CHARS` for that
  call only. Default output format is `markdown` (use `format=json` for JSON).
- `categories` accepts any of the ten `SearchCategory` values: `academic`,
  `code`, `reference`, `finance`, `security`, `gov`, `image`, `news`, `web`,
  `other`. The default pool covers four category groups: DuckDuckGo, Bing and
  Mojeek tag every result as `web`; Wikipedia tags its results as `reference`;
  arXiv, Crossref, OpenAlex and PubMed tag theirs as `academic`; and GitHub
  tags its results as `code`. Filtering on a category no engine produces (for
  example `news`) returns no results.
- `freshness` accepts `"วันนี้"` (today), `"สัปดาห์นี้"` (this week),
  `"เดือนนี้"` (this month), `"ทั้งหมด"` (all); anything else is treated
  as `"ทั้งหมด"` / all.
- `format` accepts `"json"` or `"markdown"` (case-insensitive). Any other value
  is a validation error (`-32602`). `research` defaults to Markdown; the other
  data tools default to JSON.
- `max_chars` overrides `RUSH_SEARCH_MAX_CONTENT_CHARS` for that call only.

### Smoke test (offline)

`tests/mcp_e2e.rs` spawns the binary, performs the full handshake, checks all
14 tools, fetches pages from a loopback HTTP server, and verifies argument
validation — with no external network access:

```powershell
.\scripts\cargo.cmd test --test mcp_e2e
```

Other development commands through the same wrapper:

```powershell
.\scripts\cargo.cmd test
.\scripts\cargo.cmd clippy --all-targets -- -D warnings
.\scripts\cargo.cmd fmt --check
```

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
- **Browser fallback** (`src/browser.rs`, off by default): when enabled and
  a Chromium-compatible browser is found, JavaScript pages are rendered by
  launching the external browser. The browser follows redirects itself, so
  the SSRF guard can only inspect the *initial* URL before launch — enable
  this backend only for trusted URL sources.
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
| `agent_api_key` | `RUSH_SEARCH_AGENT_API_KEY` |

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
| `RUSH_SEARCH_BROWSER_TIMEOUT_SECONDS` | `60` | Reserved for the phase-2 browser backend. |
| `RUSH_SEARCH_BROWSER_ENABLED` | `false` | When `true`, enables the browser fallback renderer for pages needing JavaScript. Requires Chromium/Chrome/Edge on the host. |
| `RUSH_SEARCH_CHROMIUM_PATH` | *(unset)* | Path to the Chromium/Chrome/Edge executable. When unset, the server searches `PATH` and standard install locations. |
| `RUSH_SEARCH_AGENT_BACKEND` | `off` | Summarization backend: `off`, `api`, `claude-code`, or `codex`. |
| `RUSH_SEARCH_AGENT_API_URL` | `https://api.openai.com/v1/chat/completions` | LLM API endpoint used when `agent_backend=api`. |
| `RUSH_SEARCH_AGENT_API_KEY` | *(unset)* | LLM API key used when `agent_backend=api`; also readable from keystore key `agent_api_key`. |
| `RUSH_SEARCH_AGENT_MODEL` | `gpt-4o-mini` | LLM model used when `agent_backend=api`. |
| `RUSH_SEARCH_AGENT_TIMEOUT_SECONDS` | `60` | LLM request timeout in seconds when `agent_backend=api`. |
| `RUSH_SEARCH_ADMIN_ENABLED` | `false` | When `true`, enables the loopback-only admin HTTP page. No authentication; accepts loopback addresses only. |
| `RUSH_SEARCH_ADMIN_BIND` | `127.0.0.1:7878` | Bind address for the admin HTTP page. Must be a loopback address (e.g. `127.0.0.1:7878` or `[::1]:7878`). |

Configuration notes:

- **Keystore**: credentials live in the JSON keystore file (see
  [Keystore](#keystore-credentials)); environment variables take precedence
  over keystore entries, and the file is hot-reloaded when it changes.
- **Prewarm**: with `RUSH_SEARCH_PREWARM=true` (the default) the server
  cleans expired cache entries and enforces the size limit at startup; a
  prewarm failure never prevents the server from starting.
- **Agent backend**: `ask` only works when `RUSH_SEARCH_AGENT_BACKEND` is
  `api`, `claude-code` or `codex`. The `api` backend needs an API key
  (`RUSH_SEARCH_AGENT_API_KEY` or the keystore `agent_api_key` entry); the
  `claude-code` / `codex` backends need that CLI on `PATH`.
- **Admin page**: disabled by default, loopback-only and unauthenticated —
  see [Admin page](#admin-page) below.
- **Paper graph**: `paper_graph` looks up citations on OpenAlex; its base
  URL is `RUSH_SEARCH_OPENALEX_BASE_URL` (default
  `https://api.openalex.org`).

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

In pipeline terms:

- **Search**: engines are queried concurrently, results are fused with RRF,
  deduplicated and filtered, with a per-engine circuit breaker and
  fallback-engine rescue when primary results are empty.
- **Fetch**: the SSRF guard runs first (for the browser fallback, only on
  the initial URL), then cache lookup, HTTP fetching with manually
  validated redirects, optional browser rendering, reader-mode extraction,
  and truncation to the effective character cap.
- **Cache**: fetched pages are stored in SQLite (WAL) with an FTS5 index
  kept in sync by triggers, expired by TTL and evicted LRU-style to the
  configured size cap.

## Known limitations (MVP)

- **Browser fallback is off by default, and its SSRF check covers only the
  initial URL**: JavaScript rendering requires
  `RUSH_SEARCH_BROWSER_ENABLED=true` plus a Chromium/Chrome/Edge binary on
  the host. The external browser follows redirects itself, so the SSRF
  guard inspects only the initial URL before launch — enable this backend
  only for trusted URL sources.
- **S7 — synchronous cache in async paths**: `rusqlite` is synchronous and
  shared behind a `Mutex`; cache access can serialize under heavy concurrent
  load. Planned: `spawn_blocking` or a dedicated connection pool in a later
  phase.
- **N2 — DNS rebinding**: the SSRF guard validates URLs (and literal IPs), but
  hostnames are not re-resolved and pinned between the check and the request,
  so a DNS-rebinding attacker with a cooperating resolver could still reach an
  internal address. Mitigation is planned for a later phase.
- **Admin page has no authentication**: it is loopback-only and disabled by
  default; anyone who can reach the loopback interface can read the
  (redacted) status/config endpoints. Do not expose it beyond loopback.
- **The `ask` agent backend needs its own credentials**: the `api` backend
  requires an API key, and the `claude-code` / `codex` backends require that
  CLI installed and signed in. With the default `off` backend, `ask` is
  unavailable — use `search` or `research` for raw results.
- **PDF/DOCX text extraction is basic**: `read_doc` extracts the text layer
  from PDF/DOCX files; scanned PDFs without a text layer (no OCR) are not
  supported.
- **FTS5 does not segment Thai text written without spaces**: the FTS5
  index tokenizes on whitespace, so Thai words written contiguously (no
  spaces between words) are indexed as one long token. `cache_search`
  queries for individual Thai words inside such a run may therefore miss
  matches; queries matching the written run itself still work.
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

## Tags (GitHub Topics)

Suggested topics to set as GitHub Topics for this repo **after the repo is
created on GitHub** (this repo has not been pushed to GitHub yet, and no
topics have been applied):

- `mcp`
- `mcp-server`
- `rust`
- `search-engine`
- `web-search`
- `tokio`
- `rmcp`

## License

MIT — see LICENSE.
