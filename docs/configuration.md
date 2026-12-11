# Configuration reference

<p align="center"><img src="../access/rush_search_logo_dark_2000.png" alt="rush-search logo" width="120"></p>

[← Back to README](../README.md) · [Getting started](getting-started.md) ·
[Design & limitations](design-and-limitations.md)

Configuration precedence: `RUSH_SEARCH_*` environment variables > `.env`
file > built-in defaults. (Install channels — prebuilt binaries,
`npx rush-search`, and `cargo install rush-search` — are covered in
[Getting started](getting-started.md#prebuilt-binaries--package-managers).)
Copy the [`.env.example`](../.env.example)
template to `.env` and adjust the values you need:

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
or edit any line whose built-in default you want to keep.

## Environment variables

The table below covers every variable in the current `.env.example`
template, plus the supported variables that have built-in defaults but are
not currently present in the template (`RUSH_SEARCH_CACHE_READ_CONNECTIONS`,
`RUSH_SEARCH_ENGINE_COOLDOWN_SECONDS`,
`RUSH_SEARCH_ENGINE_FAILURE_THRESHOLD`,
`RUSH_SEARCH_GITHUB_TOKEN`, `RUSH_SEARCH_BROWSER_HEADLESS`,
`RUSH_SEARCH_BROWSER_POOL_SIZE`, `RUSH_SEARCH_BROWSER_TIMEOUT_SECONDS`,
`RUSH_SEARCH_CROSSREF_BASE_URL`, `RUSH_SEARCH_SEMANTICSCHOLAR_BASE_URL`,
`RUSH_SEARCH_ADMIN_TOKEN`).
Defaults shown are the built-in defaults, not the template values where the
two differ.

| Variable | Default | Meaning |
|----------|---------|---------|
| `RUSH_SEARCH_LOG_LEVEL` | `info` | stderr log level (`error`…`trace`). |
| `RUSH_SEARCH_CACHE_DIR` | `.rush-cache` | SQLite cache directory. |
| `RUSH_SEARCH_CACHE_TTL_SECONDS` | `86400` | Cache entry TTL (24 h). |
| `RUSH_SEARCH_CACHE_MAX_SIZE_MB` | `500` | Cache size cap in MB. |
| `RUSH_SEARCH_CACHE_READ_CONNECTIONS` | `4` | Read-only SQLite connections on the same WAL database, selected round-robin for cache reads (clamped to `1..=16`). Writes still use the single writer connection. Not currently in the `.env.example` template. |
| `RUSH_SEARCH_DEFAULT_ENGINES` | `duckduckgo,bing,mojeek` | Engines used for search (comma-separated). |
| `RUSH_SEARCH_FALLBACK_ENGINES` | `mojeek` | Rescue engines when primary results are empty. The `.env.example` template sets `duckduckgo` instead. |
| `RUSH_SEARCH_ENGINE_COOLDOWN_SECONDS` | `300` | Circuit-breaker cooldown per engine (seconds an open circuit waits before allowing a half-open probe). Not currently in the `.env.example` template. |
| `RUSH_SEARCH_ENGINE_FAILURE_THRESHOLD` | `3` | Consecutive failures per engine that open its circuit breaker (clamped to at least 1). Not currently in the `.env.example` template. |
| `RUSH_SEARCH_REQUEST_TIMEOUT_SECONDS` | `30` | Per-request timeout for every search engine and every other HTTP request the server makes. |
| `RUSH_SEARCH_USER_AGENT` | `rush-search/0.3.0` | User-Agent sent by every search engine and every other HTTP request the server makes. |
| `RUSH_SEARCH_MAX_CONCURRENT_FETCH` | `8` | Concurrent fetch/batch limit. |
| `RUSH_SEARCH_RATE_LIMIT_PER_MIN` | `60` | Requests per minute (per engine and global). |
| `RUSH_SEARCH_MAX_CONTENT_CHARS` | `100000` | Default character cap for fetched content. The `.env.example` template sets `200000` instead. |
| `RUSH_SEARCH_MAX_RESPONSE_BYTES` | `5242880` | Maximum response-body bytes accepted for a fetched page before decoding (5 MiB, clamped to at least `65536`). Independent of `RUSH_SEARCH_MAX_CONTENT_CHARS`, which still truncates the decoded content. |
| `RUSH_SEARCH_DOWNLOAD_DIR` | `./downloads` | Directory the `download` tool writes into (created on demand). |
| `RUSH_SEARCH_MAX_DOWNLOAD_BYTES` | `52428800` | Maximum bytes per `download` call (50 MiB). |
| `RUSH_SEARCH_DOC_SANDBOX_DIR` | *(unset)* | Directory allowed for local `read_doc` file access. Local reading is disabled unless this is set. |
| `RUSH_SEARCH_MAX_DOC_BYTES` | `20971520` | Maximum bytes per `read_doc` call (20 MiB). |
| `RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS` | `30` | Per-command timeout for the external OCR tools (`pdftoppm`/`tesseract`) used as the `read_doc` fallback for scanned PDFs. Must be at least 1; a timed-out child process is killed. |
| `RUSH_SEARCH_OPENALEX_BASE_URL` | `https://api.openalex.org` | Base URL for OpenAlex API requests used by `paper_graph` (primary source). |
| `RUSH_SEARCH_CROSSREF_BASE_URL` | `https://api.crossref.org` | Base URL for Crossref REST API requests used by `paper_graph` when OpenAlex cannot resolve the root work (DOI lookup or title search). |
| `RUSH_SEARCH_SEMANTICSCHOLAR_BASE_URL` | `https://api.semanticscholar.org/graph/v1` | Base URL for Semantic Scholar Graph API requests used by `paper_graph` to fill references/citations that OpenAlex returned empty. |
| `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS` | `false` | Escape hatch for loopback/private hosts (tests/local dev); metadata IP literals stay blocked. |
| `RUSH_SEARCH_KEYSTORE_PATH` | `.rush-cache/keystore.json` | Path to the JSON keystore file (`key → value` strings, hot-reloaded on change). |
| `RUSH_SEARCH_GITHUB_TOKEN` | *(unset)* | GitHub personal access token. When set, the `github` engine sends `Authorization: Bearer` and gets a higher rate limit. Takes precedence over the keystore `github_token` entry. Not currently in the `.env.example` template. |
| `RUSH_SEARCH_PREWARM` | `true` | When `true`, the server cleans expired cache entries and enforces the size limit on startup. Never fails server start. |
| `RUSH_SEARCH_BROWSER_HEADLESS` | `true` | Accepted in config; browser renders always pass `--headless=new` to the external browser regardless of this value (`src/browser.rs`). Not currently in the `.env.example` template. |
| `RUSH_SEARCH_BROWSER_POOL_SIZE` | `2` | Maximum concurrent browser renders, clamped to `1..=8` (`src/browser.rs`). Not currently in the `.env.example` template. |
| `RUSH_SEARCH_BROWSER_TIMEOUT_SECONDS` | `60` | Overall browser render timeout in seconds; half of it is also passed as the browser `--virtual-time-budget`. Not currently in the `.env.example` template. |
| `RUSH_SEARCH_BROWSER_ENABLED` | `false` | When `true`, enables the browser fallback renderer for pages needing JavaScript. Requires Chromium/Chrome/Edge on the host. |
| `RUSH_SEARCH_CHROMIUM_PATH` | *(unset)* | Path to the Chromium/Chrome/Edge executable. When unset, the server searches `PATH` and standard install locations. |
| `RUSH_SEARCH_AGENT_BACKEND` | `off` | Summarization backend: `off`, `api`, `claude-code`, or `codex`. |
| `RUSH_SEARCH_AGENT_API_URL` | `https://api.openai.com/v1/chat/completions` | LLM API endpoint used when `agent_backend=api`. |
| `RUSH_SEARCH_AGENT_API_KEY` | *(unset)* | LLM API key used when `agent_backend=api`; also readable from keystore key `agent_api_key`. |
| `RUSH_SEARCH_AGENT_MODEL` | `gpt-4o-mini` | LLM model used when `agent_backend=api`. |
| `RUSH_SEARCH_AGENT_TIMEOUT_SECONDS` | `60` | Agent request timeout in seconds: LLM calls (`api`) and CLI backends (`claude-code`/`codex`, killed on timeout; the CLIs run in an empty scratch dir under the system temp dir, not the server's working directory). |
| `RUSH_SEARCH_ADMIN_ENABLED` | `false` | When `true`, enables the loopback-only admin HTTP page. Accepts loopback addresses only; no authentication unless `RUSH_SEARCH_ADMIN_TOKEN` is set (without a token, requests must still carry a loopback `Host` header). |
| `RUSH_SEARCH_ADMIN_BIND` | `127.0.0.1:7878` | Bind address for the admin HTTP page. Must be a loopback address (e.g. `127.0.0.1:7878` or `[::1]:7878`). |
| `RUSH_SEARCH_ADMIN_TOKEN` | *(unset)* | Optional admin token. Empty/whitespace means unset (loopback-only, no authentication — the default; real HTTP requests must then carry a loopback `Host` header — `localhost`, `127.0.0.0/8`, or `[::1]`, port optional — on every route including `GET /healthz`, otherwise `403 {"error":"forbidden_host"}`). When set, every admin route except `GET /healthz` requires a matching `Authorization: Bearer <token>` or `X-Admin-Token: <token>` header and otherwise returns `401 {"error":"unauthorized"}`; the `Host` is not enforced in token mode. The value is never logged or shown in `/api/config` or the dashboard. Not currently in the `.env.example` template. |

## Configuration notes

- **One loaded config reaches every component**: the server loads
  `AppConfig` once at startup and hands that same configuration to every
  component — the engine registry (all 11 search engines share one HTTP
  fetcher built from the loaded timeout, User-Agent, content cap and SSRF
  safety settings, plus the keystore at `RUSH_SEARCH_KEYSTORE_PATH`), the
  aggregator's circuit breakers and rate limiter, the cache, the HTTP
  fetcher/session, the browser renderer, and `paper_graph`. Values set via
  environment therefore apply to the search engines too, not only to the
  tools' own fetching; restart the server to apply changes. The search
  engines' public upstream endpoints themselves are fixed (for example the
  GitHub/OpenAlex search APIs); the configurable `*_BASE_URL` values above
  apply to the `paper_graph` tool.
- **Validate locally with `doctor`**: run `rush-search doctor` to check the
  loaded configuration without any network access — it reports config,
  cache, keystore, engines, browser, admin, agent, doc sandbox, and
  download dir status (never printing secret values), and exits 1 only
  when a critical `config`/`cache` check fails.
- **Keystore**: credentials live in the JSON keystore file (see
  [Keystore](#keystore-credentials)); environment variables take precedence
  over keystore entries, and the file is hot-reloaded when it changes.
- **Prewarm**: with `RUSH_SEARCH_PREWARM=true` (the default) the server
  cleans expired cache entries and enforces the size limit at startup; a
  prewarm failure never prevents the server from starting.
- **Agent backend**: `ask` only works when `RUSH_SEARCH_AGENT_BACKEND` is
  `api`, `claude-code` or `codex`. Before summarizing, `ask` fetches a
  candidate pool of up to 3× `max_results` pages and re-ranks them by query
  relevance (title matches outweigh content matches), so citations follow
  the ranked order. The `api` backend needs an API key
  (`RUSH_SEARCH_AGENT_API_KEY` or the keystore `agent_api_key` entry); the
  `claude-code` / `codex` backends need that CLI on `PATH`.
- **Admin page**: disabled by default and loopback-only. Authentication is
  off by default, but without a token real HTTP requests must carry a
  loopback `Host` header (missing/foreign `Host` → 403 on every route,
  `/healthz` included). Set `RUSH_SEARCH_ADMIN_TOKEN` to require the token header
  described above on every route except `GET /healthz`. `/api/status`
  reports per-engine `successes`/`failures`/`last_error` counters plus the
  live circuit-breaker state (`circuit_state` and `consecutive_failures`)
  — see [Admin page](design-and-limitations.md#admin-page).
- **Search quality & failure behaviour**: deduplication only merges
  results whose normalised URL matches, or whose normalised host matches
  (`www.` stripped) *and* whose titles are similar *and* whose numeric
  title tokens match as a multiset; decoy-like results (title matching the
  query almost exactly, or an empty/short snippet) are demoted
  (score × 0.1) rather than removed. If every attempted engine fails, or
  every circuit breaker is open, `search` returns an engine error naming
  the failed/unavailable engines instead of an empty result, so "system
  down" is distinguishable from "no results". Identical repeated searches
  are served from the search cache (`RUSH_SEARCH_CACHE_TTL_SECONDS`) when
  every result-affecting option matches; results filtered down to empty
  first go through the relaxed rescue pass, then fallback engines.
- **Paper graph**: `paper_graph` looks up citations on OpenAlex first
  (base URL `RUSH_SEARCH_OPENALEX_BASE_URL`, default
  `https://api.openalex.org`). When OpenAlex cannot resolve the root work,
  Crossref is used as the fallback root source (base URL
  `RUSH_SEARCH_CROSSREF_BASE_URL`, default `https://api.crossref.org`;
  DOI identifiers use `/works/<doi>`, free text uses a title query), and
  the result's `source` field reports `crossref` with a warning. When a
  references/citations side comes back empty from OpenAlex, Semantic
  Scholar fills it (base URL `RUSH_SEARCH_SEMANTICSCHOLAR_BASE_URL`,
  default `https://api.semanticscholar.org/graph/v1`); sides that stay
  empty keep their original warnings.

## Keystore (credentials)

The keystore holds `key → value` string pairs in a JSON file (default
`.rush-cache/keystore.json`, configurable via `RUSH_SEARCH_KEYSTORE_PATH`). The
file is hot-reloaded automatically when its modification time changes, and is
written atomically (temp file + rename) so a crash never leaves a half-written
file. Writes are fail-closed: `set` re-reads and parses the file on disk
before merging and, if it exists but is unreadable or invalid JSON, returns
an error leaving the file untouched; on Unix the written file is created
with mode `0600` (new parent directories `0700`).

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
