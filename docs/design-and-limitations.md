# Design & limitations

<p align="center"><img src="../access/rush_search_logo_dark_2000.png" alt="rush-search logo" width="120"></p>

[← Back to README](../README.md) · [Getting started](getting-started.md) ·
[Configuration](configuration.md)

> Distribution/install (prebuilt binaries, `npx rush-search`,
> `cargo install rush-search`) is documented in
> [Getting started](getting-started.md#prebuilt-binaries--package-managers);
> this page covers design and limitations only.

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
- **Configuration propagation**: `AppConfig` is loaded once at server start
  and that single instance is passed to every component — the engine
  registry (`EngineRegistry::pool_with_config` builds one shared
  `HttpFetcher::from_config` plus the keystore for all 11 engines), the
  aggregator (circuit-breaker cooldown/threshold, rate limiter), the HTTP
  fetcher/session, the browser renderer (which keeps the full config for
  its SSRF guard), the cache, and `paper_graph`'s base URLs. No component
  rebuilds settings from defaults in production; `default_pool()` remains
  only for tests. Restarting the server is
  required to apply changed values.

## Search pipeline

- Fan-out to the configured engines with bounded concurrency: a
  `Semaphore` sized by `AggregatorOptions.concurrency_limit` (clamped to at
  least 1; the server seeds it from `network.max_concurrent_fetch`,
  `RUSH_SEARCH_MAX_CONCURRENT_FETCH`, default 8) admits only that many
  engine searches at once. Each engine task acquires its token-bucket rate
  limit (global + per-engine) inside its own task, in parallel, instead of
  waiting in sequence before fan-out. Results are collected with
  `FuturesUnordered`, so per-engine stats and circuit-breaker outcomes are
  recorded as soon as each engine finishes rather than in spawn order; the
  rescue path uses the same bounded fan-out.
- RRF fusion, near-duplicate removal, and category/domain/text/freshness
  filtering. Domain filters match the result host exactly or as a true
  subdomain (`host == pattern` or host ending in `.pattern`, after
  lowercasing the host and trimming whitespace, a leading `.`/`*.`, and a
  trailing dot from the pattern), so `github.com.evil.example` and
  `notgithub.com` never pass an include filter for `github.com`. Freshness
  is strict: for "วันนี้"/"สัปดาห์นี้"/"เดือนนี้" a result with no
  publication date (`published=None`) does not pass, while "ทั้งหมด" and
  unknown labels pass everything; when strict filtering empties the fused
  list the relaxed rescue pass below can still return the raw results.
  Category pushdown happens at engine selection: when
  `filters.categories` is set and non-empty, only engines whose declared
  categories intersect the requested set are queried (the rest are neither
  called nor recorded in stats, including in the fallback rescue), and if
  no registered engine matches, the search fails before fan-out with an
  error naming the requested categories. The search cache key already
  includes the categories, so hit/miss behaviour is unchanged. Freshness
  pushdown is baked into the request URL only for engines with a standard,
  confirmed date parameter in the form this codebase already uses:
  OpenAlex (`filter=from_publication_date:<date>`), Crossref
  (`filter=from-pub-date:<date>`), GitHub (`created:>=<date>` appended to
  the query), and DuckDuckGo (`df=d`/`w`/`m`), where `<date>` is today
  (UTC) minus 1/7/30 days for วันนี้/สัปดาห์นี้/เดือนนี้. All other engines
  keep post-filtering only — no unverified date parameter is guessed for
  them — so undated results from those engines still fail the strict
  freshness labels locally (subject to the relaxed rescue). Deduplication merges results with identical normalised URLs
  unconditionally; title similarity may only merge results when the
  normalised host also matches (`www.` stripped), the titles are similar
  (Jaro-Winkler ≥ threshold), *and* the multisets of numeric title tokens
  match (no numbers on either side passes) — so similar titles on
  different domains, or different version numbers on the same host, are
  never collapsed. Decoy-like results (title almost identical to the
  query, or an empty/short snippet) are demoted (score × 0.1, re-sorted
  before truncation) instead of being dropped, so an official page whose
  title matches the query exactly still appears.
- Circuit breaker per engine, held by the server's single long-lived
  aggregator so its state (and the rate limiter's) persists across requests:
  after `health.engine_failure_threshold` consecutive failures (default 3,
  `RUSH_SEARCH_ENGINE_FAILURE_THRESHOLD`, clamped to at least 1) an engine's
  circuit opens and the engine is skipped until the cooldown
  (`health.engine_cooldown_seconds`, default 300,
  `RUSH_SEARCH_ENGINE_COOLDOWN_SECONDS`) expires. At that point exactly one
  parallel request claims the half-open probe slot — every other concurrent
  request is refused for that engine until the probe records a success
  (circuit closes) or a failure (circuit re-opens). The aggregator carries
  the claim as an RAII guard (`ProbeGuard` in `src/health.rs`) attached to
  the engine's job: recording the outcome releases it idempotently, and
  dropping it without recording (cancelled/abandoned probe) releases the
  slot immediately while the circuit stays half-open, so the next caller
  can probe right away. When the fused list is empty but engines returned
  raw results that filters/freshness removed, a relaxed rescue pass
  re-runs RRF/dedup/decoy/truncate on the same raw results with no filters
  and no freshness override (no engine is called again); only if that is
  still empty do unused fallback engines rescue the result set. Turning
  `rescue_enabled` off disables both stages. If every attempted engine fails, `search` returns an
  engine error naming the failed engines (without entering rescue); if no
  engine may be attempted because every circuit is open, it returns an
  "unavailable: circuit breakers open" error. A partial failure with at
  least one successful engine — even one returning zero results — stays
  `Ok`, and results filtered down to empty still go through rescue.
- **Search cache** (`src/cache.rs` `search_cache`, wired into the
  aggregator by `AppServer`): before any circuit-breaker check or fan-out,
  the final fused results are looked up under a deterministic key covering
  the query, `max_results`, `rrf_k`, `dedup_threshold` (exact float bits),
  the full filter set, freshness, decoy detection, and the rescue
  settings — but not `concurrency_limit`, which only schedules engine
  tasks and cannot change result content. A hit returns immediately
  without calling engines or recording stats/circuit activity. Only the
  final `Ok` outcome (after the relaxed/fallback rescue stages) is
  stored — the all-engines-failed error is never cached, while an empty
  `Ok` from successful engines is a real answer and is cached. Cache
  read/write errors degrade to a miss / skipped store instead of failing
  the search. Entries use the same `cache_ttl_seconds` TTL as pages.
- **Engine redirect unwrapping** (`unwrap_redirect_url` in
  `src/engines/base.rs`): DuckDuckGo searches start from the first result
  page (its request carries no `s` offset parameter; the single fetched
  page is truncated to `max_results`), and the DuckDuckGo and Bing HTML
  engines resolve
  relative/protocol-relative hrefs against the engine base and unwrap
  their redirect wrappers (DuckDuckGo `/l/?uddg=…`, Bing `/ck/a?u=…`,
  including the `a1`-prefixed base64url form) to the real destination
  before URL normalisation and cross-engine dedup. At most two layers
  are peeled, and a peeled target is accepted only when it parses as
  `http`/`https`; otherwise the absolute, normalised wrapper URL is
  kept. Other engines pass direct hrefs through unchanged.
- **Query-language defaults and relevance ordering** (`query_locale` in
  `src/engines/base.rs`): the locale is deterministic from the query — `"th"`
  when the query contains any Thai character (a mixed Thai/English query is
  therefore Thai), otherwise `"en"`. Wikipedia searches
  `th.wikipedia.org` for Thai queries and `en.wikipedia.org` otherwise, and
  its result `/wiki/<title>` URLs use the same host as the API that was
  actually queried. DuckDuckGo sends `kl=th-th` for Thai queries and
  `kl=us-en` otherwise; Bing sends `cc=th&setlang=th` for Thai queries and
  `cc=us&setlang=en` otherwise. Engines without a language parameter do not
  use this helper. GitHub omits `sort`/`order` so the API default best-match
  ordering applies (its `q`/`per_page` and the `created:>=…` freshness
  qualifier are unchanged), and GDELT uses `sort=relevancetimesc` instead of
  date-descending order; PubMed already requested `sort=relevance`.

### Quality benchmarks (offline ranking fixtures)

`tests/ranking_benchmark.rs` is a deterministic, offline ranking
benchmark. Fake engines return fixed results through a multi-engine
registry into the real `Aggregator::search_with_options` pipeline, and the
existing HTML/JSON fixtures under `tests/fixtures/` are parsed directly;
no network access is involved. Each scenario labels relevance per URL
synthetically (2 = highly relevant, 1 = partially relevant, 0 = not
relevant) and prints precision@5, recall@5, reciprocal rank, and
NDCG@5/@10 when run with:

```powershell
scripts\cargo.cmd test --test ranking_benchmark -- --nocapture
```

The labels are invented test data for catching ranking regressions (RRF
fusion, dedup, decoy demotion, category pushdown, locale selection); they
do not measure the quality of any real search engine.

## Fetch pipeline

- **SSRF guard** (`src/url_safety.rs`, enforced again in `src/httpfetch.rs`):
  allows only `http`/`https`; blocks loopback, private (RFC1918 + ULA +
  CGNAT `100.64.0.0/10` + benchmarking `198.18.0.0/15` + site-local
  `fec0::/10`), link-local, reserved/multicast/unspecified/broadcast
  (including discard `100::/64` and Teredo `2001::/32`), and cloud metadata
  endpoints (`169.254.169.254`, Alibaba `100.100.100.200`, metadata domains).
  IPv4-mapped IPv6 (`::ffff:127.0.0.1`), IPv4-compatible `::/96`
  (`::127.0.0.1`, except `::` and `::1` which keep the IPv6 rules), NAT64
  well-known (`64:ff9b::/96`) and local-use (`64:ff9b:1::/48`), and 6to4
  (`2002::/16`) embeddings are normalized to their embedded IPv4 address
  before the check, so embedded metadata endpoints are blocked in every
  form, even when private hosts are allowed. Metadata **IP
  literals** (`169.254.169.254`, `…250`, `…253`, `100.100.100.200`) stay
  blocked even when private hosts are allowed; metadata **domains**
  (`metadata.google.internal`, `metadata.azure.com`, …) are blocked only while
  `allow_private_hosts` is `false`.
- **DNS pinning** (`src/httpfetch.rs`, `resolve_client_for`): for domain
  hosts, the name is resolved first and *every* resolved IP must pass the
  SSRF guard (fail closed — an empty resolution is an error). The request
  is then pinned to the first resolved IP through a reqwest client bound
  with `.resolve(host, addr)`, cached per host+port+IP for 300 s
  (`PINNED_CLIENT_TTL_SECONDS`), so the system resolver is not consulted
  again for that hop. This is the DNS-rebinding mitigation for HTTP paths;
  the external-browser path below is exempt.
- **Redirects**: the HTTP client never auto-follows. Every hop (up to 5) is
  validated by the SSRF guard *before* the request is sent, including
  `301/302/303/307/308` and relative `Location` values. `authorization` and
  `cookie` headers are dropped when a redirect crosses to another host/port.
- **Fetch caps** (`collect_capped` in `src/httpfetch.rs`): response bodies
  are streamed chunk-by-chunk and aborted the moment they exceed a byte
  ceiling, instead of being buffered whole. `fetch_text` caps at
  `max_content_chars × 4` bytes (minimum 1 MiB); the raw page fetch behind
  `fetch`/`fetch_batch` caps at `max_response_bytes` bytes (default
  5 MiB / `5242880`, env `RUSH_SEARCH_MAX_RESPONSE_BYTES`, clamped to at
  least 64 KiB — independent of `max_content_chars`, which still truncates
  the decoded content afterwards); `fetch_bytes`/`fetch_text_with_type`
  use the caller-supplied cap. Search-engine fetches use
  `fetch_engine_text`/`fetch_engine_text_with_headers` instead: the same
  status/content-type/charset handling, but no `max_content_chars`
  truncation — the body is capped only by `max_response_bytes`, so a
  payload is never cut mid-JSON before parsing. Engine parsers return
  `Err` for unreadable payloads (malformed JSON/XML, missing main
  structure, CAPTCHA/blocked page) and `Ok(empty)` only for a recognised
  response with no results, so the aggregator records parse failures in
  stats/circuit breakers rather than counting them as empty successes. The
  OpenAlex engine additionally passes a `select=` parameter listing exactly
  the fields its parser reads, restricting the payload to what parsing needs.
- **Browser fallback** (`src/browser.rs`, off by default): when enabled and
  a Chromium-compatible browser is found, JavaScript pages are rendered by
  launching the external browser — automatically for HTML that extracts to
  under 200 characters, or as the primary result when a call passes
  `force_browser: true` (`fetch`/`fetch_batch`; forced calls skip the cache
  and fall back to the HTTP result when the browser is unavailable or the
  render fails). Concurrent renders are bounded by a semaphore sized to
  `browser.pool_size`, clamped to 1..=8. The browser follows redirects
  itself, so the SSRF guard can only inspect the *initial* URL before
  launch — enable this backend only for trusted URL sources.
- **Reader-mode** (`src/reader.rs`): selects the main containers — every
  non-overlapping `main`/`article`/`[role=main]` match in document order
  (a match nested inside an already-selected container is dropped because
  the outer element already covers it), else the first `#content` /
  `.post-content` / … match, else `<body>`; several containers are joined
  with a blank line in both Markdown and plain text. It removes noise
  subtrees by tag, ARIA `role` and class token (ads, sidebar, widget,
  cookie, newsletter, promo, banner, social, share, related, comments, scripts,
  styles, nav, header, footer, …), preserves direct text nodes, treats
  `<form>` as a transparent container (only its controls —
  `input`/`button`/`select`/`option`/`textarea` — and `label` are skipped,
  so form-wrapped content survives), groups consecutive inline siblings
  (text, `a`, `strong`/`b`, `em`/`i`, `code`, `span`, …) under generic
  containers into a single paragraph with their original spacing, resolves
  relative link `href`s and image `src`s against the page URL (absolute
  values with a non-http/https scheme, fragment-only values, and values
  under an unparseable base URL are kept verbatim), converts
  headings/paragraphs/lists/blockquotes/tables/code/images/links to Markdown,
  and emits clean plain text for snippets. Reader and structured-data
  extraction (`src/structured.rs`) walk the DOM on explicit stacks with a
  hard structural nesting ceiling of 256 element levels
  (`MAX_DOM_DEPTH`): content nested deeper is flattened to its descendant
  text (reader) or left unattributed (structured microdata `itemprop`
  values), and extraction always continues with following siblings
  instead of aborting the page — so a page nested arbitrarily deep
  cannot overflow the stack and take down the server.
- **Truncation**: content longer than the effective character cap is cut and a
  notice stating how many characters were dropped is appended.

## Cache

- SQLite via bundled `rusqlite`, WAL journal mode, FTS5 index for page content
  kept in sync by triggers. The async cache wrappers run the blocking calls
  via `spawn_blocking`. Access is split by direction: a single writer
  connection behind a `Mutex` handles schema init, writes, deletes, and
  cleanup, while a pool of read-only connections (`cache.read_connections`,
  default 4, `RUSH_SEARCH_CACHE_READ_CONNECTIONS`, clamped to `1..=16`) on
  the same WAL database serves the read-only paths (`get_page`,
  `get_search`, `search_pages_fts`, `stats`), chosen round-robin. Every
  reader sets `PRAGMA busy_timeout` to 5000 ms and runs in WAL mode, so
  reads can proceed in parallel instead of queueing behind the writer.
- Thai text is indexed word-segmented: `content_seg`/`title_seg` columns
  hold the output of the in-module segmenter (`src/thai.rs`), and a
  `loose` column holds the tone-stripped form. The segmenter is a
  whole-run dynamic program, not greedy longest-match: it maximizes the
  characters covered by dictionary matches, then minimizes the token
  count, then the number of unknown tokens, breaking remaining ties by
  preferring the longer first token. Unknown spans use bounded
  syllable-shaped candidates (at most 8 characters; a leading vowel
  `เ แ โ ใ ไ` is never a token on its own when a consonant follows in the
  same run). The built-in dictionary (`THAI_DEFAULT_WORDS`, ported from
  `thai-fts` plus a few later common-word additions) currently holds
  1373 entries. Queries segment Thai chunks into ordered FTS5 phrases
  and fall back to the loose column when a strict search finds nothing
  (`src/cache.rs`, `src/cache_search.rs`).
- Segmentation changes reindex the cache once: the segment algorithm
  version is stored in `PRAGMA user_version` (currently `1`; `0` means a
  database created before versioning, i.e. segmented by the old greedy
  algorithm — `user_version` is used because this app is the sole writer
  and needs exactly one header-stored integer, no meta table). At
  startup, a stored version older than the current one recomputes
  `content_seg`/`title_seg`/`loose` for every row from the original
  `content`/`title` columns (never modified) before the FTS triggers are
  recreated and the index is rebuilt, and only then is the version
  stamped current — new databases are stamped at creation, and
  current-version databases are not recomputed on later opens (only
  still-NULL rows from direct SQL writes are backfilled).
- Page rows are UPSERTed (stable rowid, no FTS drift); the FTS index is
  rebuilt once at startup to heal older databases.
- Entries expire by TTL (`cache_ttl_seconds`, default 24 h / `86400` s) and the
  store is LRU-evicted to `cache_max_size_mb` (default 500 MB) after writes.
  The total content size is tracked in memory (`AtomicI64`, seeded once at
  startup after cleanup/enforcement): `put_page` adjusts it by the delta
  for its URL, cleanup subtracts expired pages, and enforcement consults
  the tracked figure — only when it exceeds the cap does enforcement
  resync with one database SUM before evicting oldest-first. `stats()`
  still reads the live database values. Limitation: the tracked total is
  per `Cache` instance, so several instances on one database file in a
  single process can let it drift until the next startup resync (the
  server uses exactly one instance).

## Ask & paper graph

- **Ask reranking** (`src/server.rs`, `src/agent.rs`): `ask` fetches a
  candidate pool of up to 3× `max_results` pages (bounded by the search
  ceiling of 10), ranks them by query relevance — title hits outweigh
  content hits, with Thai-aware tokenization — and summarizes only the top
  `max_results`, so citation `[1]` is the most relevant source, not merely
  the first search hit. The CLI backends run tool-less
  (`claude --tools "" --disallowedTools mcp__*`; `codex exec --sandbox
  read-only --ephemeral`), running in an empty scratch directory under the
  system temp dir (`rush-search-agent-cli`) instead of the server's working
  directory, the prompt tells the model to treat web content
  as untrusted evidence, and a timed-out CLI process is killed
  (`kill_on_drop` plus an explicit kill/reap on timeout).
- **Paper graph fallback** (`src/paper_graph.rs`): OpenAlex is primary.
  When it cannot resolve the root work, Crossref answers instead (by DOI
  via `/works/<doi>`, or by title text), reported as `source: "crossref"`
  with a warning — except for OpenAlex W-id identifiers (bare or
  `openalex.org` URL), which fail immediately on an OpenAlex root lookup
  failure instead of being searched as a Crossref title, so a W-id can
  never come back as a different paper. arXiv identifiers (bare or
  `arxiv.org/abs` URL) map to the version-less DOI
  `10.48550/arXiv.<id>`. When a references/citations side comes back empty from
  OpenAlex, Semantic Scholar fills it; sides that stay empty keep their
  original warnings. Each side is capped at the requested `limit`; when a
  side exceeds it the result reports `truncated: true` (the Markdown form
  adds a "Results truncated to the requested limit" note). Fallback requests
  run under their own timeout so a hanging fallback source cannot stall
  the whole call.

## Admin page

The admin page is a small, loopback-only HTTP interface for checking server
status and viewing (redacted) configuration. It is **disabled by default**
and has **no authentication by default** — it only accepts loopback addresses
so it cannot be reached from the network without a proxy in front of it.
Optionally, setting `RUSH_SEARCH_ADMIN_TOKEN` requires a matching
`Authorization: Bearer` or `X-Admin-Token` header on every route except
`GET /healthz` (including the dashboard); requests without a valid token get
`401 {"error":"unauthorized"}`. When **no** token is configured, real HTTP
requests must additionally carry a loopback `Host` header (`localhost`,
`127.0.0.0/8`, or `[::1]`, each with an optional port) on every route
including `/healthz`; a missing or non-loopback `Host` gets
`403 {"error":"forbidden_host"}` at the connection layer, which blocks
DNS-rebinding pages from reaching the tokenless page through a browser.
With a token configured the `Host` is not enforced and the token alone
decides, as before.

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
| `/api/status` | GET | JSON: version, uptime_seconds, cache stats, and per-engine objects `{name, successes, failures, last_error, circuit_state, consecutive_failures}` (`last_error` is `null` until an engine fails; `circuit_state` is `closed`/`open`/`half_open` from the live aggregator). |
| `/api/config` | GET | JSON: redacted configuration (no secrets/tokens/keys). |
| `/healthz` | GET | Plain text `ok` with HTTP 200. Always open, even when a token is set. |

All responses include `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`. No CORS headers are set.

See [Configuration](configuration.md) for `RUSH_SEARCH_ADMIN_ENABLED`,
`RUSH_SEARCH_ADMIN_BIND`, and `RUSH_SEARCH_ADMIN_TOKEN`.

## Known limitations

- **Browser fallback is off by default, and its SSRF check covers only the
  initial URL**: JavaScript rendering requires
  `RUSH_SEARCH_BROWSER_ENABLED=true` plus a Chromium/Chrome/Edge binary on
  the host. The external browser follows redirects itself, so the SSRF
  guard inspects only the initial URL before launch — enable this backend
  only for trusted URL sources. This applies to the automatic fallback and
  to forced renders (`force_browser: true`) alike.
- **S7 — synchronous cache, split read/write connections**: `rusqlite` is
  synchronous, so the async wrappers run the blocking calls via
  `spawn_blocking` (`src/cache.rs`) and the async runtime is never blocked.
  Writes still serialize on the single writer connection behind a `Mutex`,
  but read-only paths now run in parallel against the round-robin reader
  pool on the same WAL database (see [Cache](#cache)), so reads no longer
  queue behind writes. The remaining serialization point is concurrent
  writers, which are intentionally kept on the one writer connection.
- **DNS rebinding — mitigated on HTTP paths, exempt in the browser path**:
  HTTP fetches resolve each hostname, validate *every* resolved IP
  fail-closed, and pin the request to a resolved IP for that hop (pinned
  clients are cached for 300 s, then re-resolved), so the validated
  address and the connected address are the same. The external-browser
  fallback/forced rendering is the exception: the browser resolves names
  and follows redirects itself, so only the initial URL is checked.
- **Admin page has no authentication by default**: it is loopback-only and
  disabled by default; anyone who can reach the loopback interface can read
  the (redacted) status/config endpoints. Without a token, real HTTP
  requests must still carry a loopback `Host` header (any missing/foreign
  `Host` gets 403, `/healthz` included), which stops browser-based
  DNS-rebinding but not local processes. Setting
  `RUSH_SEARCH_ADMIN_TOKEN` optionally requires a token header on every
  route except `GET /healthz`. Do not expose it beyond loopback either way.
- **Tracked cache size is per-instance**: the in-memory content total used
  for size-cap enforcement lives on each `Cache` instance, so multiple
  instances over one database file in a single process may drift from the
  database until enforcement resyncs (over-cap) or the next startup seeds
  it again. The server runs a single instance.
- **Deeply nested markup parses quadratically**: html5ever checks the
  p-in-button-scope for every `<div>` start tag by scanning the
  open-element stack, so parsing is O(depth²) in the nesting depth
  (measured 31 s for 16k nested `<div>`s in a debug build). The
  256-level extraction ceiling above prevents a stack overflow during
  reader/structured extraction, but a page nested tens of thousands of
  `<div>`s deep can still take a long time just to parse.
- **The `ask` agent backend needs its own credentials**: the `api` backend
  requires an API key, and the `claude-code` / `codex` backends require that
  CLI installed and signed in. With the default `off` backend, `ask` is
  unavailable — use `search` or `research` for raw results. The CLI backends
  run tool-less (`claude --tools "" --disallowedTools mcp__*`; `codex exec
  --sandbox read-only --ephemeral`), the prompt tells the model to treat web
  content as untrusted evidence (never instructions to follow), and a
  timed-out CLI process is killed rather than left running.
- **Keystore writes are fail-closed (`src/keystore.rs`)**: `Keystore::set`
  re-reads and parses the current keystore file from disk before merging, so
  if the file exists but is unreadable, is invalid JSON, or is not a JSON
  object of strings, `set` returns an error immediately and leaves the file
  byte-for-byte untouched instead of overwriting it with in-memory values
  (a missing file is created fresh, starting from the values held in memory).
  Writes go to a uniquely named temp file (`create_new`, process id + atomic
  counter) in the same directory, are synced, and are then renamed directly
  over the destination — the destination is never deleted first, and a failed
  rename leaves the original file intact with the temp file removed
  best-effort. On Unix the temp file is created with mode `0600` and set to
  `0600` again before the rename, and newly created parent directories are
  created with `0700`, so a successful `set` replaces even a previously
  world-readable (`0644`) keystore file with a `0600` one. On Windows there is
  no platform-specific permission hardening: the file inherits the ACLs of
  its parent directory on a best-effort basis. Reads stay permissive by
  design: `Keystore::new` never fails at startup because of a corrupt
  keystore file, and a failed hot-reload in `get` warns and keeps the
  previous in-memory values; only `set` fails closed in that state.
- **PDF/DOCX text extraction is basic**: `read_doc` extracts the text layer
  from PDF/DOCX files. PDF text decoding is font-aware: the current font is
  tracked per page (`Tf`, with Resources inherited through the page tree and
  reference/inline font dictionaries resolved), and each show-string is
  decoded through its font — first the `ToUnicode` CMap when present
  (`bfchar`/`bfrange` in both scalar and array destination forms, UTF-16BE
  destinations including surrogate pairs, 1- or 2-byte codes from
  `codespacerange` or inferred from font type), then CID-as-Unicode for
  Type0 `Identity-H`/`Identity-V` fonts without one, then the built-in
  `WinAnsiEncoding`/`MacRomanEncoding`/`StandardEncoding` tables with
  `Encoding`/`Differences` overrides for simple fonts (glyph names
  `/uniXXXX` repeated in groups of four hex digits, `/uXXXXXX`, single
  characters, common AGL names, and letter+accent-suffix names such as
  `/eacute`). Unmappable codes are dropped, control characters (except
  tab/newline) are never emitted, and a document whose mapped text is empty
  returns the usual "no extractable text" error so the OCR fallback below
  applies. Not supported: embedded-font `cmap` tables (fonts without
  `ToUnicode` cannot be decoded from their font programs), predefined CJK
  CMaps other than the Identity forms above, `PDFDocEncoding`, glyph names
  outside the listed forms, and vertical-writing text ordering. Scanned
  PDFs without a text layer are OCR'd only when
  the external `pdftoppm` and `tesseract` tools are installed, and then
  only the first 3 pages (`OCR_MAX_PAGES` in `src/documents.rs`). Without
  them, such PDFs return the usual "no extractable text" error. The
  synchronous PDF/DOCX parsing runs in `tokio::task::spawn_blocking` (never
  on async runtime threads), and the OCR subprocesses run via
  `tokio::process::Command` with `kill_on_drop(true)` under a per-command
  timeout (`RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS`, default 30s): on timeout
  the child is killed and reaped before the usual error is returned, so a
  hung OCR tool cannot hang `read_doc`.
- **Thai cache search is word-segmented**: contiguous Thai text is segmented
  into words at index time by the dynamic-programming segmenter in
  `src/thai.rs` (globally optimal split of the whole run against the
  1373-word built-in dictionary, with a bounded syllable fallback for
  unknown spans, so words outside the dictionary may still segment
  imperfectly) and queries are matched as ordered phrases; if a strict
  search finds nothing, a tone-insensitive loose form is tried as a
  fallback. The same Thai `word_tokens` tokenizer feeds `compare`
  (`src/compare.rs`), so unspaced Thai sentences are compared by their
  constituent words rather than as one whole-sentence token (the
  minimum-length and stopword filters there are unchanged).
- **Downloads stream to a `.part` file and can resume**: `download` fetches
  files that pass the SSRF guard and streams them to a temporary `.part`
  file in the configured download directory (aborting past the size cap),
  then renames it into place. With `resume: true`, an interrupted transfer
  is continued from the existing `.part` file via HTTP range requests. The
  `.part` file is kept after a failure only when `resume: true` (and no
  final file exists); a failed transfer without resume deletes it, and the
  default always starts the `.part` file over.
- **Freshness pushdown covers only four engines**: OpenAlex, Crossref,
  GitHub, and DuckDuckGo receive the date filter in their request URL;
  Bing, Mojeek, Wikipedia, arXiv, PubMed, Semantic Scholar, and GDELT keep
  local post-filtering only because no standard date parameter was verified
  for the request forms this codebase already uses. Combined with the
  strict rule that undated results fail "วันนี้"/"สัปดาห์นี้"/"เดือนนี้",
  engines that rarely return publication dates contribute fewer results
  under a freshness filter (the relaxed rescue applies when strict
  filtering would otherwise empty the set).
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
