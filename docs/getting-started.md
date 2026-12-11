# Getting started — install & verify

<p align="center"><img src="../access/rush_search_logo_dark_2000.png" alt="rush-search logo" width="120"></p>

[← Back to README](../README.md) · [Configuration](configuration.md) ·
[Design & limitations](design-and-limitations.md)

Choose any one of the following methods. After building, the executable is at
`target/release/rush-search.exe` (Windows) or
`target/release/rush-search` (macOS/Linux).

## Method 1: Tell your agent to install it (recommended for most users)

Copy the text below and paste it to your agent (OpenCode / Claude Code /
Codex) as-is:

```text
Please install rush-search (Search MCP Server) on this machine by following these steps in order:

1. Clone https://github.com/worakorn-prince/rush-search (if it is not on this machine yet) or open the existing rush-search project folder.
2. Build a release build from the project folder:
   - Windows: scripts\cargo.cmd build --release
   - macOS/Linux: cargo build --release
3. Run the one-click bootstrap installer: on Windows double-click bootstrap.bat or run .\bootstrap.bat; on macOS/Linux run ./bootstrap.sh.
4. Verify that the harness I am using (OpenCode / Claude Code / Codex) can see the rush-search server, using that harness's `mcp list` command (for example `opencode mcp list`, `claude mcp list`, or `codex mcp list`).
5. Confirm that calling the MCP tool named `ping` succeeds (it must return `pong`).
6. Report the result: whether the build passed, which harness(es) it was registered with, whether `ping` passed, and — if any step hit a problem — the cause and how to fix it.

Note: if you need to edit any configuration file outside the project folder (for example the global config of OpenCode, Claude Code, or Codex) and your harness asks for permission, ask me to confirm first before making any change. Never edit configuration outside the project without asking me first.
```

## Method 2: Install via Bootstrap (one-click)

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

## Method 3: Manual installation

### Step 1: Build a release binary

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

### Step 2: Create the `.env` file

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
[Configuration reference](configuration.md) for details.

### Step 3: Register with a harness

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

### Step 4: Verify

Restart the harness you use and check that its MCP list shows `rush-search`
(`opencode mcp list` / `claude mcp list` / `codex mcp list`). Then call the
`ping` tool; it must return `pong` for the installation to be considered
successful.

Before that, an offline local health check is available: run the binary
with the `doctor` subcommand (`rush-search doctor`). It loads the
configuration and reports PASS/WARN/FAIL lines for config, cache, keystore,
engines, browser, admin, agent, doc sandbox, and download dir — no network
access, and no secret values are printed. The exit code is 1 only when a
critical check (`config` or `cache`) fails; warnings and non-critical
failures still exit 0.

## Prebuilt binaries & package managers

No Rust toolchain needed — pick any of these:

### GitHub Releases (prebuilt binaries)

Download the asset for your platform from the
[releases page](https://github.com/worakorn-prince/rush-search/releases)
(tag `v0.3.0`; newer tags follow the same names):

| Platform | Asset |
|----------|-------|
| Windows x64 | `rush-search-windows-x64.exe` |
| Linux x64 | `rush-search-linux-x64` |
| macOS (Apple Silicon) | `rush-search-macos-arm64` |
| macOS Intel (x64) | `rush-search-macos-x64` |

Verify integrity against `SHA256SUMS.txt` in the same release, e.g.
`sha256sum -c SHA256SUMS.txt` (Linux/macOS) or
`Get-FileHash rush-search-windows-x64.exe` (Windows). Then put the binary on
your `PATH` (on macOS/Linux also `chmod +x rush-search-*` once) and register
its absolute path with your harness as in
[Step 3](#step-3-register-with-a-harness) — or simply point the harness at it.

### npm (`npx rush-search`)

```bash
npx rush-search               # run the MCP server over stdio
npm install -g rush-search    # optional global install
```

The package's postinstall step downloads the matching prebuilt binary from
GitHub Releases into the package's `vendor/` folder; the `rush-search`
command is a thin shim that forwards stdin/stdout/stderr (MCP stdio) and the
exit code. The downloaded binary's SHA-256 is verified against
`SHA256SUMS.txt` from the same release before it is used: a mismatch, a
missing sums file, or a missing entry for the asset is **fail-closed** —
the downloaded file is deleted and the install exits with code 1. The only
exception is local-copy mode: when `RUSH_SEARCH_BINARY` points at an
existing local binary, the installer copies that file instead of
downloading and skips checksum verification (it is your own file). A plain
download failure (network/HTTP error) is different: it only prints install
alternatives and lets the npm install itself succeed. For MCP clients:

```json
{
  "mcpServers": {
    "rush-search": { "command": "npx", "args": ["-y", "rush-search"] }
  }
}
```

Set `RUSH_SEARCH_BINARY` to force a specific binary path (copied locally at
install time, preferred by the shim at runtime; checksum verification is
skipped in this local mode).

### crates.io (`cargo install`)

```bash
cargo install rush-search
```

Requires a Rust toolchain; installs the `rush-search` binary into your Cargo
`bin` directory.

### Publishing a release (maintainers)

Order matters: the npm postinstall downloads from the GitHub Release, so the
release assets must exist before `npm publish` works end-to-end.

1. **GitHub Release (automatic):** bump `version` in `Cargo.toml` (and
   `npm/package.json`), commit, then push a tag `vX.Y.Z`. The
   `.github/workflows/release.yml` workflow builds all four platform
   binaries and attaches them (plus `SHA256SUMS.txt`) to a GitHub Release of
   that tag automatically — no secrets needed.
2. **npm:** `npm login` (maintainer account that owns the `rush-search`
   name), then from `npm/`: `npm publish`.
3. **crates.io:** `cargo login` (or set `CARGO_REGISTRY_TOKEN`), then
   `cargo publish`. Dry-run check first: `cargo publish --dry-run`
   (Windows: `scripts\cargo.cmd publish --dry-run`).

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
[Configuration reference](configuration.md).

Note on the admin page: it is loopback-only with no authentication by
default. If you set `RUSH_SEARCH_ADMIN_TOKEN`, requests to every admin
route except `GET /healthz` (including the dashboard at `/`) must send
that token in an `Authorization: Bearer <token>` or
`X-Admin-Token: <token>` header, or they receive `401`.

## MCP Tools (14)

| Tool | Arguments | Default format | What it does |
|------|-----------|----------------|--------------|
| `ping` | `echo?` | text | Connectivity check; returns `pong` (plus `echo`) and `uptime_ms`. |
| `server_info` | — | JSON | Returns server identity: `{ "name": "rush-search", "version": "..." }`. |
| `engines` | — | JSON | Lists registered engines with `name`, `description`, `categories`. |
| `search` | `query`, `max_results?`, `categories?`, `include_domains?`, `exclude_domains?`, `include_text?`, `exclude_text?`, `freshness?`, `format?` | JSON | Fans out to engines concurrently, fuses with RRF, deduplicates, filters, and returns ranked results with engine attribution. If every attempted engine fails (or every circuit is open), returns an engine error naming them instead of an empty result. |
| `fetch` | `url`, `max_chars?`, `force_browser?`, `format?` | JSON | SSRF guard → cache lookup → HTTP (manual redirects) → reader-mode extraction → cache → truncate. Returns `url`, `content`, `content_type`, `title`, `metadata`, `hash`. |
| `fetch_batch` | `urls` (1–50), `max_chars?`, `force_browser?`, `format?` | JSON | Fetches many URLs concurrently (bounded by `max_concurrent_fetch`); one entry per URL with content or an `error`. |
| `research` | `query`, `max_results?` (1–10), `max_chars?`, `format?` | Markdown | Searches, then fetches the extracted content of the top `max_results` pages in one pass; per-page failures are reported per item. |
| `cache_search` | `query`, `limit?` (1–50), `format?` | JSON | Full-text searches the content of pages already fetched and cached locally (SQLite FTS5; Thai text is word-segmented at index time and matched as ordered phrases, with a tone-insensitive loose fallback). Returns only cached, unexpired pages with `url`, `title`, `content_type`, `fetched_at`, `expires_at`, `hash`, and a collapsed `snippet`. |
| `extract_structured` | `url`, `format?` | JSON | SSRF-guarded fetch (5 MiB cap) of an HTML page, returning `title`, `canonical`, `open_graph`, `twitter`, `meta`, parsed `json_ld` (with `invalid_json_ld` count) and `microdata` items. Rejects non-HTML content types. |
| `compare` | `urls` (2–10), `max_chars?`, `format?` | JSON | Fetches several URLs and compares their extracted content lexically: per-page `chars`/`words`/`tokens`/`ok`/`error`, pairwise Jaccard similarity, terms shared by every page (≤ 20) and terms unique to each page (≤ 10). Per-page fetch failures are reported without failing the report. |
| `download` | `url`, `filename?`, `max_bytes?`, `resume?` | JSON | SSRF-guarded download of a file (not a web page) into the server's download directory (`RUSH_SEARCH_DOWNLOAD_DIR`). Streams to a temporary `.part` file, renamed into place on success (never overwrites — collisions become `name-1.ext`, `name-2.ext`, …); `resume: true` continues an interrupted transfer from the `.part` file via HTTP Range, and a failed transfer keeps the `.part` file only in that case. Enforces the size cap (`RUSH_SEARCH_MAX_DOWNLOAD_BYTES`), sanitizes the filename, and returns `url`, `filename`, absolute `path`, `bytes`, `sha256`, `content_type`. |
| `read_doc` | `source`, `max_chars?`, `format?` | Markdown | Extracts text from a PDF or DOCX document. Accepts an http/https URL (SSRF-guarded) or a local file path inside `RUSH_SEARCH_DOC_SANDBOX_DIR`. Returns `source`, `kind` (`pdf`/`docx`), `title`, `text`, `chars`, `tokens`, `truncated`. Not for HTML pages (use `fetch`) or binary download (use `download`). PDF text is decoded font-aware (`ToUnicode` first, then Identity-H/V or WinAnsi/MacRoman/Standard + `Differences`); scanned PDFs are OCR'd when `pdftoppm` + `tesseract` are installed. |
| `paper_graph` | `identifier`, `direction?`, `limit?`, `format?` | JSON | Builds a citation graph (references/citations) for an academic work. OpenAlex is tried first; when it cannot resolve the root, Crossref answers instead (by DOI, or by title text), and when a references/citations side comes back empty, Semantic Scholar fills it. Returns `root`, `references`, `citations`, `source` (`openalex`/`crossref`), `warnings`, `truncated`. |
| `ask` | `query`, `max_results?` (1–5), `format?` | Markdown | Searches and fetches a candidate pool of up to 3× `max_results` pages (bounded by the search ceiling of 10), ranks them by query relevance (title matches outweigh content matches; Thai-aware tokenization), then summarizes the top `max_results` into a concise answer with source citations numbered in ranked order, via the configured agent backend (`RUSH_SEARCH_AGENT_BACKEND=api|claude-code|codex`). Requires an agent backend and an API key or CLI tool; for raw search results use `search` or `research`. |

Tool argument notes:

- `max_results` for `search` defaults to `10`.
- `max_results` for `research` defaults to `5` and must be in `1..=10`.
- `max_results` for `ask` defaults to `3` and must be in `1..=5`. `ask`
  fetches up to 3× that many candidate pages (at most 10), re-ranks them by
  query relevance, and summarizes only the top `max_results`, so citation
  `[1]` is the most relevant source — not merely the first search hit.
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
  `other`. The default pool covers five category groups: DuckDuckGo, Bing and
  Mojeek tag every result as `web`; Wikipedia tags its results as `reference`;
  arXiv, Crossref, OpenAlex, PubMed and Semantic Scholar tag theirs as
  `academic`; GitHub tags its results as `code`; and GDELT tags its results
  as `news`. Filtering on a category no engine produces (for example
  `finance`) fails immediately with an error that no search engines are
  available for the requested categories. Semantic Scholar and GDELT are keyless
  best-effort endpoints and may be rate-limited by their providers.
- `freshness` accepts `"วันนี้"` (today), `"สัปดาห์นี้"` (this week),
  `"เดือนนี้"` (this month), `"ทั้งหมด"` (all); anything else is treated
  as `"ทั้งหมด"` / all.
- `format` accepts `"json"` or `"markdown"` (case-insensitive). Any other value
  is a validation error (`-32602`). `research` defaults to Markdown; the other
  data tools default to JSON.
- `max_chars` overrides `RUSH_SEARCH_MAX_CONTENT_CHARS` for that call only.

## Smoke test (offline)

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
