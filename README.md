# rush-search

<p align="center"><img src="access/rush_search_logo_dark_2000.png" alt="rush-search logo" width="220"></p>

<p align="center"><strong>rush-search</strong> is a keyless <strong>Rust MCP server</strong> for multi-engine web search, page fetch, and research over <strong>stdio</strong> — no API keys required.</p>

<p align="center">
  <a href="https://github.com/worakorn-prince/rush-search/actions/workflows/ci.yml"><img src="https://github.com/worakorn-prince/rush-search/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/version-v0.3.0-blue?style=flat-square" alt="Version v0.3.0">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green?style=flat-square" alt="License MIT"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey?style=flat-square" alt="Platform Windows, macOS, Linux">
  <img src="https://img.shields.io/badge/transport-MCP%20stdio-orange?style=flat-square" alt="Transport MCP stdio">
</p>

<p align="center">
  <a href="#install">🚀 Install</a> ·
  <a href="#tools">🔧 Tools</a> ·
  <a href="docs/getting-started.md">📚 Full documentation</a> ·
  <a href="README.th.md">🇹🇭 ภาษาไทย</a>
</p>

## ✨ At a glance

| | |
|---|---|
| **Tools** | 14 |
| **Engines** | 11 — duckduckgo, bing, mojeek, wikipedia, arxiv, crossref, openalex, pubmed, github, semanticscholar, gdelt |
| **API key** | Not required for the core tools |
| **Cache** | SQLite + FTS5, stored locally |
| **Transport** | stdio (JSON-RPC on stdin/stdout; logs go to stderr only) |

**Highlights**

- **Keyless multi-engine search** — 11 engines fanned out concurrently and fused with Reciprocal Rank Fusion (RRF), no API keys required.
- **Deep fetch, guarded** — SSRF-checked URLs with DNS validation and pinning, manually validated redirects, capped streaming reads, reader-mode extraction, and an optional browser fallback (plus per-call `force_browser`) for JavaScript pages.
- **Thai-aware cache search** — cached Thai text is word-segmented at index time and matched as ordered phrases, with a tone-insensitive fallback when a query's tone marks are wrong.
- **Research-grade tools** — `paper_graph` citation graphs (OpenAlex first, Crossref/Semantic Scholar fallbacks) and `ask` answers that re-rank a 3× candidate pool by query relevance before summarizing with citations.
- **Hardened by default** — SSRF range checks on every hop (including 6to4/NAT64-embedded addresses), checksum-verified npm install, and tool-less `ask` CLI backends that are killed on timeout.
- **Install once, use everywhere** — register with OpenCode, Claude Code, Codex, or any MCP client via the agent prompt, one-click bootstrap, npm (`npx rush-search`), Cargo, or prebuilt binaries (including macOS Intel).

## 🧭 What it does

- **Search** — 11 engines concurrently (web, reference, academic, code, news), fused with Reciprocal Rank Fusion (RRF), deduplicated, filtered, and attributed per engine — with a per-engine circuit breaker and fallback-engine rescue. Deduplication is host-aware (same host + matching numeric title tokens) and decoy-like results are demoted rather than dropped; if every attempted engine fails, `search` returns an engine error naming them instead of an empty result.
- **Fetch** — a single URL or a batch of up to 50 URLs behind an SSRF guard with DNS validation/pinning and manually validated redirects, capped streaming reads, reader-mode extraction, and SQLite caching (optional browser fallback for JavaScript pages, or `force_browser: true` per call).
- **Research** — search, then fetch the full extracted content of the top results in one call.
- **Ask** — fetch a candidate pool of up to 3× the requested pages, rank them by query relevance (title matches outweigh content matches, Thai-aware tokenization), then summarize the top pages into a concise answer with source citations, via an optional agent backend (`api|claude-code|codex`).
- **cache_search** — full-text search (SQLite FTS5) over pages already fetched and cached, with collapsed snippets.
- **extract_structured / compare** — pull JSON-LD, Open Graph, Twitter Card, meta and microdata from a page, or lexically compare 2–10 pages.
- **download / read_doc** — SSRF-guarded file downloads into a local directory (streamed to a `.part` file, resumable with `resume: true`), and PDF/DOCX text extraction from a URL or a sandboxed local file (optional OCR for scanned PDFs when `pdftoppm` + `tesseract` are installed).
- **paper_graph** — build a citation graph (references/citations) for an academic work: OpenAlex first, with Crossref (root) and Semantic Scholar (references/citations) fallbacks when OpenAlex has gaps.
- **Formats & cache** — JSON or Markdown per tool call; everything is cached locally with TTL expiry and LRU eviction.

<a id="install"></a>

## 🚀 Install & Get Started

After building, the executable is at `target/release/rush-search.exe`
(Windows) or `target/release/rush-search` (macOS/Linux).
Full details for all install methods: [docs/getting-started.md](docs/getting-started.md).

### 🤖 1. Tell your agent to install it (recommended)

Copy this prompt to your agent (OpenCode / Claude Code / Codex):

```text
Install rush-search on this machine: clone https://github.com/worakorn-prince/rush-search
(or open the existing local checkout if already present), then build release
(Windows: scripts\cargo.cmd build --release; macOS/Linux: cargo build --release),
run bootstrap.bat / ./bootstrap.sh, verify the harness `mcp list` shows
rush-search, confirm `ping` returns `pong`, and report the result.
Ask me before editing any config outside the project folder.
```

Full prompt and step-by-step notes:
[Method 1 in docs/getting-started.md](docs/getting-started.md#method-1-tell-your-agent-to-install-it-recommended-for-most-users).

### ⚡ 2. Bootstrap (one-click)

- Windows: double-click `bootstrap.bat` (or run `.\bootstrap.bat` in PowerShell).
- macOS/Linux: run `./bootstrap.sh` (run `chmod +x bootstrap.sh` once first if needed).

This builds a release binary if needed, creates `.rush-cache\` and
`downloads\`, and registers `rush-search` globally with every harness found
(OpenCode, Claude Code, Codex). Options (`--check`, `--harness`, `--snippet`)
and uninstall:
[Method 2 in docs/getting-started.md](docs/getting-started.md#method-2-install-via-bootstrap-one-click).

### 🔧 3. Manual

```bash
cargo build --release          # Windows: .\scripts\cargo.cmd build --release
cp .env.example .env           # Windows: Copy-Item .env.example .env
```

Then register the binary with your harness (OpenCode, Claude Code, or Codex)
using the absolute-path commands in
[Method 3 in docs/getting-started.md](docs/getting-started.md#method-3-manual-installation),
and set up any other MCP client as described in
[MCP Client setup](docs/getting-started.md#mcp-client-setup).

### 📦 4. Prebuilt binaries & package managers (no build)

- **GitHub Releases** — download the prebuilt binary for your platform from
  <https://github.com/worakorn-prince/rush-search/releases>
  (`rush-search-windows-x64.exe`, `rush-search-linux-x64`,
  `rush-search-macos-arm64`, `rush-search-macos-x64`; checksums in
  `SHA256SUMS.txt`), put it on your
  `PATH` (or on macOS/Linux `/usr/local/bin`), and register that path with
  your harness.
- **npm / npx** — run it without installing anything:
  `npx rush-search` (the postinstall step downloads the matching prebuilt
  binary and verifies its SHA-256 against `SHA256SUMS.txt`, fail-closed).
  For MCP clients, use `{"command": "npx", "args": ["-y", "rush-search"]}`;
  or install permanently with `npm install -g rush-search` and call
  `rush-search` directly.
- **crates.io** — `cargo install rush-search` (the published crates.io
  package `rush-search`; needs a Rust toolchain, installs the binary into
  your Cargo `bin` directory).

Full details, checksum verification, and maintainer publish steps:
[Prebuilt binaries & package managers in docs/getting-started.md](docs/getting-started.md#prebuilt-binaries--package-managers).

## ✅ Verify

Restart your harness, check `rush-search` appears in its MCP list
(`opencode mcp list` / `claude mcp list` / `codex mcp list`), then call `ping`:

```text
ping {}        ->  "pong"  (+ uptime_ms, and echo if provided)
```

A `pong` reply means the installation works. For a local, offline health
report first (configuration, cache, keystore, engines, browser, admin,
agent, directories — no network access), run the binary with the `doctor`
subcommand: `rush-search doctor` (exit code 1 only when a critical
`config`/`cache` check fails).

<a id="tools"></a>

## 🔧 Tools (14)

| Tool | Purpose |
|------|---------|
| `ping` | Connectivity check; returns `pong`, optional `echo`, and `uptime_ms`. |
| `server_info` | Server identity: name and version. |
| `engines` | List the 11 registered engines with their categories. |
| `search` | Multi-engine search with RRF fusion, dedup, and category/domain/text/freshness filtering. If every attempted engine fails (or every circuit is open), returns an engine error naming them instead of an empty result. |
| `fetch` | Fetch one URL: SSRF guard → cache → HTTP → reader-mode extraction → cache; `force_browser: true` prefers the browser render when enabled. |
| `fetch_batch` | Fetch up to 50 URLs concurrently; per-URL content or error; `force_browser: true` applies per URL. |
| `research` | Search + fetch the top pages' full content in one call (Markdown by default). |
| `cache_search` | FTS5 full-text search over locally cached pages only. |
| `extract_structured` | JSON-LD, Open Graph, Twitter Card, meta, canonical URL and microdata from an HTML page. |
| `compare` | Fetch 2–10 URLs and compare size, Jaccard similarity, and shared/unique terms. |
| `download` | SSRF-guarded download of a file into `RUSH_SEARCH_DOWNLOAD_DIR`, streamed to a `.part` file with size cap, no overwrites, and optional `resume: true` via HTTP Range. |
| `read_doc` | Extract text from a PDF/DOCX via URL or a local file inside the sandbox dir; PDF text is decoded font-aware (`ToUnicode` first, then Identity-H/V or WinAnsi/MacRoman/Standard + `Differences`); scanned PDFs are OCR'd when `pdftoppm` + `tesseract` are installed. |
| `paper_graph` | Citation graph (references/citations) for a DOI/arXiv/OpenAlex ID or title text — OpenAlex primary, Crossref/Semantic Scholar fallbacks (OpenAlex W-ids are not retried as Crossref title searches). |
| `ask` | Rank fetched candidate pages by query relevance, then summarize the top ones with citations, via the configured agent backend. |

Argument details, defaults, and limits for every tool:
[MCP Tools (14) in docs/getting-started.md](docs/getting-started.md#mcp-tools-14).

## ⚙️ Configuration

Precedence: `RUSH_SEARCH_*` environment variables > `.env` file > built-in
defaults. Short version: copy `.env.example` to `.env` and adjust only what
you need — note the template deliberately overrides two built-in defaults
(`RUSH_SEARCH_FALLBACK_ENGINES=duckduckgo` instead of `mojeek`, and
`RUSH_SEARCH_MAX_CONTENT_CHARS=200000` instead of `100000`).
The full variable table (covering every variable in `.env.example`), plus
keystore, prewarm, agent, admin, and paper-graph notes, is in
[docs/configuration.md](docs/configuration.md); start from
[`.env.example`](.env.example).

## ⚠️ Known limitations

> [!IMPORTANT]
> - **Browser fallback is off by default and its SSRF check covers only the initial URL** — the external browser follows redirects itself, so only enable it for trusted URL sources; pass `force_browser: true` on a fetch call to render that page in the browser instead of the HTTP heuristic. (Plain HTTP fetches are stronger: every hostname is resolved, all of its IPs are validated fail-closed, and the request is pinned to a resolved IP for that hop.)
> - **Admin page has no authentication by default** — it is loopback-only and disabled by default; do not expose it beyond loopback. Optionally set `RUSH_SEARCH_ADMIN_TOKEN`: every admin route except `GET /healthz` then requires an `Authorization: Bearer <token>` or `X-Admin-Token: <token>` header.
> - **The `ask` agent backend needs its own credentials** — an API key for `api`, or a signed-in Claude Code/Codex CLI; with the default `off` backend, use `search` or `research`.
> - **PDF/DOCX extraction is basic** — the embedded text layer is read first and decoded font-aware (per-page `Tf` font tracking; `ToUnicode` CMap first, then CID-as-Unicode for `Identity-H`/`Identity-V`, then WinAnsi/MacRoman/Standard with `Differences` for simple fonts; embedded-font `cmap`, predefined CJK CMaps other than the Identity forms, and `PDFDocEncoding` are not supported — see [docs/design-and-limitations.md](docs/design-and-limitations.md#known-limitations)); scanned PDFs are OCR'd only when the external `pdftoppm` + `tesseract` tools are installed. Synchronous PDF/DOCX parsing runs in `tokio::task::spawn_blocking`, and the OCR subprocesses run under a per-command timeout (`RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS`, default 30s) with the child killed on timeout, so a hung OCR tool cannot hang `read_doc`.
> - **Thai cache search is word-segmented** — contiguous Thai text is segmented at index time and queries are matched as ordered phrases, with a tone-insensitive fallback when a query's tone marks are wrong.
> - **Keyless engines are best-effort** — public engines may rate-limit, change markup, or show CAPTCHAs; failures are contained per engine, but result quality varies over time.
> - **Semantic Scholar and GDELT are keyless best-effort** — both are queried without API keys and may be rate-limited or throttled by their providers; expect occasional empty results or HTTP 429s from these two engines under load.

Full limitations, design, and pipeline notes:
[docs/design-and-limitations.md](docs/design-and-limitations.md).

## 🏷️ Tags (GitHub Topics)

Suggested topics to set after the repo is on GitHub:
`mcp`, `mcp-server`, `rust`, `search-engine`, `web-search`, `tokio`, `rmcp`

## 📄 License

MIT — see [LICENSE](LICENSE).

## 📚 Documentation

- [Getting started](docs/getting-started.md) — all install methods (agent prompt, bootstrap, manual build, prebuilt binaries/package managers), MCP client setup, full tool reference, offline smoke test.
- [Configuration](docs/configuration.md) — every `RUSH_SEARCH_*` variable, keystore, prewarm, agent, admin, and paper-graph notes.
- [Design & limitations](docs/design-and-limitations.md) — design/pipelines, cache, admin page, and the full known-limitations list.
- ภาษาไทย: [README.th.md](README.th.md)
