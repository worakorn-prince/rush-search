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

## จุดเด่น

- **ค้นหา keyless 11 engines** — fan-out พร้อมกันและ fuse ด้วย RRF ไม่ต้องใช้ API key
- **Fetch เชิงลึกแบบมีการ์ด** — SSRF guard พร้อม DNS validation/pinning, redirect แบบตรวจทุก hop, อ่าน body แบบ stream พร้อมเพดานขนาด และ browser fallback ทางเลือก (หรือบังคับด้วย `force_browser`) สำหรับหน้า JavaScript
- **ค้นหาแคชภาษาไทยแบบแบ่งคำ** — ข้อความไทยที่แคชไว้ถูก segment เป็นคำตั้งแต่ตอน index และจับคู่แบบ ordered phrase พร้อม fallback แบบ tone-insensitive เมื่อวรรณยุกต์ในคำค้นผิด
- **เครื่องมือวิจัย** — `paper_graph` สร้างกราฟอ้างอิง (OpenAlex เป็นหลัก, Crossref/Semantic Scholar เป็น fallback) และ `ask` ที่ rerank candidate pool ขนาด 3 เท่าตามความเกี่ยวเนื่องกับคำค้นก่อนสรุปพร้อมอ้างอิง
- **ปลอดภัยโดยค่าเริ่มต้น** — ตรวจช่วง IP ของ SSRF ทุก hop (รวมที่อยู่แบบ 6to4/NAT64), ติดตั้งผ่าน npm แบบตรวจ checksum, และ CLI backend ของ `ask` ทำงานแบบ tool-less และถูก kill เมื่อหมดเวลา
- **ติดตั้งครั้งเดียวใช้ทุก harness** — ลงทะเบียนกับ OpenCode, Claude Code, Codex หรือ MCP client อื่น ๆ ผ่าน agent prompt, bootstrap กดครั้งเดียว, npm (`npx rush-search`), Cargo หรือไฟล์ prebuilt (รวม macOS Intel)

## Features

- **Search**: concurrent fan-out to DuckDuckGo, Bing and Mojeek (web),
  Wikipedia (reference), arXiv, Crossref, OpenAlex, PubMed and Semantic
  Scholar (academic), GitHub (code), and GDELT (news), fused with Reciprocal
  Rank Fusion (RRF), deduplicated,
  filtered, and attributed per engine. Circuit breaker + fallback-engine rescue
  when a primary engine fails. Deduplication is host-aware (same host +
  matching numeric title tokens), decoy-like results are demoted (×0.1) rather
  than dropped, and if every attempted engine fails `search` returns an engine
  error naming them instead of an empty result.
- **Fetch**: single-URL fetch with an SSRF guard (DNS-resolved IPs are
  validated fail-closed and pinned per hop), manual redirect validation,
  capped streaming reads, reader-mode extraction, content hashing and
  SQLite caching. Pass `force_browser: true` to prefer the browser render
  when the (off-by-default) browser backend is enabled; the browser
  fallback also renders automatically for HTML that extracts to under 200
  characters.
- **Fetch batch**: concurrent multi-URL fetch (max 50 URLs, bounded by
  `max_concurrent_fetch`); `force_browser` applies per URL.
- **Research**: search + fetch the top results' full content in one call.
- **Ask**: concise summary with source citations, via the configured agent
  backend (`RUSH_SEARCH_AGENT_BACKEND=api|claude-code|codex`; off by
  default). Fetches a candidate pool of up to 3× `max_results` pages
  (at most 10), re-ranks them by query relevance (title matches outweigh
  content matches; Thai-aware tokenization), then summarizes the top ones.
- **Downloads**: SSRF-guarded streaming download into `RUSH_SEARCH_DOWNLOAD_DIR`
  via a temporary `.part` file (renamed into place, never overwriting);
  `resume: true` continues an interrupted transfer from the `.part` file
  via HTTP Range.
- **Paper graph**: citation graph (references/citations) for a DOI, arXiv
  ID, OpenAlex ID/URL, or title text — OpenAlex first, Crossref as the
  fallback root source, and Semantic Scholar filling any side OpenAlex
  returned empty.
- **Cache search**: full-text search (SQLite FTS5) the content of pages already
  fetched and cached, with whitespace-collapsed snippets.
- **Structured extraction**: JSON-LD, Open Graph, Twitter Card, canonical URL,
  `meta[name]` values and microdata items from an HTML page.
- **Compare**: fetch 2–10 URLs and compare their content — size, pairwise
  Jaccard similarity, terms shared by every page and terms unique to each page.
- **Document reading**: extract text from PDF/DOCX documents (`read_doc`) via
  URL (SSRF-guarded) or a local file inside the configured sandbox. PDF text
  is decoded font-aware (`ToUnicode` CMap first, then CID-as-Unicode for
  Identity-H/V or WinAnsi/MacRoman/Standard + `Differences`). Scanned
  PDFs without a text layer are OCR'd (first 3 pages) when the external
  `pdftoppm` and `tesseract` tools are installed.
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
ก่อนหน้านั้นตรวจสุขภาพแบบโลคัล (ไม่มีการเข้าถึงเครือข่าย) ด้วย
`rush-search doctor` ได้: ตรวจ config, cache, keystore, engines, browser,
admin, agent, doc sandbox และ download dir โดย exit code 1 เกิดเฉพาะเมื่อ
check วิกฤต `config`/`cache` ล้มเหลวเท่านั้น

### วิธีที่ 4: ไฟล์สำเร็จรูปและตัวจัดการแพ็กเกจ (ไม่ต้อง build)

ไม่ต้องมี Rust toolchain ก็เลือกวิธีใดวิธีหนึ่งต่อไปนี้ได้:

- **GitHub Releases** — ดาวน์โหลดไฟล์ prebuilt ให้ตรงแพลตฟอร์มจาก
  https://github.com/worakorn-prince/rush-search/releases
  (`rush-search-windows-x64.exe`, `rush-search-linux-x64`,
  `rush-search-macos-arm64`, `rush-search-macos-x64`; ตรวจแฮชกับ
  `SHA256SUMS.txt` ในรีลีสเดียวกัน) วางไว้บน `PATH` แล้วลงทะเบียนพาธนั้นกับ
  harness ของคุณ
- **npx (npm ไม่ต้องติดตั้งถาวร)** — รันตรง ๆ ด้วย `npx rush-search`
  (แพ็กเกจ npm ชื่อ `rush-search`, bin `rush-search`; ขั้นตอน postinstall
  ดาวน์โหลดไฟล์ prebuilt ให้ตรงเครื่องและตรวจ SHA-256 เทียบ
  `SHA256SUMS.txt` แบบ fail-closed — ข้ามการตรวจเฉพาะโหมด local-copy
  `RUSH_SEARCH_BINARY` เท่านั้น) สำหรับ MCP client ให้ใช้
  `{"command": "npx", "args": ["-y", "rush-search"]}` หรือติดตั้งถาวรด้วย
  `npm install -g rush-search` แล้วเรียกคำสั่ง `rush-search` ตรง ๆ
- **crates.io (Cargo)** — `cargo install rush-search` (แพ็กเกจ crates.io ชื่อ
  `rush-search` ต้องมี Rust toolchain; จะติดตั้ง binary `rush-search` ลงใน
  โฟลเดอร์ bin ของ Cargo ให้)

รายละเอียดครบทุกวิธี การตรวจแฮช และขั้นตอนเผยแพร่ของผู้ดูแล ดู
[docs/getting-started.md](docs/getting-started.md) (หัวข้อ Prebuilt binaries
& package managers)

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
| `search` | `query`, `max_results?`, `categories?`, `include_domains?`, `exclude_domains?`, `include_text?`, `exclude_text?`, `freshness?`, `format?` | JSON | Fans out to engines concurrently, fuses with RRF, deduplicates, filters, and returns ranked results with engine attribution. If every attempted engine fails (or every circuit is open), returns an engine error naming them instead of an empty result. |
| `fetch` | `url`, `max_chars?`, `force_browser?`, `format?` | JSON | SSRF guard → cache lookup → HTTP (manual redirects, DNS-pinned) → reader-mode extraction → cache → truncate. `force_browser: true` prefers the browser render when the browser backend is enabled (falls back to the HTTP result otherwise). Returns `url`, `content`, `content_type`, `title`, `metadata`, `hash`. |
| `fetch_batch` | `urls` (1–50), `max_chars?`, `force_browser?`, `format?` | JSON | Fetches many URLs concurrently (bounded by `max_concurrent_fetch`); one entry per URL with content or an `error`. `force_browser` applies per URL. |
| `research` | `query`, `max_results?` (1–10), `max_chars?`, `format?` | Markdown | Searches, then fetches the extracted content of the top `max_results` pages in one pass; per-page failures are reported per item. |
| `cache_search` | `query`, `limit?` (1–50), `format?` | JSON | Full-text searches the content of pages already fetched and cached locally (SQLite FTS5; Thai text is word-segmented at index time and matched as ordered phrases, with a tone-insensitive loose fallback). Returns only cached, unexpired pages with `url`, `title`, `content_type`, `fetched_at`, `expires_at`, `hash`, and a collapsed `snippet`. |
| `extract_structured` | `url`, `format?` | JSON | SSRF-guarded fetch (5 MiB cap) of an HTML page, returning `title`, `canonical`, `open_graph`, `twitter`, `meta`, parsed `json_ld` (with `invalid_json_ld` count) and `microdata` items. Rejects non-HTML content types. |
| `compare` | `urls` (2–10), `max_chars?`, `format?` | JSON | Fetches several URLs and compares their extracted content lexically: per-page `chars`/`words`/`tokens`/`ok`/`error`, pairwise Jaccard similarity, terms shared by every page (≤ 20) and terms unique to each page (≤ 10). Per-page fetch failures are reported without failing the report. |
| `download` | `url`, `filename?`, `max_bytes?`, `resume?` | JSON | SSRF-guarded download of a file (not a web page) into the server's download directory (`RUSH_SEARCH_DOWNLOAD_DIR`). Streams to a temporary `.part` file (renamed into place, never overwriting — collisions become `name-1.ext`, `name-2.ext`, …); `resume: true` continues an interrupted transfer from the `.part` file via HTTP Range. Enforces the size cap (`RUSH_SEARCH_MAX_DOWNLOAD_BYTES`), sanitizes the filename, and returns `url`, `filename`, absolute `path`, `bytes`, `sha256`, `content_type`. |
| `read_doc` | `source`, `max_chars?`, `format?` | Markdown | Extracts text from a PDF or DOCX document. Accepts an http/https URL (SSRF-guarded) or a local file path inside `RUSH_SEARCH_DOC_SANDBOX_DIR`. PDF text is decoded font-aware (`ToUnicode` first, then Identity-H/V or WinAnsi/MacRoman/Standard + `Differences`); scanned PDFs are OCR'd (first 3 pages) when `pdftoppm` + `tesseract` are installed. Returns `source`, `kind` (`pdf`/`docx`), `title`, `text`, `chars`, `tokens`, `truncated`. Not for HTML pages (use `fetch`) or binary download (use `download`). |
| `paper_graph` | `identifier`, `direction?`, `limit?`, `format?` | JSON | Builds a citation graph (references/citations) for an academic work. OpenAlex is tried first; Crossref answers as the root source when OpenAlex cannot resolve it (by DOI or title text; OpenAlex W-ids are not retried as Crossref title searches), and Semantic Scholar fills a references/citations side that comes back empty. Returns `root`, `references`, `citations`, `source` (`openalex`/`crossref`), `warnings`, `truncated`. |
| `ask` | `query`, `max_results?` (1–5), `format?` | Markdown | Fetches a candidate pool of up to 3× `max_results` pages (at most 10), re-ranks them by query relevance (title matches outweigh content matches; Thai-aware tokenization), then summarizes the top `max_results` into a concise answer with source citations numbered in ranked order, via the configured agent backend (`RUSH_SEARCH_AGENT_BACKEND=api|claude-code|codex`). Requires an agent backend and an API key or CLI tool; for raw search results use `search` or `research`. |

Tool argument notes:

- `max_results` for `search` defaults to `10`.
- `max_results` for `research` defaults to `5` and must be in `1..=10`.
- `max_results` for `ask` defaults to `3` and must be in `1..=5`. `ask`
  fetches up to 3× that many candidate pages (at most 10), re-ranks them by
  query relevance, and summarizes only the top `max_results`.
- `limit` for `cache_search` defaults to `10` and must be in `1..=50`.
- `urls` for `compare` must contain `2..=10` non-blank URLs; `max_chars` must
  be at least `1` when given.
- `max_bytes` for `download` must be at least `1` and must not exceed
  `RUSH_SEARCH_MAX_DOWNLOAD_BYTES`; omitted means the configured cap. The
  `filename` argument is sanitized (last path segment, no separators, Unicode
  alphanumerics plus `.`/`-`/`_`, ≤ 100 chars). `resume: true` continues an
  interrupted download from the existing `.part` file via HTTP Range
  (default `false`: always start the `.part` file over).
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
  available for the requested categories.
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
  allows only `http`/`https`; blocks loopback, private (RFC1918 + ULA +
  CGNAT `100.64.0.0/10` + benchmarking `198.18.0.0/15` + site-local
  `fec0::/10`), link-local, reserved/multicast/unspecified/broadcast
  (including discard `100::/64` and Teredo `2001::/32`, plus `192.0.0.0/24`
  and `192.88.99.0/24`), and cloud metadata endpoints (`169.254.169.254`,
  `…250`, `…253`, Alibaba `100.100.100.200`, metadata domains).
  IPv4-mapped IPv6 (`::ffff:127.0.0.1`), NAT64 (`64:ff9b::/96`), and 6to4
  (`2002::/16`) embeddings are normalized to the embedded IPv4 before the
  check. Metadata **IP literals** stay blocked even when private hosts are
  allowed; metadata **domains** (`metadata.google.internal`,
  `metadata.azure.com`, …) are blocked only while `allow_private_hosts` is
  `false`.
- **DNS pinning** (`src/httpfetch.rs`, `resolve_client_for`): for domain
  hosts the resolver runs first, *every* resolved IP must pass the SSRF
  guard (fail closed — an empty result is an error), and the request is
  then pinned to the first resolved IP via a reqwest client bound with
  `.resolve(host, addr)`, cached per host+port+IP for 300 s, so the system
  resolver is not consulted again for that hop (DNS-rebinding mitigation
  for HTTP paths; the external-browser path below is exempt).
- **Redirects**: the HTTP client never auto-follows. Every hop (up to 5) is
  validated by the SSRF guard *before* the request is sent, including
  `301/302/303/307/308` and relative `Location` values; `authorization` and
  `cookie` headers are dropped when a redirect crosses to another host/port.
- **Fetch caps**: response bodies are streamed chunk-by-chunk with a byte
  ceiling (`collect_capped`) instead of being buffered whole — `fetch_text`
  aborts past `max_content_chars × 4` bytes (minimum 1 MiB), and the raw
  page fetch behind `fetch`/`fetch_batch` aborts past
  `max_response_bytes` bytes (default 5 MiB, minimum 64 KiB).
- **Browser fallback** (`src/browser.rs`, off by default): when enabled and
  a Chromium-compatible browser is found, JavaScript pages are rendered by
  launching the external browser — automatically for HTML extracting to
  under 200 characters, or as the primary result when a call passes
  `force_browser: true`. The browser follows redirects itself, so the SSRF
  guard can only inspect the *initial* URL — enable only for trusted sources.
- **Reader-mode** (`src/reader.rs`): selects the main container
  (`main`, `article`, `[role=main]`, `#content`, `.post-content`, …), removes
  noise subtrees by tag, ARIA `role` and class token (ads, sidebar, widget,
  cookie, newsletter, promo, banner, social, share, related, comments, scripts,
  styles, nav, header, footer, …), preserves direct text nodes, converts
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

## Search pipeline

- Fan-out to the configured engines with bounded concurrency (semaphore sized
  by `RUSH_SEARCH_MAX_CONCURRENT_FETCH`, default 8) and a token-bucket
  rate limiter (global + per-engine) acquired inside each engine task;
  results are collected as engines finish (`FuturesUnordered`).
- RRF fusion, near-duplicate removal, and category/domain/text/freshness
  filtering. Deduplication merges results with identical normalised URLs
  unconditionally; title similarity may only merge results when the
  normalised host also matches (`www.` stripped), the titles are similar,
  *and* the multisets of numeric title tokens match (no numbers on either
  side passes) — so similar titles on different domains, or different
  version numbers on the same host, are never collapsed. Decoy-like results
  (title almost identical to the query, or an empty/short snippet) are
  demoted (score × 0.1, re-sorted before truncation) instead of being
  dropped, so an official page whose title matches the query exactly still
  appears.
- Circuit breaker per engine (held by the server's long-lived aggregator;
  failure threshold default 3, cooldown default 300s; exactly one half-open
  probe at a time); failed engines are skipped until their cooldown
  expires, and fallback engines rescue empty result sets. If every
  attempted engine fails, `search` returns an engine error naming the
  failed engines (without entering rescue); if no engine may be attempted
  because every circuit is open, it returns an "unavailable: circuit
  breakers open" error. A partial failure with at least one successful
  engine — even one returning zero results — stays `Ok`.
- **Engine redirect unwrapping** (`unwrap_redirect_url` in
  `src/engines/base.rs`): DuckDuckGo searches start from the first result
  page (its request carries no `s` offset parameter; the single fetched
  page is truncated to `max_results`), and the DuckDuckGo and Bing HTML
  engines resolve relative/protocol-relative hrefs against the engine base
  and unwrap their redirect wrappers (DuckDuckGo `/l/?uddg=…`, Bing
  `/ck/a?u=…`, including the `a1`-prefixed base64url form) to the real
  destination before URL normalisation and cross-engine dedup. At most two
  layers are peeled, and a peeled target is accepted only when it parses
  as `http`/`https`; otherwise the absolute, normalised wrapper URL is
  kept. Other engines pass direct hrefs through unchanged.

## Cache

- SQLite via bundled `rusqlite`, WAL journal mode, FTS5 index for page content
  kept in sync by triggers.
- Thai text is indexed word-segmented (`content_seg`/`title_seg`, via the
  in-module dynamic-programming segmenter over the built-in dictionary
  ported from `thai-fts`: the whole run is split to maximize
  dictionary-covered characters, then minimize tokens/unknown tokens,
  with a bounded syllable fallback for unknown spans) plus a
  tone-stripped `loose` column; queries segment Thai chunks into ordered
  FTS5 phrases and fall back to the loose column when a strict search finds
  nothing (see `src/cache.rs` / `src/cache_search.rs`). The same Thai
  tokenizer feeds `compare`, and when the segmentation algorithm version
  (`PRAGMA user_version`) is old, stored segments are recomputed once at
  startup from the original content.
- Page rows are UPSERTed (stable rowid, no FTS drift); the FTS index is
  rebuilt once at startup to heal older databases.
- Entries expire by TTL (`cache_ttl_seconds`, default 24 h / `86400` s) and the
  store is LRU-evicted to `cache_max_size_mb` (default 500 MB) after writes.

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

## Configuration reference

| Variable | Default | Meaning |
|----------|---------|---------|
| `RUSH_SEARCH_LOG_LEVEL` | `info` | stderr log level (`error`…`trace`). |
| `RUSH_SEARCH_CACHE_DIR` | `.rush-cache` | SQLite cache directory. |
| `RUSH_SEARCH_CACHE_TTL_SECONDS` | `86400` | Cache entry TTL (24 h). |
| `RUSH_SEARCH_CACHE_MAX_SIZE_MB` | `500` | Cache size cap in MB. |
| `RUSH_SEARCH_CACHE_READ_CONNECTIONS` | `4` | Read-only SQLite connections on the same WAL database, selected round-robin for cache reads (clamped to `1..=16`). Writes still use the single writer connection. |
| `RUSH_SEARCH_DEFAULT_ENGINES` | `duckduckgo,bing,mojeek` | Engines used for search (comma-separated). |
| `RUSH_SEARCH_FALLBACK_ENGINES` | `mojeek` | Rescue engines when primary results are empty. |
| `RUSH_SEARCH_ENGINE_COOLDOWN_SECONDS` | `300` | Circuit-breaker cooldown per engine. |
| `RUSH_SEARCH_ENGINE_FAILURE_THRESHOLD` | `3` | Consecutive failures per engine that open its circuit breaker (clamped to at least 1). |
| `RUSH_SEARCH_REQUEST_TIMEOUT_SECONDS` | `30` | Per-request timeout. |
| `RUSH_SEARCH_USER_AGENT` | `rush-search/0.3.0` | User-Agent for HTTP requests. |
| `RUSH_SEARCH_MAX_CONCURRENT_FETCH` | `8` | Concurrent fetch/batch limit. |
| `RUSH_SEARCH_RATE_LIMIT_PER_MIN` | `60` | Requests per minute (per engine and global). |
| `RUSH_SEARCH_MAX_CONTENT_CHARS` | `100000` | Default character cap for fetched content. |
| `RUSH_SEARCH_MAX_RESPONSE_BYTES` | `5242880` | Maximum response-body bytes accepted for a fetched page (5 MiB, clamped to at least 64 KiB). |
| `RUSH_SEARCH_DOWNLOAD_DIR` | `./downloads` | Directory the `download` tool writes into (created on demand). |
| `RUSH_SEARCH_MAX_DOWNLOAD_BYTES` | `52428800` | Maximum bytes per `download` call (50 MiB). |
| `RUSH_SEARCH_DOC_SANDBOX_DIR` | *(unset)* | Directory allowed for local `read_doc` file access. Local reading is disabled unless this is set. |
| `RUSH_SEARCH_MAX_DOC_BYTES` | `20971520` | Maximum bytes per `read_doc` call (20 MiB). |
| `RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS` | `30` | Per-command timeout for the external OCR tools (`pdftoppm`/`tesseract`) used as the `read_doc` fallback for scanned PDFs. Must be at least 1; a timed-out child process is killed. |
| `RUSH_SEARCH_OPENALEX_BASE_URL` | `https://api.openalex.org` | Base URL for OpenAlex API requests used by `paper_graph`. |
| `RUSH_SEARCH_ALLOW_PRIVATE_HOSTS` | `false` | Escape hatch for loopback/private hosts (tests/local dev); metadata IP literals stay blocked. |
| `RUSH_SEARCH_KEYSTORE_PATH` | `.rush-cache/keystore.json` | Path to the JSON keystore file (`key → value` strings, hot-reloaded on change). |
| `RUSH_SEARCH_GITHUB_TOKEN` | *(unset)* | GitHub personal access token. When set, the `github` engine sends `Authorization: Bearer` and gets a higher rate limit. Takes precedence over the keystore `github_token` entry. |
| `RUSH_SEARCH_PREWARM` | `true` | When `true`, the server cleans expired cache entries and enforces the size limit on startup. Never fails server start. |
| `RUSH_SEARCH_BROWSER_HEADLESS` | `true` | Accepted in config; browser renders always pass `--headless=new` to the external browser regardless of this value (`src/browser.rs`). |
| `RUSH_SEARCH_BROWSER_POOL_SIZE` | `2` | Maximum concurrent browser renders, clamped to `1..=8` (`src/browser.rs`). |
| `RUSH_SEARCH_BROWSER_TIMEOUT_SECONDS` | `60` | Overall browser render timeout in seconds; half of it is also passed as the browser `--virtual-time-budget`. |
| `RUSH_SEARCH_BROWSER_ENABLED` | `false` | When `true`, enables the browser fallback renderer for pages needing JavaScript. Requires Chromium/Chrome/Edge on the host. |
| `RUSH_SEARCH_CHROMIUM_PATH` | *(unset)* | Path to the Chromium/Chrome/Edge executable. When unset, the server searches `PATH` and standard install locations. |
| `RUSH_SEARCH_AGENT_BACKEND` | `off` | Summarization backend: `off`, `api`, `claude-code`, or `codex`. |
| `RUSH_SEARCH_AGENT_API_URL` | `https://api.openai.com/v1/chat/completions` | LLM API endpoint used when `agent_backend=api`. |
| `RUSH_SEARCH_AGENT_API_KEY` | *(unset)* | LLM API key used when `agent_backend=api`; also readable from keystore key `agent_api_key`. |
| `RUSH_SEARCH_AGENT_MODEL` | `gpt-4o-mini` | LLM model used when `agent_backend=api`. |
| `RUSH_SEARCH_AGENT_TIMEOUT_SECONDS` | `60` | Agent request timeout in seconds: LLM calls (`api`) and CLI backends (`claude-code`/`codex`, killed on timeout). |
| `RUSH_SEARCH_CROSSREF_BASE_URL` | `https://api.crossref.org` | Base URL for Crossref REST API requests used by `paper_graph` when OpenAlex cannot resolve the root work (DOI lookup or title search). |
| `RUSH_SEARCH_SEMANTICSCHOLAR_BASE_URL` | `https://api.semanticscholar.org/graph/v1` | Base URL for Semantic Scholar Graph API requests used by `paper_graph` to fill references/citations that OpenAlex returned empty. |
| `RUSH_SEARCH_ADMIN_ENABLED` | `false` | When `true`, enables the loopback-only admin HTTP page. No authentication unless `RUSH_SEARCH_ADMIN_TOKEN` is set; accepts loopback addresses only. |
| `RUSH_SEARCH_ADMIN_BIND` | `127.0.0.1:7878` | Bind address for the admin HTTP page. Must be a loopback address (e.g. `127.0.0.1:7878` or `[::1]:7878`). |
| `RUSH_SEARCH_ADMIN_TOKEN` | *(unset)* | Optional admin token. Empty/whitespace means unset (loopback-only, no authentication — the default). When set, every admin route except `GET /healthz` requires a matching `Authorization: Bearer <token>` or `X-Admin-Token: <token>` header and otherwise returns `401 {"error":"unauthorized"}`. Never logged or shown in `/api/config`. |

## Admin page

The admin page is a small, loopback-only HTTP interface for checking server
status and viewing (redacted) configuration. It is **disabled by default** and
has **no authentication by default** — it only accepts loopback addresses so it
cannot be reached from the network without a proxy in front of it. Optionally,
setting `RUSH_SEARCH_ADMIN_TOKEN` requires a matching `Authorization: Bearer`
or `X-Admin-Token` header on every route except `GET /healthz` (including the
dashboard); requests without a valid token get `401`. `/api/status` also
reports live per-engine metrics (`successes`/`failures`/`last_error`) plus the
live circuit-breaker state (`circuit_state` and `consecutive_failures`).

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

## Known limitations

- **S7 — synchronous cache, split read/write connections**: `rusqlite` is
  synchronous, so the async cache wrappers run the blocking calls via
  `spawn_blocking` (`src/cache.rs`) and the async runtime is never blocked.
  Writes still serialize on the single writer connection behind a `Mutex`,
  but read-only paths (`get_page`, `get_search`, `search_pages_fts`,
  `stats`) now run in parallel against a round-robin pool of read-only
  connections (default 4, `RUSH_SEARCH_CACHE_READ_CONNECTIONS`, clamped to
  `1..=16`) on the same WAL database (each reader sets
  `PRAGMA busy_timeout` to 5000 ms), so reads no longer queue behind writes.
  The remaining serialization point is concurrent writers, which are
  intentionally kept on the one writer connection.
- **DNS rebinding — pinned on HTTP paths, exempt in the browser path**:
  HTTP fetches resolve each hostname, validate *every* resolved IP
  fail-closed, and pin the request to a resolved IP per hop (300 s cache),
  so the check and the connection use the same address. The external
  browser fallback/forced rendering is the exception: the browser resolves
  and follows redirects itself, so only the initial URL is SSRF-checked.
- **Browser fallback is off by default**: JavaScript rendering requires
  `RUSH_SEARCH_BROWSER_ENABLED=true` plus a Chromium/Chrome/Edge binary on
  the host; `force_browser: true` forces the render per fetch call but
  falls back to the HTTP result when the browser is unavailable or fails.
- **Deeply nested markup parses quadratically**: html5ever checks the
  p-in-button-scope for every `<div>` start tag by scanning the
  open-element stack, so parsing is O(depth²) in the nesting depth
  (measured 31 s for 16k nested `<div>`s in a debug build). The
  256-level extraction ceiling above prevents a stack overflow during
  reader/structured extraction, but a page nested tens of thousands of
  `<div>`s deep can still take a long time just to parse.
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
  PDFs without a text layer are OCR'd (first 3 pages) only when the external
  `pdftoppm` and `tesseract` tools are installed, and otherwise return the
  usual "no extractable text" error. The synchronous PDF/DOCX parsing runs
  in `tokio::task::spawn_blocking`, and the OCR subprocesses run via
  `tokio::process::Command` with `kill_on_drop(true)` under a per-command
  timeout (`RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS`, default 30s) — on timeout
  the child is killed and reaped, so a hung OCR tool cannot hang `read_doc`.
- **Thai cache search is word-segmented**: contiguous Thai text is
  segmented into words at index time and queries are matched as ordered
  phrases, with a tone-insensitive loose fallback when a strict search
  finds nothing.
- **Downloads resume via `.part`**: `download` streams files that pass the
  SSRF guard to a temporary `.part` file (aborting past the size cap), then
  renames it into place. With `resume: true`, an interrupted transfer is
  continued from the existing `.part` file via HTTP Range; the default
  (`resume: false`) always restarts, and a failed non-resume transfer
  deletes its `.part` file.
- **Admin page has no authentication by default**: it is loopback-only and
  disabled by default; setting `RUSH_SEARCH_ADMIN_TOKEN` optionally
  requires a token header on every route except `GET /healthz`. Do not
  expose it beyond loopback either way.
- **The `ask` agent backend needs its own credentials**: the `api` backend
  requires an API key, and the `claude-code`/`codex` backends require that
  CLI installed and signed in. The CLI backends run tool-less
  (`claude --tools "" --disallowedTools mcp__*`; `codex exec --sandbox
  read-only --ephemeral`), the prompt treats web content as untrusted
  evidence, and a timed-out CLI process is killed.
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
