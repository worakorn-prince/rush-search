English: [README.md](README.md)

# rush-search

<p align="center"><img src="access/rush_search_logo_dark_2000.png" alt="rush-search logo" width="180"></p>

Search MCP Server (Rust) — a keyless, multi-engine web search, page fetch, and
research server that exposes its capabilities as tools over the Model Context
Protocol (MCP).

No API keys are required: it talks to public search engines, extracts the main
content of pages, and caches results locally. It currently exposes 14 tools
backed by 11 engines: duckduckgo, bing, mojeek, wikipedia, arxiv, crossref,
openalex, pubmed, github, semanticscholar, and gdelt.

## Features (MVP)

- **Search**: concurrent fan-out to DuckDuckGo, Bing and Mojeek (web),
  Wikipedia (reference), arXiv, Crossref, OpenAlex, PubMed and Semantic
  Scholar (academic), GitHub (code), and GDELT (news), fused with Reciprocal
  Rank Fusion (RRF), deduplicated,
  filtered, and attributed per engine. Circuit breaker + fallback-engine rescue
  when a primary engine fails.
- **Fetch**: single-URL fetch with an SSRF guard, manual redirect validation,
  reader-mode extraction, content hashing and SQLite caching.
- **Fetch batch**: concurrent multi-URL fetch (max 50 URLs).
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

## ติดตั้งและเริ่มใช้

เลือกวิธีใดวิธีหนึ่งต่อไปนี้ ไฟล์ปฏิบัติการ (binary) หลัง build จะอยู่ที่
`target/release/rush-search.exe` (Windows) หรือ
`target/release/rush-search` (macOS/Linux)

### วิธีที่ 1: บอก Agent ของคุณติดตั้งให้ (แนะนำสำหรับผู้ใช้ทั่วไป)

คัดลอกข้อความด้านล่างไปวางให้ Agent ของคุณ (OpenCode / Claude Code / Codex)
ได้ทันที:

```text
ช่วยติดตั้ง rush-search (Search MCP Server) ให้เครื่องนี้หน่อย โดยทำตามขั้นตอนต่อไปนี้ทีละขั้น:

1. โคลน https://github.com/worakorn-prince/rush-search (ถ้ายังไม่มีในเครื่อง) หรือเปิดโฟลเดอร์โปรเจกต์ rush-search ที่มีอยู่
2. Build แบบ release จากโฟลเดอร์โปรเจกต์:
   - Windows: scripts\cargo.cmd build --release
   - macOS/Linux: cargo build --release
3. รันตัวติดตั้ง bootstrap (แบบกดครั้งเดียว): Windows ดับเบิลคลิก bootstrap.bat หรือรัน .\bootstrap.bat; macOS/Linux รัน ./bootstrap.sh
4. ตรวจว่า harness ที่ฉันใช้อยู่ (OpenCode / Claude Code / Codex) เห็นเซิร์ฟเวอร์ rush-search แล้ว ด้วยคำสั่ง mcp list ของ harness นั้น (เช่น opencode mcp list, claude mcp list หรือ codex mcp list)
5. ยืนยันว่าเรียก tool ชื่อ ping ผ่าน MCP ได้สำเร็จ (ต้องตอบ pong)
6. รายงานผลเป็นภาษาไทย: สรุปว่าขั้น build ผ่านไหม, ลงทะเบียนกับ harness ตัวไหนบ้าง, ping ผ่านไหม และถ้ามีขั้นตอนไหนติดปัญหาให้บอกสาเหตุและวิธีแก้

หมายเหตุ: ถ้าต้องแก้ไฟล์คอนฟิกนอกโฟลเดอร์โปรเจกต์ (เช่น คอนฟิกกลางของ OpenCode, Claude Code หรือ Codex) และ harness ขออนุญาต ให้ถามยืนยันฉันก่อนลงมือทุกครั้ง ห้ามแก้คอนฟิกนอกโปรเจกต์โดยไม่ถามก่อน
```

### วิธีที่ 2: ติดตั้งผ่าน Bootstrap (กดครั้งเดียว)

- **Windows**: ดับเบิลคลิก `bootstrap.bat` ในโฟลเดอร์รากของรีโป (หรือรัน
  `.\bootstrap.bat` ใน PowerShell)
- **macOS/Linux**: รัน `./bootstrap.sh` จากโฟลเดอร์รากของรีโป
  (`chmod +x bootstrap.sh` ครั้งเดียวก่อนถ้าจำเป็น)

คำสั่งตรงที่เทียบเท่า: `python scripts\bootstrap.py` (Windows) /
`python3 scripts/bootstrap.py` (macOS/Linux)

ตัวติดตั้งทำให้อัตโนมัติ: build แบบ release ให้ถ้ายังไม่มี binary, สร้างโฟลเดอร์
`.rush-cache\` (แคช + keystore) และ `downloads\` ให้ถ้ายังไม่มี, แล้วลงทะเบียน
`rush-search` เป็น MCP กลาง (global) ให้ทุก harness ที่พบในเครื่องนี้ —
OpenCode, Claude Code และ Codex — ด้วย environment เดียวกันทุกที่:
absolute path ของ `RUSH_SEARCH_CACHE_DIR`, `RUSH_SEARCH_DOWNLOAD_DIR`,
`RUSH_SEARCH_DOC_SANDBOX_DIR`, `RUSH_SEARCH_KEYSTORE_PATH` และ
`RUSH_SEARCH_LOG_LEVEL=warn` โดยจงใจไม่ตั้ง `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS`
(ค่าเริ่มต้น `false` ปลอดภัยกว่า) รายละเอียดเฉพาะแต่ละ harness:

- **OpenCode**: รัน `opencode mcp add rush-search --global` แล้วปรับคอนฟิกกลางให้
  บล็อก `rush-search` มี `"cwd"` เป็นโฟลเดอร์รีโปนี้, `"pool": true` และ
  `"protocol": "legacy"` (สำรองไฟล์เดิมไว้ที่ `opencode.jsonc.bak-bootstrap` ก่อน
  ไม่เขียนทับไฟล์สำรองเดิม และรักษาค่าคอนฟิกอื่นทั้งหมดไว้)
- **Claude Code**: ตรวจ `claude mcp list` ก่อน แล้วลงทะเบียนระดับผู้ใช้
  (`--scope user` ใช้ได้จากทุกโปรเจกต์) เฉพาะเมื่อยังไม่มี `rush-search`
  (บน Windows ห่อ shim `.cmd`/`.bat` ด้วย `cmd /c` ให้อัตโนมัติ)
- **Codex**: เขียนส่วน `[mcp_servers.rush-search]` (พร้อม `command` และ `cwd`)
  และตารางย่อย `[mcp_servers.rush-search.env]` ลงใน `~/.codex/config.toml`
  (สำรองไฟล์เดิมไว้ที่ `config.toml.bak-bootstrap` ก่อน ไม่เขียนทับไฟล์สำรองเดิม
  และรักษาค่าอื่นทั้งหมดไว้) แล้วตรวจยืนยันด้วย `codex mcp list` เมื่อมี CLI

การติดตั้งเป็นแบบ idempotent: รันซ้ำได้ ไม่สร้างเซิร์ฟเวอร์/ส่วน/ฟิลด์ซ้ำใน
harness ใด ๆ ส่วน harness ที่ไม่พบในเครื่องจะถูกข้ามให้อัตโนมัติพร้อมข้อความ
ภาษาไทยอธิบายวิธีติดตั้ง harness นั้น ๆ และการติดตั้งของ harness ที่เหลือยังสำเร็จ

Prerequisite ขั้นต่ำ:

- **Python 3** (`python` หรือตัวเรียก `py -3` บน Windows; `python3` บน
  macOS/Linux)
- **โปรแกรม harness อย่างน้อยหนึ่งตัว**: OpenCode CLI (`opencode` บน `PATH`;
  ดู https://opencode.ai/docs/) หรือ Claude Code CLI (`claude` บน `PATH`;
  ดู https://docs.claude.com/en/docs/claude-code/setup) หรือ Codex
  (`codex` บน `PATH` เช่น `npm install -g @openai/codex` หรือแอป Codex บนเดสก์ท็อป
  ซึ่งมีโฟลเดอร์ `~/.codex` ให้) — เครื่องที่ไม่มี Claude Code และ/หรือ Codex ก็ใช้ได้
  harness ที่ไม่มีจะถูกข้ามให้อัตโนมัติ
- **Rust toolchain** เฉพาะสำหรับ build ครั้งแรก ถ้ายังไม่มี
  `target\release\rush-search.exe` (หรือ `target/release/rush-search`
  บน macOS/Linux)

Supported harnesses:

| Harness | Detected when | Registers via | Verify with |
|---------|---------------|---------------|-------------|
| OpenCode (original) | `opencode` on `PATH` | `opencode mcp add rush-search --global`, plus a patch to the global config below | `opencode mcp list` (or `/mcp` in the TUI) |
| Claude Code | `claude` on `PATH` | `claude mcp add --scope user --transport stdio --env ... rush-search -- <binary>` (skipped if already registered) | `claude mcp list` |
| Codex | `codex` on `PATH`, or the `~/.codex` folder exists | patches `~/.codex/config.toml` (`[mcp_servers.rush-search]` + env subtable) | `codex mcp list` (when the CLI is present) |

ตัวเลือกเสริม:

- `--check` รายงานสถานะปัจจุบันต่อ harness (พบ CLI ไหม? ลงทะเบียนแล้วหรือยัง?
  ขาดอะไร?) โดยไม่แก้ไขอะไรเลย ในโหมด `all` harness ที่ไม่พบจะถูกรายงานว่า
  ข้ามให้ ไม่ถือเป็นข้อผิดพลาด
- `--harness all|opencode|claude|codex` (ค่าเริ่มต้น `all` = เฉพาะ harness ที่พบ
  ในเครื่องนี้) ถ้าระบุ harness เองแต่เครื่องไม่มี harness นั้น ตัวติดตั้งจะหยุด
  พร้อมคำแนะนำวิธีติดตั้งเป็นภาษาไทยและ exit code 1 (เช่นเดียวกับกรณีไม่พบ
  harness เลยสักตัวในโหมด `all`)
- `--snippet` พิมพ์ MCP JSON มาตรฐาน
  (`{"mcpServers": {"rush-search": {"command": ..., "args": [], "env": {...}}}}`)
  สำหรับคัดลอกไปวางใน harness อื่น (Cursor, VS Code, Claude Desktop, Gemini ฯลฯ)
  แทนการเขียนลงไฟล์คอนฟิกของ harness นั้นโดยตรง

วิธีถอนการติดตั้งแบบกดครั้งเดียว: ลบรายการ `rush-search` ออกจากแต่ละ harness
ที่ลงทะเบียนไว้ — คอนฟิกกลางของ OpenCode
(`~/.config/opencode/opencode.jsonc` รายการใต้ `mcp.servers` ตามฟอร์แมตคอนฟิก
ของเครื่องนี้), Claude Code (`claude mcp remove rush-search`) และ Codex
(ส่วน `[mcp_servers.rush-search]` ใน `~/.codex/config.toml`) — แล้ว restart
harness นั้น และลบโฟลเดอร์ `.rush-cache\` กับ `downloads\` ของรีโปนี้ทิ้งได้
ตามต้องการ

### วิธีที่ 3: ติดตั้งเอง (Manual)

#### ขั้นที่ 1: Build แบบ release

ต้องมี Rust toolchain ก่อน โปรเจกต์นี้ใช้ Rust toolchain ที่ติดตั้งบน drive `D:`
(ไม่อยู่บน system `PATH`) และ target host คือ `x86_64-pc-windows-gnu` / MinGW —
ไม่ต้องการ MSVC, CMake หรือ NASM บน Windows ให้ใช้ wrapper script ในรีโปสำหรับ
ทุกคำสั่ง cargo:

```powershell
# From the repo root (Windows):
.\scripts\cargo.cmd build --release
```

```bash
# macOS/Linux:
cargo build --release
```

หรือตั้งค่า environment ครั้งเดียวต่อ shell บน Windows แล้วใช้ `cargo` ตรง ๆ:

```powershell
. .\scripts\env.ps1
cargo build --release
```

หลัง build ไฟล์ปฏิบัติการจะอยู่ที่ `target\release\rush-search.exe` (Windows)
หรือ `target/release/rush-search` (macOS/Linux)

#### ขั้นที่ 2: สร้างไฟล์ `.env`

คัดลอกเทมเพลต `.env.example` เป็น `.env` แล้วปรับค่าเท่าที่ต้องการ:

```powershell
Copy-Item .env.example .env
```

```bash
cp .env.example .env
```

หมายเหตุ: `.env.example` เป็นเทมเพลตตั้งต้น ไม่ใช่ภาพสะท้อนของค่าเริ่มต้น —
การคัดลอกจะ **ทับ** ค่าเริ่มต้นในตัวหลายค่า เช่น
`RUSH_SEARCH_FALLBACK_ENGINES=duckduckgo` (ค่าเริ่มต้นในตัว: `mojeek`) และ
`RUSH_SEARCH_MAX_CONTENT_CHARS=200000` (ค่าเริ่มต้นในตัว: `100000`)
ลบหรือแก้บรรทัดที่ต้องการใช้ค่าเริ่มต้นในตัวออกได้ ดูรายละเอียดที่
[Configuration reference](#configuration-reference)

#### ขั้นที่ 3: ลงทะเบียนกับ harness

แทน `<repo>` ในคำสั่งด้านล่างด้วย absolute path ของโฟลเดอร์โปรเจกต์นี้
เช่น `D:\Coding_Project\rush-search` บน Windows แล้วใช้เฉพาะ harness ที่คุณใช้

OpenCode (ลงทะเบียนแบบ global):

```powershell
opencode mcp add rush-search --global --env RUSH_SEARCH_CACHE_DIR=<repo>\.rush-cache --env RUSH_SEARCH_DOWNLOAD_DIR=<repo>\downloads --env RUSH_SEARCH_DOC_SANDBOX_DIR=<repo>\downloads --env RUSH_SEARCH_KEYSTORE_PATH=<repo>\.rush-cache\keystore.json --env RUSH_SEARCH_LOG_LEVEL=warn -- <repo>\target\release\rush-search.exe
```

Claude Code (ลงทะเบียนระดับผู้ใช้ `--scope user` ใช้ได้จากทุกโปรเจกต์):

```powershell
claude mcp add --scope user --transport stdio --env RUSH_SEARCH_CACHE_DIR=<repo>\.rush-cache --env RUSH_SEARCH_DOWNLOAD_DIR=<repo>\downloads --env RUSH_SEARCH_DOC_SANDBOX_DIR=<repo>\downloads --env RUSH_SEARCH_KEYSTORE_PATH=<repo>\.rush-cache\keystore.json --env RUSH_SEARCH_LOG_LEVEL=warn rush-search -- <repo>\target\release\rush-search.exe
```

Codex (เพิ่มลงใน `~/.codex/config.toml`):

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

บน macOS/Linux ให้เปลี่ยนเครื่องหมาย `\` เป็น `/` และ `rush-search.exe` เป็น
`rush-search` ในทุกคำสั่ง/ตัวอย่างด้านบน

#### ขั้นที่ 4: ตรวจยืนยัน

Restart harness ที่ใช้ แล้วตรวจว่ารายการ MCP เห็น `rush-search` ด้วยคำสั่งของ
harness นั้น (`opencode mcp list` / `claude mcp list` / `codex mcp list`)
จากนั้นลองเรียก tool `ping` ต้องตอบ `pong` กลับมาจึงถือว่าติดตั้งสำเร็จ

## ตั้งค่าสำหรับ MCP Client

เซิร์ฟเวอร์สื่อสารผ่าน stdio (JSON-RPC บน stdin/stdout) และพร้อมให้ MCP client
ทุกตัวใช้งาน: ห้ามเขียนออก stdout นอกจากข้อความ MCP, log ทั้งหมดไป stderr

### รันเซิร์ฟเวอร์โดยตรง (stdio transport)

```powershell
.\scripts\cargo.cmd run --release
```

```bash
cargo run --release
```

### ตัวอย่างคอนฟิก JSON สำหรับ harness อื่น

สำหรับ harness ที่ใช้ฟอร์แมต `mcpServers` มาตรฐาน ให้ชี้ client ไปที่ binary
ที่ build แล้ว (ได้ผลลัพธ์แบบเดียวกันนี้จาก `bootstrap.py --snippet` ในวิธีที่ 2):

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

### ลำดับความสำคัญของคอนฟิก

Priority: `RUSH_SEARCH_*` environment variables > `.env` file > defaults
ดูตารางตัวแปรทั้งหมดที่
[Configuration reference](#configuration-reference)

## เครื่องมือ MCP (14 ตัว)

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
  `other`. The default pool covers five category groups: DuckDuckGo, Bing and
  Mojeek tag every result as `web`; Wikipedia tags its results as `reference`;
  arXiv, Crossref, OpenAlex, PubMed and Semantic Scholar tag theirs as
  `academic`; GitHub tags its results as `code`; and GDELT tags its results
  as `news`. Filtering on a category no engine produces (for example
  `finance`) returns no results.
- `freshness` accepts `"วันนี้"`, `"สัปดาห์นี้"`, `"เดือนนี้"`, `"ทั้งหมด"`
  (anything else is treated as `"ทั้งหมด"` / all).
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

คำสั่งพัฒนา (development) อื่น ๆ ผ่าน wrapper เดียวกัน:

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
| `RUSH_SEARCH_BROWSER_TIMEOUT_SECONDS` | `60` | Reserved for the phase-2 browser backend. |
| `RUSH_SEARCH_BROWSER_ENABLED` | `false` | When `true`, enables the browser fallback renderer for pages needing JavaScript. Requires Chromium/Chrome/Edge on the host. |
| `RUSH_SEARCH_CHROMIUM_PATH` | *(unset)* | Path to the Chromium/Chrome/Edge executable. When unset, the server searches `PATH` and standard install locations. |
| `RUSH_SEARCH_AGENT_BACKEND` | `off` | Summarization backend: `off`, `api`, `claude-code`, or `codex`. |
| `RUSH_SEARCH_AGENT_API_URL` | `https://api.openai.com/v1/chat/completions` | LLM API endpoint used when `agent_backend=api`. |
| `RUSH_SEARCH_AGENT_API_KEY` | *(unset)* | LLM API key used when `agent_backend=api`; also readable from keystore key `agent_api_key`. |
| `RUSH_SEARCH_AGENT_MODEL` | `gpt-4o-mini` | LLM model used when `agent_backend=api`. |
| `RUSH_SEARCH_AGENT_TIMEOUT_SECONDS` | `60` | LLM request timeout in seconds when `agent_backend=api`. |
| `RUSH_SEARCH_OPENALEX_BASE_URL` | `https://api.openalex.org` | Base URL for the `paper_graph` tool's citation lookups. |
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

See the Architecture overview above for the full design.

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
  Semantic Scholar and GDELT are likewise keyless best-effort endpoints and
  may be rate-limited or throttled by their providers.
- **GitHub rate limits without auth**: the `github` engine calls the public
  search API unauthenticated, which GitHub throttles aggressively (roughly 10
  requests/minute per IP). Expect empty results or HTTP 403 under load until a
  token is wired in; the other engines keep working because failures are
  per-engine.

## Tags (GitHub Topics)

รายการแท็กแนะนำสำหรับตั้งค่าเป็น GitHub Topics ให้รีโปนี้ **หลังสร้างรีโปบน
GitHub แล้ว** (รอบนี้ยังไม่ได้ push ขึ้น GitHub และยังไม่ได้ตั้งค่าแท็กจริง):

- `mcp`
- `mcp-server`
- `rust`
- `search-engine`
- `web-search`
- `tokio`
- `rmcp`

## License

MIT — see LICENSE.
