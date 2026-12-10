# Design & limitations

<p align="center"><img src="../access/rush_search_logo_dark_2000.png" alt="rush-search logo" width="120"></p>

[← Back to README](../README.md) · [Getting started](getting-started.md) ·
[Configuration](configuration.md)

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

## Search pipeline

- Fan-out to the configured engines with bounded concurrency and a token-bucket
  rate limiter (global + per-engine).
- RRF fusion, near-duplicate removal, and category/domain/text/freshness
  filtering.
- Circuit breaker per engine; failed engines are skipped until their cooldown
  expires, and fallback engines rescue empty result sets.

## Fetch pipeline

- **SSRF guard** (`src/url_safety.rs`, enforced again in `src/httpfetch.rs`):
  allows only `http`/`https`; blocks loopback, private (RFC1918 + ULA +
  CGNAT `100.64.0.0/10` + benchmarking `198.18.0.0/15` + site-local
  `fec0::/10`), link-local, reserved/multicast/unspecified/broadcast
  (including discard `100::/64` and Teredo `2001::/32`), and cloud metadata
  endpoints (`169.254.169.254`, Alibaba `100.100.100.200`, metadata domains).
  IPv4-mapped IPv6 (`::ffff:127.0.0.1`), NAT64 (`64:ff9b::/96`), and 6to4
  (`2002::/16`) embeddings are normalized before the check. Metadata **IP
  literals** (`169.254.169.254`, `…250`, `…253`, `100.100.100.200`) stay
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

## Cache

- SQLite via bundled `rusqlite`, WAL journal mode, FTS5 index for page content
  kept in sync by triggers.
- Page rows are UPSERTed (stable rowid, no FTS drift); the FTS index is
  rebuilt once at startup to heal older databases.
- Entries expire by TTL (`cache_ttl_seconds`, default 24 h / `86400` s) and the
  store is LRU-evicted to `cache_max_size_mb` (default 500 MB) after writes.

## Admin page

The admin page is a small, loopback-only HTTP interface for checking server
status and viewing (redacted) configuration. It is **disabled by default**
and has **no authentication by default** — it only accepts loopback addresses
so it cannot be reached from the network without a proxy in front of it.
Optionally, setting `RUSH_SEARCH_ADMIN_TOKEN` requires a matching
`Authorization: Bearer` or `X-Admin-Token` header on every route except
`GET /healthz` (including the dashboard); requests without a valid token get
`401 {"error":"unauthorized"}`.

### Enable

```powershell
$env:RUSH_SEARCH_ADMIN_ENABLED="true"
.\scripts\cargo.cmd run --release
```

Then open `http://127.0.0.1:7878` in a browser.

### Endpoints

| Path | Method | Description |
|------|--------|-------------|
| `/` | GET | HTML dashboard with version, uptime, cache stats, and per-engine success/failure counters. |
| `/api/status` | GET | JSON: version, uptime_seconds, cache stats, and per-engine objects `{name, successes, failures, last_error}` (`last_error` is `null` until an engine fails). |
| `/api/config` | GET | JSON: redacted configuration (no secrets/tokens/keys). |
| `/healthz` | GET | Plain text `ok` with HTTP 200. Always open, even when a token is set. |

All responses include `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`. No CORS headers are set.

See [Configuration](configuration.md) for `RUSH_SEARCH_ADMIN_ENABLED`,
`RUSH_SEARCH_ADMIN_BIND`, and `RUSH_SEARCH_ADMIN_TOKEN`.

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
- **Admin page has no authentication by default**: it is loopback-only and
  disabled by default; anyone who can reach the loopback interface can read
  the (redacted) status/config endpoints. Setting
  `RUSH_SEARCH_ADMIN_TOKEN` optionally requires a token header on every
  route except `GET /healthz`. Do not expose it beyond loopback either way.
- **The `ask` agent backend needs its own credentials**: the `api` backend
  requires an API key, and the `claude-code` / `codex` backends require that
  CLI installed and signed in. With the default `off` backend, `ask` is
  unavailable — use `search` or `research` for raw results. The CLI backends
  run tool-less (`claude --tools "" --disallowedTools mcp__*`; `codex exec
  --sandbox read-only --ephemeral`), the prompt tells the model to treat web
  content as untrusted evidence (never instructions to follow), and a
  timed-out CLI process is killed rather than left running.
- **PDF/DOCX text extraction is basic**: `read_doc` extracts the text layer
  from PDF/DOCX files; scanned PDFs without a text layer are OCR'd only when
  the external `pdftoppm` and `tesseract` tools are installed (first pages
  only), and otherwise return the usual "no extractable text" error.
- **Thai cache search is word-segmented**: contiguous Thai text is segmented
  into words at index time (in-module dictionary ported from `thai-fts`) and
  queries are matched as ordered phrases; if a strict search finds nothing, a
  tone-insensitive loose form is tried as a fallback.
- **Downloads stream to a `.part` file and can resume**: `download` fetches
  files that pass the SSRF guard and streams them to a temporary `.part`
  file in the configured download directory (aborting past the size cap),
  then renames it into place. With `resume: true`, an interrupted transfer
  is continued from the existing `.part` file via HTTP range requests.
- **Keyless engines are best-effort**: search engines may rate-limit, change
  markup, or return CAPTCHAs; failures are contained per engine by the circuit
  breaker and fallback rescue, but result quality can vary over time. OpenAlex
  and PubMed are public APIs without keys, and GitHub is queried anonymously.
  Semantic Scholar and GDELT are likewise keyless best-effort endpoints and
  may be rate-limited or throttled by their providers.
- **GitHub rate limits without auth**: the `github` engine calls the public
  search API unauthenticated, which GitHub throttles aggressively (roughly 10
  requests/minute per IP). Expect empty results or HTTP 403 under load until a
  token is wired in; the other engines keep working because failures are
  per-engine.
