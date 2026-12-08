# Architecture — Search MCP (Rust Implementation)

---

## 1. ภาพรวมระบบ

ระบบนี้คือ **MCP Server** (Model Context Protocol) สำหรับค้นหาเว็บ ดึงหน้าเว็บ และอ่านเอกสาร โดยไม่ต้องใช้ API Key ทำงานผ่าน stdio (ค่าเริ่มต้น) หรือ HTTP streamable-teleport เปิดให้ LLM เรียกใช้ผ่านเครื่องมือ (tools) ต่างๆ

คุณสมบัติหลัก:
- รองรับหลาย search engine พร้อมกันแบบ parallel (async fan-out ด้วย Tokio)
- มีระบบสุขภาพของ engine (circuit breaker) สลับ engine อัตโนมัติเมื่อตัวใดตัวหนึ่งล้มเหลว
- มีระบบแคชผลลัพธ์ใน SQLite (รองรับ FTS5 สำหรับค้นหาข้อความในหน้าที่ดึงมาแล้ว)
- รองรับทั้ง HTTP fetch และ browser render (หรือเรียก Chromium ผ่านภายนอก)
- มีระบบความปลอดภัย (SSRF guard) ป้องกันการเข้าถึง IP ภายใน/loopback
- มี engine เสริมสำหรับกรณีที่ต้องใช้ API key หรือ sign-in (เช่น Brave, Serper, Codex)
- แจกจ่ายเป็น binary เดียว ไม่ต้องติดตั้ง runtime บนเครื่องผู้ใช้

---

## 2. เป้าหมายการออกแบบ (Rust-specific)

| เป้าหมาย | รายละเอียด |
|---------|------------|
| ประสิทธิภาพสูง | ใช้ Rust แบบ native compilation, ไม่มี garbage collector, เร็วกว่า Python หลายเท่า |
| หน่วยความจำต่ำ | ระบบ ownership ของ Rust ควบคุมหน่วยความจำได้แม่นยำ เหมาะรันเป็นบริการตลอดเวลา |
| แจกจ่ายง่าย | คอมไพล์เป็น binary เดียว static-linked ไม่ต้องพึ่ง Python venv หรือ runtime |
| ไม่ต้องใช้ API Key | ทุก engine ใน default pool ต้องทำงานได้โดยไม่ต้องมี API key |
| ทนทานต่อความล้มเหลว | engine ใดล้มเหลวไม่ควรทำให้การค้นหาทั้งหมดล้มเหลว |
| ความปลอดภัย | ป้องกัน SSRF, ไม่อนุญาตให้เข้าถึง IP ภายในโดยค่าเริ่มต้น |
| แคชผลลัพธ์ | ลดการเรียก engine ซ้ำๆ ประหยัดเวลาและแบนด์วิดท์ |
| ขยายได้ง่าย | เพิ่ม engine ใหม่ได้โดยการ implement trait `Engine` แยกต่างหาก |
| สนับสนุนภาษาไทย | ตรวจจับสคริปต์ของภาษาในคำค้นหาแล้วเลือก region ที่เหมาะสม |
| Concurrency ปลอดภัย | ใช้ Tokio async runtime, แบ่งงานแบบ parallel โดยไม่ต้องกลัว data race |

---

## 3. สถาปัตยกรรมระบบ (ระดับสูง)

```
┌─────────────────────────────────────────────────────────────┐
│                   MCP Client (Opencode, etc.)                │
└──────────────────────┬──────────────────────────────────────┘
                       │ stdio / streamable-http
┌──────────────────────▼──────────────────────────────────────┐
│                      MCP Server (Rust + Tokio)               │
│  ┌─────────────┐  ┌─────────────┐  ┌─────────────────────┐  │
│  │ Tool Layer  │  │ Config Layer│  │ Secret / Keystore   │  │
│  │ (search,    │  │ (serde +    │  │ (API keys, secrets) │  │
│  │  fetch, ..) │  │  clap +     │  │                     │  │
│  │             │  │  dotenvy)   │  │                     │  │
│  └──────┬──────┘  └──────┬──────┘  └──────────┬──────────┘  │
│         │                │                     │             │
│         ▼                ▼                     ▼             │
│  ┌─────────────────────────────────────────────────────────┐ │
│  │              Aggregator (แกนหลักของการค้นหา)            │ │
│  │  - Async fan-out ถึงหลาย engine พร้อมกัน (Tokio)       │ │
│  │  - รวมผลด้วย RRF (Reciprocal Rank Fusion)               │ │
│  │  - ลบผลซ้ำ (deduplication)                               │ │
│  │  - Circuit breaker (สุขภาพ engine)                      │ │
│  │  - Rescue (engine สำรองเมื่อผลว่างเปล่า)                 │ │
│  └──────────────────────┬──────────────────────────────────┘ │
│                         │                                      │
│         ┌───────────────┴───────────────┐                      │
│         ▼                               ▼                      │
│  ┌─────────────────────┐   ┌─────────────────────────┐        │
│  │ Search Engine Layer │   │   Fetch Layer           │        │
│  │ (trait Engine)      │   │ (reqwest + browser)     │        │
│  │                     │   │                         │        │
│  │ - DuckDuckGo        │   │ - HTTP fetch            │        │
│  │ - Bing              │   │ - Reader-mode extraction│        │
│  │ - Mojeek            │   │ - PDF/DOCX parser       │        │
│  │ - arXiv             │   │ - Image/asset describe  │        │
│  │ - ...               │   │ - Browser fallback      │        │
│  └─────────────────────┘   └─────────────────────────┘        │
│                         │                                      │
│         ┌───────────────┴───────────────┐                      │
│         ▼                               ▼                      │
│  ┌─────────────────────┐   ┌─────────────────────────┐        │
│  │ URL Safety (SSRF)   │   │ Cache Layer (SQLite)    │        │
│  │ (ป้องกัน IP ภายใน) │   │ (rusqlite/sqlx + FTS5)  │        │
│  └─────────────────────┘   └─────────────────────────┘        │
└─────────────────────────────────────────────────────────────┘
```

---

## 4. คำแนะนำ Crates (Rust Ecosystem)

### 4.1 หลัก

| ส่วนงาน | Crate ที่แนะนำ | รายละเอียด |
|---------|--------------|------------|
| MCP protocol | `modelcontextprotocol-sdk` | Rust SDK สำหรับสร้าง MCP server |
| Async runtime | `tokio` | Async runtime หลักของ Rust |
| HTTP client | `reqwest` | HTTP client แบบ async, รองรับ redirect, gzip, charset |
| Config/env | `serde` + `dotenvy` + `clap` | อ่าน environment variables และไฟล์ `.env` |
| Serialization | `serde` + `serde_json` | แปลง struct เป็น JSON และกลับ |
| Logging | `tracing` + `tracing-subscriber` | structured logging แทนที่ `println!` |
| CLI arguments | `clap` | กำหนด argument และ subcommand ของโปรแกรม |

### 4.2 Search & Parse

| ส่วนงาน | Crate ที่แนะนำ | รายละเอียด |
|---------|--------------|------------|
| HTML parsing | `scraper` หรือ `select` | แยกข้อมูลจาก HTML ด้วย CSS selector |
| Reader-mode | เขียนเอง หรือหา crate อื่น | ดึงเนื้อหาหลักจากหน้าเว็บ ตัดส่วนหัวท้ายออก |
| URL parsing | `url` crate | แยก host, path, query จาก URL อย่างปลอดภัย |
| Date parsing | `chrono` | แปลงวันที่จากรูปแบบต่างๆ เป็น ISO 8601 |
| Fuzzy matching | `rust-fuzzy` หรือเขียนเอง | เปรียบเทียบชื่อเรื่องที่คล้ายกันสำหรับ dedup |

### 4.3 Documents & Media

| ส่วนงาน | Crate ที่แนะนำ | รายละเอียด |
|---------|--------------|------------|
| PDF parsing | `pdf-extract` หรือ `lopdf` | อ่านข้อความจากไฟล์ PDF |
| DOCX parsing | `docx` หรือเขียนเอง | อ่านข้อความจากไฟล์ DOCX |
| Image metadata | `image` crate | อ่านขนาดรูปภาพ, ชนิดไฟล์ โดยไม่ต้อง decode ทั้งหมด |
| Hashing | `sha2` | คำนวณ SHA-256 ของไฟล์ที่ดาวน์โหลด |

### 4.4 Database & Cache

| ส่วนงาน | Crate ที่แนะนำ | รายละเอียด |
|---------|--------------|------------|
| SQLite | `rusqlite` (sync) หรือ `sqlx` (async) | ฐานข้อมูลแคช, รองรับ FTS5 |
| Async SQLite | `sqlx` + `sqlite` feature | ใช้ร่วมกับ Tokio ได้โดยไม่ต้อง spawn thread |

### 4.5 Browser (ตัวเลือก)

| ส่วนงาน | Crate ที่แนะนำ | รายละเอียด |
|---------|--------------|------------|
| Browser automation | `webdriver` หรือเรียก Chromium ผ่าน `std::process::Command` | เปิดเบราว์เซอร์ headless สำหรับหน้าที่ต้องใช้ JavaScript |

---

## 5. องค์ประกอบหลัก (Core Components)

### 5.1 Entry Point & MCP Server (`src/main.rs`, `src/server.rs`)
- สร้าง MCP server instance โดยใช้ `modelcontextprotocol-sdk`
- กำหนดชื่อ, คำอธิบาย, คำแนะนำการใช้งาน
- ลงทะเบียนเครื่องมือ (tools) ต่างๆ
- รองรับ transport ทั้ง stdio และ streamable-http
- ใช้ `tokio::main` เป็น entry point ของ async runtime

### 5.2 Configuration Layer (`src/config.rs`)
- อ่านค่าตั้งค่าจาก environment variables (prefix เช่น `SEARCH_MCP_*`)
- อ่านไฟล์ `.env` ด้วย `dotenvy`
- ใช้ `serde` สำหรับ deserialize การตั้งค่า
- ใช้ `clap` สำหรับ command-line arguments override
- หมวดการตั้งค่าหลัก:
  - **Cache**: ที่เก็บแคช, TTL, ขนาดสูงสุด
  - **Engines**: รายการ engine เริ่มต้น, engine สำรอง, engine ค้นหาใหม่, engine ตามภาษา
  - **Health**: การตรวจสอบสุขภาพ engine, เวลาพัก (cooldown) เมื่อล้มเหลว
  - **Network**: timeout, user-agent, rate limit ต่อนาที
  - **Browser**: headless mode, ขนาด pool, timeout การเปิดเบราว์เซอร์
  - **Safety**: SSRF guard, อนุญาต host ภายในหรือไม่, โฟลเดอร์ sandbox
  - **Agent**: ตัวเลือกสำหรับผู้ช่วยตอบคำถาม (off / api / claude-code / codex)

### 5.3 Secret & Credential Store (`src/keystore.rs`)
- จัดเก็บ API key สำหรับ engine ที่ต้องการ
- อ่านจาก environment variable ก่อน, จากนั้นค่อยอ่านจากไฟล์ JSON
- รองรับการโหลดใหม่เมื่อไฟล์เปลี่ยน (hot-reload)
- เขียนไฟล์อย่างปลอดภัย (permission 0600 บน Unix, เขียนผ่านไฟล์ชั่วคราวแล้วแทนที่)

### 5.4 Search Engine Layer (`src/engines/`)

สร้าง trait `Engine` เป็นฐานสำหรับ search engine แต่ละตัว:

```rust
// แนวคิดการออกแบบ (ไม่ใช่โค้ดต้นฉบับ)
trait Engine {
    fn name(&self) -> &str;
    fn needs_browser(&self) -> bool;
    fn categories(&self) -> Vec<String>;
    fn description(&self) -> &str;
    fn build_url(&self, query: &str, max_results: usize, filters: Option<&SearchFilters>) -> String;
    fn parse(&self, html: &str) -> Vec<SearchResult>;
    async fn search(&self, query: &str, max_results: usize, filters: Option<&SearchFilters>) -> Result<Vec<SearchResult>, EngineError>;
    fn claims(&self, query: &str) -> bool { false }
    fn is_available(&self) -> bool { true }
}
```

โครงสร้าง `engines/`:
```
engines/
├── mod.rs          # registry ของ engine ทั้งหมด
├── base.rs         # trait Engine, SearchResult, SearchFilters, EngineError
├── duckduckgo.rs
├── bing.rs
├── mojeek.rs
├── arxiv.rs
├── openalex.rs
├── crossref.rs
├── pubmed.rs
├── github.rs
├── wikipedia.rs
├── ... (engine แต่ละตัว)
└── registries.rs   # หมวดหมู่และโฮสต์สำหรับกรองผล
```

ตัวอย่าง engine ที่ควรมี:

| กลุ่ม | ตัวอย่าง engine |
|------|----------------|
| Web search général | DuckDuckGo, Bing, Mojeek, AnySearch |
| News | GoogleNews, GDELT |
| Academic/Paper | arXiv, OpenAlex, Crossref, PubMed, SemanticScholar |
| Code/GitHub | GitHub, GitLab, StackExchange |
| Reference | Wikipedia, OpenLibrary, IMDb |
| Finance | YahooFinance, Frankfurter (exchange rate) |
| Security | NVD, CISA KEV, OSV |
| Gov/Stats | Gov.uk, IMF, WorldBank, OpenMeteo |
| Image/Dataset | Openverse, Zenodo, DataEuropa |

### 5.5 Aggregator (`src/aggregator.rs`)

แกนหลักของการค้นหา โดยใช้ Tokio สำหรับ concurrent execution:

- รับคำค้นหา แล้วส่งไปยังหลาย engine พร้อมกันด้วย `tokio::join!` หรือ `futures::future::join_all`
- รวมผลลัพธ์จากทุก engine ด้วยวิธี **RRF (Reciprocal Rank Fusion)**
- ลบผลซ้ำ (deduplication) โดยใช้ URL และชื่อเรื่องที่คล้ายกัน (ใช้ `rust-fuzzy` หรือเขียนเอง)
- กรองผลตามหมวดหมู่ (category), โดเมนที่รวม/ยกเว้น, ข้อความที่รวม/ยกเว้น
- ตรวจสอบความสดใหม่ (freshness) เช่น "วันนี้", "สัปดาห์นี้"
- มีระบบ **circuit breaker** — engine ที่ล้มเหลวจะถูกพักไว้ชั่วคราว แล้วค่อยลองใหม่ภายหลัง
- มีระบบ **rescue** — เมื่อผลค้นหาว่างเปล่า ลอง engine สำรองอีกครั้งแบบจำกัดเวลา
- ตรวจจับ "decoy" (หน้าที่ตอบแค่คำแรกของคำค้นหา) และตัดทิ้ง

### 5.6 Fetch Layer (`src/fetcher.rs`, `src/httpfetch.rs`)

- ดึงหน้าเว็บผ่าน HTTP ด้วย `reqwest` (รองรับ redirect, gzip, charset)
- ถ้าเป็นหน้า HTML ใช้ตัวอ่านแบบ reader-mode เพื่อตัดส่วนหัวท้าย ข้อความโฆษณา ออก เหลือแต่เนื้อหาหลัก
- ถ้าเป็นรูปภาพ/วิดีโอ/ไฟล์ไบนารี ให้คำอธิบายแทน (ขนาด, ชนิดไฟล์, hash, ขนาดรูปภาพ)
- ถ้าเป็นเอกสาร (PDF, DOCX) ให้แปลงเป็นข้อความ
- รองรับการเปิดด้วยเบราว์เซอร์ (หรือเรียก Chromium ผ่านภายนอก) สำหรับหน้าที่ต้องใช้ JavaScript
- มีระบบแคชหน้าเว็บใน SQLite
- จำกัดขนาดเนื้อหาสูงสุด (max content chars) เพื่อไม่ให้หนักเกินไป

### 5.7 URL Safety (SSRF Guard) (`src/url_safety.rs`)

- ตรวจสอบก่อนดึง URL ว่าไม่ใช่ IP ภายใน (loopback, link-local, private, reserved)
- ป้องกันการเข้าถึง metadata endpoint ของ cloud (เช่น 169.254.169.254)
- อนุญาตให้ปิดการตรวจสอบนี้ได้หากผู้ดูแลระบุชัดเจน (escape hatch)
- ตรวจสอบทั้งก่อนอ่านแคช และก่อนดึงจริง

### 5.8 Cache Layer (`src/cache.rs`)

- ใช้ SQLite เป็นฐานข้อมูลแคช (แนะนำ `sqlx` สำหรับ async หรือ `rusqlite` สำหรับ sync wrapped in `tokio::task::spawn_blocking`)
- แคชผลการค้นหา (search cache) และแคชเนื้อหาหน้าเว็บ (page cache)
- รองรับ FTS5 (Full-Text Search) สำหรับค้นหาข้อความในหน้าที่แคชไว้แล้ว
- มี TTL (เวลาหมดอายุ) และจำกัดขนาดไฟล์แคชสูงสุด
- ลบแคชเก่าอัตโนมัติเมื่อหมดอายุหรือเกินขนาด

### 5.9 Rate Limiter (`src/ratelimit.rs`)

- จำกัดจำนวนคำขอต่อนาที (ต่อ engine และรวมทั้งระบบ)
- ใช้ `tokio` ร่วมกับ token bucket algorithm
- ป้องกันการส่งคำขอถี่เกินไปจนถูกปิดกั้น

### 5.10 Sessions (`src/sessions.rs`)

- จัดการ HTTP session ที่ใช้ร่วมกัน (cookie jar, connection pooling)
- ใช้ `reqwest::Client` ที่ reuse connection ได้
- จัดการ cookie อย่างเหมาะสมเพื่อไม่ให้คำขอหนึ่งส่งผลต่อคำขอถัดไป

### 5.11 Tools (`src/server.rs` หรือแยกไฟล์)

ออกแบบเครื่องมือดังนี้ โดยแต่ละตัวมีคำอธิบายชัดเจนว่าใช้เมื่อไร ไม่ควรใช้เมื่อไร:

| เครื่องมือ | ทำอะไร |
|-----------|--------|
| `search` | ค้นหาหลาย engine พร้อมกัน คืนรายการลิงก์พร้อมคำสรุป |
| `fetch` | ดึงเนื้อหาหน้าเดียวจาก URL ที่รู้อยู่แล้ว |
| `fetch_batch` | ดึงหลาย URL พร้อมกัน |
| `research` | ค้นหาแล้วดึงเนื้อหาในครั้งเดียว (search + fetch รวมกัน) |
| `read_doc` | อ่านเอกสาร PDF/DOCX จาก URL หรือไฟล์ในเครื่อง (ถ้าเปิดใช้ sandbox) |
| `cache_search` | ค้นหาข้อความในหน้าเว็บที่แคชไว้แล้ว (FTS5) |
| `compare` | ดึงหลาย URL แล้วเปรียบเทียบเนื้อหาต่อ URL |
| `extract_structured` | ดึงข้อมูลที่มีโครงสร้าง (JSON-LD, OpenGraph, microdata) จากหน้าเว็บ |
| `paper_graph` | ติดตามกราฟการอ้างอิงของเอกสารวิชาการ (อ้างอิง / ถูกอ้างอิง) |
| `engines` | แสดงรายการ search engine ทั้งหมดที่มีอยู่ |
| `download` | ดาวน์โหลดไฟล์จาก URL ไปยังโฟลเดอร์ดาวน์โหลด |

### 5.12 Formatting Layer (`src/formatting.rs`)

- แปลงผลลัพธ์เป็นรูปแบบ markdown (เริ่มต้น) หรือ JSON
- ตัดทอนเนื้อหาที่ยาวเกินไป (truncate) พร้อมบอกว่าถูกตัด
- ประมาณจำนวน token
- จัดรูปแบบผลค้นหา, ผลดึงหน้าเว็บ, ผลอ่านเอกสาร เป็นข้อความอ่านง่าย

### 5.13 Agent (ตัวเลือก — ผู้ช่วยตอบคำถาม)

- เปิดใช้เมื่อตั้งค่า `agent_backend` เป็น `api`, `claude-code`, หรือ `codex`
- อ่านหน้าเว็บที่ค้นหาได้ แล้วให้โมเดลภาษาสรุปคำตอบสั้นๆ
- ปิดโดย default (ไม่ต้องใช้ model อะไรเลยก็ได้)

### 5.14 Admin Page (ตัวเลือก)

- หน้าเว็บส่วนตัวสำหรับผู้ดูแลระบบ ตั้งค่าผ่าน browser
- ตั้ง proxy, API key, เปิดปิด engine, ดูสถานะ
- เฉพาะ loopback เท่านั้น (ไม่เปิดสู่สาธารณะโดยไม่มี proxy ตรงหน้า)

---

## 6. การไหลของข้อมูล (Data Flow)

### 6.1 การค้นหา (search)

```
User Query → Aggregator (Tokio async)
  → แยกเป็น engine หลายตัว (parallel fan-out ด้วย join_all)
  → แต่ละ engine เรียก build_url() → ดึงผ่าน reqwest → parse() → SearchResult[]
  → รวมผลด้วย RRF + ลบซ้ำ
  → กรองตาม category / domain / text / freshness
  → ตรวจจับ decoy + circuit breaker
  → ถ้าผลน้อยเกินไป → rescue ด้วย engine สำรอง
  → แคชผลลัพธ์ใน SQLite → คืนผลให้ LLM (markdown หรือ JSON)
```

### 6.2 การดึงหน้าเว็บ (fetch)

```
URL → SSRF Guard → ตรวจแคช SQLite → ถ้ามีและยังไม่หมดอายุ คืนจากแคช
  → ถ้าไม่มี → ดึงผ่าน reqwest (หรือเบราว์เซอร์ถ้าเป็น auto และสั้นผิดปกติ)
  → ตรวจสอบ content-type (HTML / PDF / รูปภาพ / อื่นๆ)
  → HTML → reader-mode extraction → แปลงเป็น Markdown
  → แคชเนื้อหาใน SQLite → คืนผล
```

---

## 7. โครงสร้างโฟลเดอร์ที่แนะนำ (Rust)

```
my-search-mcp/
├── Cargo.toml
├── Cargo.lock
├── README.md
├── LICENSE          (license ของคุณเอง)
├── .env.example
├── architecture.md   (ไฟล์นี้)
├── src/
│   ├── main.rs              # Entry point, เริ่ม MCP server ด้วย tokio::main
│   ├── server.rs            # MCP server + tool registration (modelcontextprotocol-sdk)
│   ├── config.rs            # การตั้งค่าทั้งหมด (serde + dotenvy + clap)
│   ├── keystore.rs          # เก็บ API key / secrets
│   ├── aggregator.rs        # รวมผลค้นหา, RRF, circuit breaker
│   ├── fetcher.rs           # ดึงหน้าเว็บ
│   ├── httpfetch.rs         # plumbing ของ HTTP (reqwest)
│   ├── documents.rs         # อ่าน PDF/DOCX
│   ├── browser.rs           # จัดการเบราว์เซอร์ (ตัวเลือก)
│   ├── cache.rs             # แคช SQLite (sqlx หรือ rusqlite)
│   ├── url_safety.rs        # SSRF guard
│   ├── sessions.rs          # HTTP session (reqwest::Client)
│   ├── ratelimit.rs         # rate limiter (tokio + token bucket)
│   ├── formatting.rs        # แปลงเป็น markdown/json
│   ├── categories.rs        # หมวดหมู่และตัวกรอง
│   ├── engines/
│   │   ├── mod.rs           # registry ของ engine ทั้งหมด
│   │   ├── base.rs          # trait Engine, SearchResult, SearchFilters
│   │   ├── duckduckgo.rs
│   │   ├── bing.rs
│   │   └── ... (engine แต่ละตัว)
│   ├── research.rs          # search + fetch รวมกัน
│   ├── compare.rs           # เปรียบเทียบหลาย URL
│   ├── paper_graph.rs       # กราฟอ้างอิงเอกสาร
│   ├── agent.rs             # ผู้ช่วยตอบคำถาม (ตัวเลือก)
│   ├── admin.rs             # หน้าตั้งค่า (ตัวเลือก)
│   ├── login.rs             # เข้าสู่ระบบ engine เสริม (ตัวเลือก)
│   ├── oauth.rs             # OAuth สำหรับ engine เสริม (ตัวเลือก)
│   ├── prewarm.rs           # โหลดล่วงหน้าเมื่อเซิร์ฟเวอร์เริ่มทำงาน
│   ├── health.rs            # สุขภาพของ engine
│   └── coherence.rs         # ตรวจจับ decoy
├── tests/
└── scripts/
```

---

## 8. คำแนะนำการ Optimize สำหรับ Rust

### 8.1 Async & Concurrency
- ใช้ `tokio::join!` สำหรับรอ future หลายตัวพร้อมกัน (เหมาะเมื่อจำนวน engine น้อยและคงที่)
- ใช้ `futures::future::join_all()` สำหรับรอ future จำนวนมากแบบ dynamic
- ใช้ `tokio::task::spawn_blocking()` สำหรับงาน CPU-bound เช่น HTML parsing, PDF parsing เพื่อไม่ให้บล็อก event loop
- จำกัดจำนวน concurrent fetch ด้วย `tokio::sync::Semaphore` (เช่น สูงสุด 8 URL พร้อมกัน) เพื่อกันการเปิด socket มากเกินไป

### 8.2 หน่วยความจำ (Memory)
- ใช้ `&str` แทน `String` เมื่อไม่ต้องเป็นเจ้าของข้อมูล (zero-copy)
- ใช้ `Cow<'static, str>` เมื่อบางครั้งต้องเป็นเจ้าของ บางครั้งอ้างอิง
- ใช้ `Box<dyn Engine>` หรือ `Arc<dyn Engine>` สำหรับเก็บ engine ใน registry แบบ dynamic dispatch
- หลีกเลี่ยงการ clone String ซ้ำๆ ใน loop aggregator ใช้ `&str` อ้างอิงแทน
- ใช้ `String::with_capacity()` เมื่อทราบขนาดโดยประมาณล่วงหน้า

### 8.3 การจัดการข้อผิดพลาด
- ใช้ `thiserror` สำหรับสร้าง custom error types ที่ชัดเจน
- ใช้ `anyhow` สำหรับ error handling แบบเร็วในโค้ดระดับสูง
- แยก error ที่คาดการณ์ได้ (เช่น `EngineKeyError`, `FetchError`, `UnsafeURLError`) ออกจาก error ที่ไม่คาดคิด (bug)
- engine ที่ล้มเหลวไม่ควรทำให้ aggregator crash ใช้ `Result` จัดการแยกต่างหาก

### 8.4 การจัดการเวลา (Timeout & Deadline)
- ใช้ `tokio::time::timeout()` สำหรับกำหนดเวลาสูงสุดของแต่ละ engine search
- ใช้ `tokio::time::sleep()` สำหรับ circuit breaker cooldown
- ใช้ `Instant` วัดเวลาที่ผ่านไปสำหรับ rate limiting

### 8.5 การคอมไพล์และขนาด Binary
- ใช้ `profile.release` ใน `Cargo.toml` พร้อม `lto = true` และ `codegen-units = 1` เพื่อลดขนาด binary และเพิ่มความเร็ว
- ปิด feature ที่ไม่ใช้ของ crates ขนาดใหญ่ เช่น `reqwest` ปิด `default-features = false` แล้วเปิดเฉพาะที่ต้องการ
- 特別 ถ้าไม่ต้องการ browser ให้ปิด feature ที่เกี่ยวข้องเพื่อลดขนาด binary ลงอย่างมาก

### 8.6 ตัวอย่าง Cargo.toml (release optimization)

```toml
[profile.release]
opt-level = 3
lto = true
codegen-units = 1
panic = "abort"  # หรือ "unwind" ถ้าต้องการ unwind
strip = true
```

---

## 9. คำแนะนำสำหรับการเขียนใหม่ (เพื่อไม่ละเมิดลิขสิทธิ์)

### สิ่งที่ทำได้ (อ้างอิงได้โดยไม่ละเมิดลิขสิทธิ์)
- แนวคิด (idea) และฟังก์ชันการทำงาน
- สถาปัตยกรรมระดับสูง (เช่น aggregator, circuit breaker, RRF ranking)
- รายการ search engine ที่จะรองรับ
- การใช้ RRF สำหรับการจัดอันดับผลรวม
- โครงสร้างข้อมูลทั่วไป (เช่น title, url, snippet, engine, rank)

### สิ่งที่ต้องห้าม (ห้ามคัดลอกจากต้นฉบับ)
- โค้ดต้นฉบับ (ไม่ copy-paste แม้แต่บรรทัดเดียว โดยเฉพาะจาก Python มา Rust)
- คำอธิบายและ docstring ต้นฉบับ
- ชื่อตัวแปรที่เฉพาะเจาะจงจากต้นฉบับ
- โครงสร้างข้อมูลภายในที่เป็นเอกลักษณ์ของต้นฉบับ

### ขั้นตอนปฏิบัติ
1. เขียนโค้ด Rust ใหม่ทั้งหมด โดยไม่อ้างอิงซอร์สโค้ดเดิม
2. ตั้งชื่อตัวแปร, ฟังก์ชัน, คลาส, trait ใหม่ตามสไตล์ Rust ของคุณเอง
3. ออกแบบโครงสร้างโฟลเดอร์ใหม่ (อาจคล้ายแต่ไม่ต้องเหมือนเป๊ะ)
4. เขียนคำอธิบายและ docstring ใหม่ด้วยภาษาและรูปแบบของคุณเอง
5. สร้างไฟล์ `LICENSE` ของคุณเอง (เช่น MIT, Apache 2.0, หรือ proprietary)
6. ระบุใน `README.md` ว่าเป็นงานของคุณเอง โดยไม่ต้องอ้างอิงโปรเจคเดิม

---

## 10. หมายเหตุ

เอกสารนี้จัดทำขึ้นเพื่อเป็นแนวทางในการออกแบบและพัฒนาระบบใหม่ด้วยภาษา Rust เท่านั้น ไม่ใช่เอกสารทางกฎหมาย หากคุณวางแผนจะเผยแพร่เชิงพาณิชย์หรือไม่แน่ใจว่าการเขียนใหม่ของคุณเข้าข่ายงานดัดแปลงหรือไม่ แนะนำให้ปรึกษาทนายความด้านทรัพย์สินทางปัญญา