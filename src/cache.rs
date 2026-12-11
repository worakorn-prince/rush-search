//! SQLite cache layer with FTS5 full-text search support.
//!
//! Provides persistent caching for fetched pages and search results.
//! Uses `rusqlite` with the `bundled` feature for SQLite + FTS5.
//! Implements TTL-based expiry and size-based LRU eviction.

use crate::config::AppConfig;
use crate::engines::base::SearchResult;
use crate::error::AppError;
use crate::fetcher::FetchedPage;
use crate::thai::{has_thai, loose_form, segment_for_index, word_tokens};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Current Thai segmentation algorithm version, stored in
/// `PRAGMA user_version`. Version 0 is every database created before this
/// marker existed (the old greedy segmenter); version 1 is the
/// dynamic-programming segmenter. `user_version` is used rather than a
/// meta table because this application is the sole writer of the database
/// file and needs exactly one integer marker, which SQLite stores in the
/// database header with no extra table to create or migrate.
const SEGMENT_VERSION: i64 = 1;

/// Cached page entry.
#[derive(Debug, Clone)]
pub struct CachedPage {
    pub url: String,
    pub content_hash: String,
    pub content: String,
    pub content_type: String,
    pub title: Option<String>,
    pub fetched_at: i64,
    pub expires_at: i64,
}

/// Cache entry for search results.
#[derive(Debug, Clone)]
pub struct CachedSearch {
    pub query_hash: String,
    pub results_json: String,
    pub fetched_at: i64,
    pub expires_at: i64,
}

/// SQLite cache with FTS5 support.
#[derive(Debug)]
pub struct Cache {
    conn: Arc<Mutex<Connection>>,
    readers: Vec<Arc<Mutex<Connection>>>,
    reader_cursor: AtomicUsize,
    config: AppConfig,
    /// Running total of `LENGTH(content)` over `pages`, maintained in memory
    /// so the write path never rescans the table (see `put_page` /
    /// `enforce_size_limit`). Seeded once in [`Cache::new`] after the
    /// startup cleanup/enforcement and resynced by a single SUM whenever
    /// enforcement actually has to evict.
    ///
    /// Limitation: the total is per-instance. Several `Cache` instances on
    /// the same database file inside one process can let it drift (each
    /// only sees its own writes); the server uses a single instance, and
    /// the next startup resyncs from the database anyway.
    total_content_bytes: AtomicI64,
    /// False only during `Cache::new`'s startup cleanup/enforcement, which
    /// run against the database before the tracked total is seeded.
    size_initialized: AtomicBool,
}

impl Cache {
    /// Create a new cache instance, initializing the database schema.
    pub fn new(config: &AppConfig) -> Result<Self, AppError> {
        let cache_dir = &config.cache.cache_dir;
        std::fs::create_dir_all(cache_dir)
            .map_err(|e| AppError::ConfigError(format!("failed to create cache directory: {e}")))?;

        let db_path = cache_dir.join("cache.db");
        let conn = Connection::open(&db_path)
            .map_err(|e| AppError::ConfigError(format!("failed to open cache database: {e}")))?;

        // Enable WAL mode for better concurrency. `PRAGMA journal_mode` returns the
        // resulting mode, so it must be read through `query_row` to actually execute.
        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(|e| AppError::ConfigError(format!("failed to enable WAL mode: {e}")))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(AppError::ConfigError(format!(
                "expected journal_mode 'wal', got '{journal_mode}'"
            )));
        }

        Self::configure_connection(&conn)?;

        // Create tables
        Self::init_schema(&conn)?;

        let reader_count = config.cache.read_connections.clamp(1, 16);
        let mut readers = Vec::with_capacity(reader_count);
        for _ in 0..reader_count {
            let reader = Connection::open(&db_path).map_err(|e| {
                AppError::ConfigError(format!("failed to open cache reader connection: {e}"))
            })?;
            Self::configure_connection(&reader)?;
            readers.push(Arc::new(Mutex::new(reader)));
        }

        let cache = Self {
            conn: Arc::new(Mutex::new(conn)),
            readers,
            reader_cursor: AtomicUsize::new(0),
            config: config.clone(),
            total_content_bytes: AtomicI64::new(0),
            size_initialized: AtomicBool::new(false),
        };

        // Run cleanup on startup (against the database; the tracked total
        // is not seeded yet).
        cache.cleanup_expired()?;
        cache.enforce_size_limit()?;

        // Seed the tracked content total once, after startup
        // cleanup/enforcement, with a single SUM.
        let total = {
            let conn = cache.lock_conn();
            Self::sum_content_bytes(&conn)?
        };
        cache.total_content_bytes.store(total, Ordering::SeqCst);
        cache.size_initialized.store(true, Ordering::SeqCst);

        Ok(cache)
    }

    fn configure_connection(conn: &Connection) -> Result<(), AppError> {
        conn.busy_timeout(Duration::from_millis(5000))
            .map_err(|e| AppError::ConfigError(format!("failed to set busy_timeout: {e}")))?;
        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(|e| AppError::ConfigError(format!("failed to enable WAL mode: {e}")))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(AppError::ConfigError(format!(
                "expected journal_mode 'wal', got '{journal_mode}'"
            )));
        }
        Ok(())
    }

    /// Acquire the connection lock, recovering from a poisoned mutex instead of
    /// panicking (a panic elsewhere must not make the cache unusable).
    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Total `LENGTH(content)` over `pages` from the database. Used to seed
    /// the tracked total at startup, to resync it inside
    /// `enforce_size_limit` when eviction is actually needed, and by
    /// `stats` — never per write.
    fn sum_content_bytes(conn: &Connection) -> Result<i64, AppError> {
        conn.query_row(
            "SELECT COALESCE(SUM(LENGTH(content)), 0) FROM pages",
            [],
            |row| row.get(0),
        )
        .map_err(|e| AppError::ConfigError(format!("get cache size failed: {e}")))
    }

    /// `LENGTH(content)` summed in Rust over the oldest `limit` pages (the
    /// next eviction batch), so eviction accounting needs no rescan.
    fn oldest_batch_bytes(conn: &Connection, limit: i64) -> Result<i64, AppError> {
        let mut stmt = conn
            .prepare("SELECT LENGTH(content) FROM pages ORDER BY fetched_at ASC LIMIT ?1")
            .map_err(|e| AppError::ConfigError(format!("prepare eviction batch failed: {e}")))?;
        let rows = stmt
            .query_map(params![limit], |row| row.get::<_, i64>(0))
            .map_err(|e| AppError::ConfigError(format!("eviction batch query failed: {e}")))?;
        let mut total = 0i64;
        for row in rows {
            total += row.map_err(|e| {
                AppError::ConfigError(format!("read eviction batch row failed: {e}"))
            })?;
        }
        Ok(total)
    }

    fn lock_reader(&self) -> std::sync::MutexGuard<'_, Connection> {
        if self.readers.is_empty() {
            return self.lock_conn();
        }
        let index = self.reader_cursor.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        self.readers[index]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Indexed forms of a page's text: the Thai-segmented content and title
    /// plus the tone-tolerant (loose) content form, all lowercased for the
    /// ASCII FTS tokenizer (which only folds ASCII case itself). The page's
    /// original `content`/`title` columns are never derived from these.
    fn fts_index_columns(content: &str, title: Option<&str>) -> (String, String, String) {
        let content_seg = segment_for_index(content).to_lowercase();
        let title_seg = segment_for_index(title.unwrap_or("")).to_lowercase();
        let loose = segment_for_index(&loose_form(content));
        (content_seg, title_seg, loose)
    }

    /// Add the segmented/loose columns to a pre-existing `pages` table that
    /// predates them. Existing rows and their original content are untouched.
    fn ensure_segment_columns(conn: &Connection) -> Result<(), AppError> {
        let mut stmt = conn
            .prepare("SELECT name FROM pragma_table_info('pages')")
            .map_err(|e| AppError::ConfigError(format!("failed to inspect pages columns: {e}")))?;
        let mut names: Vec<String> = Vec::new();
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| AppError::ConfigError(format!("failed to read pages columns: {e}")))?;
        for row in rows {
            names.push(row.map_err(|e| {
                AppError::ConfigError(format!("failed to read pages columns: {e}"))
            })?);
        }
        drop(stmt);

        for column in ["content_seg", "title_seg", "loose"] {
            if !names.iter().any(|name| name == column) {
                conn.execute(&format!("ALTER TABLE pages ADD COLUMN {column} TEXT"), [])
                    .map_err(|e| {
                        AppError::ConfigError(format!("failed to add {column} column: {e}"))
                    })?;
            }
        }
        Ok(())
    }

    /// Read the stored segmentation version (`PRAGMA user_version`, 0 for
    /// databases created before the marker existed).
    fn segment_version(conn: &Connection) -> Result<i64, AppError> {
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|e| AppError::ConfigError(format!("failed to read user_version: {e}")))
    }

    /// Store the segmentation version (`PRAGMA user_version`).
    fn set_segment_version(conn: &Connection, version: i64) -> Result<(), AppError> {
        conn.execute_batch(&format!("PRAGMA user_version = {version}"))
            .map_err(|e| AppError::ConfigError(format!("failed to set user_version: {e}")))
    }

    /// Fill the segmented/loose columns for rows written before they existed
    /// (or by direct SQL writes that bypassed `put_page`). When
    /// `reindex_all` is set (stored segment version older than
    /// [`SEGMENT_VERSION`]), every row is recomputed from its original
    /// `content`/`title` instead, replacing values produced by the old
    /// segmentation algorithm; the original columns are never touched.
    /// Runs before the FTS triggers are recreated, so these updates do not
    /// fire them; the rebuild heal step in `init_schema` re-indexes from
    /// the filled columns.
    fn backfill_segmented_columns(conn: &Connection, reindex_all: bool) -> Result<(), AppError> {
        let select_sql = if reindex_all {
            "SELECT rowid, content, title FROM pages"
        } else {
            "SELECT rowid, content, title FROM pages
             WHERE content_seg IS NULL OR title_seg IS NULL OR loose IS NULL"
        };
        let pending: Vec<(i64, String, Option<String>)> = {
            let mut stmt = conn.prepare(select_sql).map_err(|e| {
                AppError::ConfigError(format!("failed to prepare backfill query: {e}"))
            })?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .map_err(|e| AppError::ConfigError(format!("failed to run backfill query: {e}")))?;
            let mut collected = Vec::new();
            for row in rows {
                collected.push(row.map_err(|e| {
                    AppError::ConfigError(format!("failed to read backfill row: {e}"))
                })?);
            }
            collected
        };

        for (rowid, content, title) in pending {
            let (content_seg, title_seg, loose) =
                Self::fts_index_columns(&content, title.as_deref());
            conn.execute(
                "UPDATE pages SET content_seg = ?1, title_seg = ?2, loose = ?3
                 WHERE rowid = ?4",
                params![content_seg, title_seg, loose, rowid],
            )
            .map_err(|e| AppError::ConfigError(format!("failed to backfill page {rowid}: {e}")))?;
        }
        Ok(())
    }

    /// Initialize database schema.
    fn init_schema(conn: &Connection) -> Result<(), AppError> {
        // Segment version gate: databases predating the marker are version
        // 0 (old greedy segmenter) and must have every `content_seg` /
        // `title_seg` / `loose` value recomputed once, below, before the
        // triggers are recreated and the FTS index is rebuilt. Databases
        // already at [`SEGMENT_VERSION`] keep their stored values (only
        // NULL rows from direct SQL writes are still backfilled).
        let stored_segment_version = Self::segment_version(conn)?;
        let needs_reindex = stored_segment_version < SEGMENT_VERSION;

        // Pages table: stores fetched page content. The original content is
        // kept verbatim; `content_seg`/`title_seg` hold the Thai-segmented
        // text actually indexed by FTS and `loose` its tone-tolerant form.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS pages (
                url TEXT PRIMARY KEY,
                content_hash TEXT NOT NULL,
                content TEXT NOT NULL,
                content_type TEXT NOT NULL,
                title TEXT,
                fetched_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                content_seg TEXT,
                title_seg TEXT,
                loose TEXT
            )",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create pages table: {e}")))?;

        // Older databases lack the segmented/loose columns; add them in place
        // (existing rows keep their original content untouched).
        Self::ensure_segment_columns(conn)?;

        // FTS5 virtual table over the segmented columns of `pages`
        // (external content, so `rebuild` re-reads them). The ASCII tokenizer
        // keeps Thai combining marks attached to their tokens; the default
        // unicode61 tokenizer strips tone marks as diacritics, which would
        // make strict and loose matching indistinguishable.
        //
        // Migration: a legacy `pages_fts` (created without `content_seg`)
        // is dropped and recreated; the page rows themselves are kept and
        // backfilled below before the index is rebuilt.
        let fts_sql: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'pages_fts'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| AppError::ConfigError(format!("failed to inspect pages_fts: {e}")))?;
        let legacy_fts = fts_sql
            .as_deref()
            .is_some_and(|sql| !sql.contains("content_seg"));

        // Triggers are dropped unconditionally so the bodies below always
        // match the current FTS columns, then recreated after backfilling.
        for trigger in ["pages_ai", "pages_ad", "pages_au"] {
            conn.execute(&format!("DROP TRIGGER IF EXISTS {trigger}"), [])
                .map_err(|e| {
                    AppError::ConfigError(format!("failed to drop trigger {trigger}: {e}"))
                })?;
        }
        if legacy_fts {
            conn.execute("DROP TABLE IF EXISTS pages_fts", [])
                .map_err(|e| AppError::ConfigError(format!("failed to drop legacy FTS: {e}")))?;
        }

        conn.execute(
            "CREATE VIRTUAL TABLE IF NOT EXISTS pages_fts USING fts5(
                url UNINDEXED,
                content_seg,
                title_seg,
                loose,
                content = 'pages',
                content_rowid = 'rowid',
                tokenize = 'ascii'
            )",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create pages_fts table: {e}")))?;

        // Fill segmented/loose values for rows from older databases while no
        // triggers exist (every row when the segment version is older), then
        // recreate the sync triggers.
        Self::backfill_segmented_columns(conn, needs_reindex)?;

        // Triggers to keep FTS5 in sync with the segmented pages columns
        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS pages_ai AFTER INSERT ON pages BEGIN
                INSERT INTO pages_fts (rowid, url, content_seg, title_seg, loose)
                VALUES (new.rowid, new.url, new.content_seg, new.title_seg, new.loose);
            END",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create pages_ai trigger: {e}")))?;

        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS pages_ad AFTER DELETE ON pages BEGIN
                INSERT INTO pages_fts (pages_fts, rowid, url, content_seg, title_seg, loose)
                VALUES ('delete', old.rowid, old.url, old.content_seg, old.title_seg, old.loose);
            END",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create pages_ad trigger: {e}")))?;

        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS pages_au AFTER UPDATE ON pages BEGIN
                INSERT INTO pages_fts (pages_fts, rowid, url, content_seg, title_seg, loose)
                VALUES ('delete', old.rowid, old.url, old.content_seg, old.title_seg, old.loose);
                INSERT INTO pages_fts (rowid, url, content_seg, title_seg, loose)
                VALUES (new.rowid, new.url, new.content_seg, new.title_seg, new.loose);
            END",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create pages_au trigger: {e}")))?;

        // Search cache table: stores search results
        conn.execute(
            "CREATE TABLE IF NOT EXISTS search_cache (
                query_hash TEXT PRIMARY KEY,
                results_json TEXT NOT NULL,
                fetched_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create search_cache table: {e}")))?;

        // Indexes for performance
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_pages_expires_at ON pages (expires_at)",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create expires index: {e}")))?;

        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_pages_fetched_at ON pages (fetched_at)",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create fetched_at index: {e}")))?;

        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_search_cache_expires_at ON search_cache (expires_at)",
            [],
        )
        .map_err(|e| {
            AppError::ConfigError(format!("failed to create search_cache expires index: {e}"))
        })?;

        // Heal the FTS index: rebuild from the content table so rows written by
        // older versions (which used `INSERT OR REPLACE`, leaving orphan FTS
        // entries) are consistent again. `rebuild` is a no-op on an empty table.
        conn.execute("INSERT INTO pages_fts(pages_fts) VALUES('rebuild')", [])
            .map_err(|e| AppError::ConfigError(format!("failed to rebuild FTS index: {e}")))?;

        // Only now that the recompute (if any), trigger recreation and FTS
        // rebuild all succeeded is the database marked with the current
        // segment version; a failure above leaves the old version in place
        // so the next open retries the reindex. New databases (version 0,
        // no rows) are marked here as well. A newer stored version (opened
        // by an older binary) is left untouched.
        if stored_segment_version < SEGMENT_VERSION {
            Self::set_segment_version(conn, SEGMENT_VERSION)?;
        }

        Ok(())
    }

    /// Get current timestamp in seconds since epoch.
    fn now() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
    }

    /// Compute SHA-256 hash of content.
    fn hash_content(content: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        let result = hasher.finalize();
        Self::bytes_to_hex(&result)
    }

    /// Compute hash for a search query + filters.
    fn hash_query(query: &str, filters_hash: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(query.as_bytes());
        hasher.update(b"|");
        hasher.update(filters_hash.as_bytes());
        let result = hasher.finalize();
        Self::bytes_to_hex(&result)
    }

    /// Convert bytes to hex string.
    fn bytes_to_hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            s.push_str(&format!("{:02x}", b));
        }
        s
    }

    /// Get a page from cache if it exists and hasn't expired.
    pub fn get_page(&self, url: &str) -> Result<Option<CachedPage>, AppError> {
        let conn = self.lock_reader();
        let now = Self::now();

        let mut stmt = conn
            .prepare(
                "SELECT url, content_hash, content, content_type, title, fetched_at, expires_at
             FROM pages WHERE url = ?1 AND expires_at > ?2",
            )
            .map_err(|e| AppError::ConfigError(format!("prepare failed: {e}")))?;

        let page = stmt
            .query_row(params![url, now], |row| {
                Ok(CachedPage {
                    url: row.get(0)?,
                    content_hash: row.get(1)?,
                    content: row.get(2)?,
                    content_type: row.get(3)?,
                    title: row.get(4)?,
                    fetched_at: row.get(5)?,
                    expires_at: row.get(6)?,
                })
            })
            .optional()
            .map_err(|e| AppError::ConfigError(format!("query failed: {e}")))?;

        Ok(page)
    }

    /// Store a page in cache (upsert that preserves the rowid, so the FTS
    /// `pages_au` trigger keeps the index in sync).
    pub fn put_page(&self, page: &FetchedPage) -> Result<(), AppError> {
        let now = Self::now();
        let ttl = self.config.cache.cache_ttl_seconds as i64;
        let expires_at = now + ttl;
        let content_hash = Self::hash_content(&page.content);
        let (content_seg, title_seg, loose) =
            Self::fts_index_columns(&page.content, page.title.as_deref());

        {
            let conn = self.lock_conn();
            // Size of the row being replaced (0 for a fresh URL), so the
            // tracked total can be adjusted by the delta instead of
            // rescanning the whole table.
            let old_len: Option<i64> = conn
                .query_row(
                    "SELECT LENGTH(content) FROM pages WHERE url = ?1",
                    params![page.url],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| AppError::ConfigError(format!("lookup page size failed: {e}")))?;
            conn.execute(
                "INSERT INTO pages (url, content_hash, content, content_type, title, fetched_at, expires_at, content_seg, title_seg, loose)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(url) DO UPDATE SET
                     content_hash = excluded.content_hash,
                     content = excluded.content,
                     content_type = excluded.content_type,
                     title = excluded.title,
                     fetched_at = excluded.fetched_at,
                     expires_at = excluded.expires_at,
                     content_seg = excluded.content_seg,
                     title_seg = excluded.title_seg,
                     loose = excluded.loose",
                params![
                    page.url,
                    content_hash,
                    page.content,
                    page.content_type,
                    page.title,
                    now,
                    expires_at,
                    content_seg,
                    title_seg,
                    loose
                ],
            )
            .map_err(|e| AppError::ConfigError(format!("upsert page failed: {e}")))?;

            // Adjust the tracked total by the size delta (SQLite LENGTH of
            // text counts characters, hence `chars().count()` to match).
            if self.size_initialized.load(Ordering::SeqCst) {
                self.total_content_bytes.fetch_add(
                    page.content.chars().count() as i64 - old_len.unwrap_or(0),
                    Ordering::SeqCst,
                );
            }
        }

        // Enforce the size limit after the write, outside the connection lock
        // (`enforce_size_limit` acquires it itself).
        self.enforce_size_limit()?;

        Ok(())
    }

    /// Get cached search results.
    pub fn get_search(
        &self,
        query: &str,
        filters_hash: &str,
    ) -> Result<Option<Vec<SearchResult>>, AppError> {
        let conn = self.lock_reader();
        let now = Self::now();
        let query_hash = Self::hash_query(query, filters_hash);

        let mut stmt = conn
            .prepare(
                "SELECT results_json FROM search_cache WHERE query_hash = ?1 AND expires_at > ?2",
            )
            .map_err(|e| AppError::ConfigError(format!("prepare failed: {e}")))?;

        let results_json: Option<String> = stmt
            .query_row(params![query_hash, now], |row| row.get(0))
            .optional()
            .map_err(|e| AppError::ConfigError(format!("query failed: {e}")))?;

        if let Some(json) = results_json {
            let results: Vec<SearchResult> = serde_json::from_str(&json).map_err(|e| {
                AppError::ConfigError(format!("deserialize search cache failed: {e}"))
            })?;
            Ok(Some(results))
        } else {
            Ok(None)
        }
    }

    /// Store search results in cache.
    pub fn put_search(
        &self,
        query: &str,
        filters_hash: &str,
        results: &[SearchResult],
    ) -> Result<(), AppError> {
        let conn = self.lock_conn();
        let now = Self::now();
        let ttl = self.config.cache.cache_ttl_seconds as i64;
        let expires_at = now + ttl;
        let query_hash = Self::hash_query(query, filters_hash);

        let results_json = serde_json::to_string(results)
            .map_err(|e| AppError::ConfigError(format!("serialize search results failed: {e}")))?;

        conn.execute(
            "INSERT INTO search_cache (query_hash, results_json, fetched_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(query_hash) DO UPDATE SET
                 results_json = excluded.results_json,
                 fetched_at = excluded.fetched_at,
                 expires_at = excluded.expires_at",
            params![query_hash, results_json, now, expires_at],
        )
        .map_err(|e| AppError::ConfigError(format!("upsert search cache failed: {e}")))?;

        Ok(())
    }

    /// Build a safe FTS5 MATCH expression from free-form user text.
    ///
    /// Each whitespace chunk becomes one quoted phrase joined by spaces (AND
    /// semantics). A chunk containing Thai is first segmented with
    /// [`word_tokens`] and its words form an ordered phrase (`"ติดตัง โปรแกรม"`
    /// style); a plain chunk keeps the original sanitize behaviour (drop
    /// FTS5 operator characters, lowercase) and is quoted as-is. When
    /// `loose` is set, Thai chunks are tone-stripped with [`loose_form`]
    /// *before* segmentation, mirroring how the loose index column is built,
    /// so a wrong tone mark cannot change the token boundaries. Returns an
    /// empty string when no usable token remains.
    fn build_fts_match(text: &str, loose: bool) -> String {
        let mut phrases: Vec<String> = Vec::new();
        for chunk in text.split_whitespace() {
            if has_thai(chunk) {
                let source = if loose {
                    loose_form(chunk)
                } else {
                    chunk.to_string()
                };
                let tokens: Vec<String> = word_tokens(&source)
                    .into_iter()
                    .map(|token| {
                        token
                            .chars()
                            .filter(|c| !matches!(c, '"' | '(' | ')' | '*' | ':' | '^'))
                            .collect::<String>()
                    })
                    .filter(|token| !token.is_empty())
                    .collect();
                if tokens.is_empty() {
                    continue;
                }
                phrases.push(format!("\"{}\"", tokens.join(" ")));
            } else {
                let cleaned: String = chunk
                    .to_lowercase()
                    .chars()
                    .filter(|c| !matches!(c, '"' | '(' | ')' | '*' | ':' | '^'))
                    .collect();
                if cleaned.is_empty() {
                    continue;
                }
                phrases.push(format!("\"{cleaned}\""));
            }
        }
        phrases.join(" ")
    }

    /// Strict (as-typed) MATCH expression for `text`.
    fn sanitize_fts_query(text: &str) -> String {
        Self::build_fts_match(text, false)
    }

    /// Run one FTS5 MATCH query against an indexed column and return the
    /// matching unexpired pages (original stored content). `column` is an
    /// internal constant only — `"content_seg"` for strict matching or
    /// `"loose"` for the tone-tolerant rescue — never user input.
    fn run_fts_query(
        conn: &Connection,
        column: &str,
        match_expr: &str,
        now: i64,
        limit: usize,
    ) -> Result<Vec<CachedPage>, AppError> {
        if !matches!(column, "content_seg" | "loose") {
            return Err(AppError::ConfigError(format!(
                "unknown FTS column: {column}"
            )));
        }
        let sql = format!(
            "SELECT p.url, p.content_hash, p.content, p.content_type, p.title, p.fetched_at, p.expires_at
             FROM pages p
             JOIN pages_fts f ON p.rowid = f.rowid
             WHERE f.{column} MATCH ?1 AND p.expires_at > ?2
             ORDER BY rank
             LIMIT ?3"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| AppError::ConfigError(format!("prepare failed: {e}")))?;

        let rows = stmt
            .query_map(params![match_expr, now, limit as i64], |row| {
                Ok(CachedPage {
                    url: row.get(0)?,
                    content_hash: row.get(1)?,
                    content: row.get(2)?,
                    content_type: row.get(3)?,
                    title: row.get(4)?,
                    fetched_at: row.get(5)?,
                    expires_at: row.get(6)?,
                })
            })
            .map_err(|e| AppError::ConfigError(format!("query failed: {e}")))?;

        let mut results = Vec::new();
        for row in rows {
            results.push(row.map_err(|e| AppError::ConfigError(format!("row error: {e}")))?);
        }
        Ok(results)
    }

    /// Search cached pages using FTS5.
    ///
    /// Thai query chunks are segmented into ordered FTS5 phrases matched
    /// against the segmented index; English chunks keep the original
    /// sanitize-and-quote behaviour. When the strict search finds nothing
    /// for a Thai query, one tone-tolerant rescue search runs against the
    /// loose index column (query tone-stripped before segmentation, mirroring
    /// the indexed loose form). Returned pages always carry the original
    /// stored content, never the indexed segmented text.
    pub fn search_pages_fts(&self, text: &str, limit: usize) -> Result<Vec<CachedPage>, AppError> {
        let match_expr = Self::sanitize_fts_query(text);
        if match_expr.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.lock_reader();
        let now = Self::now();

        let results = Self::run_fts_query(&conn, "content_seg", &match_expr, now, limit)?;
        if !results.is_empty() || !has_thai(text) {
            return Ok(results);
        }

        let loose_expr = Self::build_fts_match(text, true);
        if loose_expr.is_empty() {
            return Ok(results);
        }
        Self::run_fts_query(&conn, "loose", &loose_expr, now, limit)
    }

    /// Remove expired entries from both tables.
    pub fn cleanup_expired(&self) -> Result<usize, AppError> {
        let conn = self.lock_conn();
        let now = Self::now();

        // Size of the pages about to expire, so the tracked total can be
        // adjusted by exactly what the delete removes.
        let expired_bytes: i64 = {
            let mut stmt = conn
                .prepare("SELECT LENGTH(content) FROM pages WHERE expires_at <= ?1")
                .map_err(|e| {
                    AppError::ConfigError(format!("prepare expired size query failed: {e}"))
                })?;
            let rows = stmt
                .query_map(params![now], |row| row.get::<_, i64>(0))
                .map_err(|e| AppError::ConfigError(format!("expired size query failed: {e}")))?;
            let mut total = 0i64;
            for row in rows {
                total += row.map_err(|e| {
                    AppError::ConfigError(format!("read expired size row failed: {e}"))
                })?;
            }
            total
        };

        let deleted_pages = conn
            .execute("DELETE FROM pages WHERE expires_at <= ?1", params![now])
            .map_err(|e| AppError::ConfigError(format!("delete expired pages failed: {e}")))?;

        let deleted_search = conn
            .execute(
                "DELETE FROM search_cache WHERE expires_at <= ?1",
                params![now],
            )
            .map_err(|e| {
                AppError::ConfigError(format!("delete expired search cache failed: {e}"))
            })?;

        if self.size_initialized.load(Ordering::SeqCst) {
            self.total_content_bytes
                .fetch_add(-expired_bytes, Ordering::SeqCst);
        }

        Ok(deleted_pages + deleted_search)
    }

    /// Enforce cache size limit by evicting oldest entries (LRU by fetched_at).
    ///
    /// The tracked in-memory total decides whether anything must happen:
    /// at or under the cap this returns without touching the database. Only
    /// when the tracked total is over the cap (or at startup, before the
    /// total is seeded) does it resync from the database with one SUM,
    /// evict oldest-first in batches while subtracting each batch's size
    /// from the resynced figure, and finally store the remaining total so
    /// it matches the database again.
    pub fn enforce_size_limit(&self) -> Result<usize, AppError> {
        let max_size_bytes = (self.config.cache.cache_max_size_mb * 1024 * 1024) as i64;
        let initialized = self.size_initialized.load(Ordering::SeqCst);

        if initialized && self.total_content_bytes.load(Ordering::SeqCst) <= max_size_bytes {
            return Ok(0);
        }

        let conn = self.lock_conn();

        // Resync once from the database before evicting.
        let mut remaining = Self::sum_content_bytes(&conn)?;
        if initialized {
            self.total_content_bytes.store(remaining, Ordering::SeqCst);
        }
        if remaining <= max_size_bytes {
            return Ok(0);
        }

        // Delete oldest entries in batches until under limit, tracking the
        // remaining size from each batch's own lengths (no per-batch rescan).
        let mut deleted = 0;
        while remaining > max_size_bytes {
            let batch_bytes = Self::oldest_batch_bytes(&conn, 100)?;
            let deleted_count = conn
                .execute(
                    "DELETE FROM pages WHERE rowid IN (
                        SELECT rowid FROM pages ORDER BY fetched_at ASC LIMIT 100
                    )",
                    [],
                )
                .map_err(|e| AppError::ConfigError(format!("evict pages failed: {e}")))?;

            if deleted_count == 0 {
                break;
            }

            deleted += deleted_count;
            remaining = (remaining - batch_bytes).max(0);
        }

        if initialized {
            self.total_content_bytes.store(remaining, Ordering::SeqCst);
        }

        Ok(deleted)
    }

    /// Get cache statistics.
    pub fn stats(&self) -> Result<CacheStats, AppError> {
        let conn = self.lock_reader();

        let page_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM pages", [], |row| row.get(0))
            .map_err(|e| AppError::ConfigError(format!("count pages failed: {e}")))?;

        let search_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM search_cache", [], |row| row.get(0))
            .map_err(|e| AppError::ConfigError(format!("count search cache failed: {e}")))?;

        let total_size: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(content)), 0) FROM pages",
                [],
                |row| row.get(0),
            )
            .map_err(|e| AppError::ConfigError(format!("get cache size failed: {e}")))?;

        Ok(CacheStats {
            page_count: page_count as usize,
            search_count: search_count as usize,
            total_size_bytes: total_size as u64,
        })
    }

    /// Async wrapper around [`Cache::get_page`].
    pub async fn get_page_async(
        self: &Arc<Self>,
        url: &str,
    ) -> Result<Option<CachedPage>, AppError> {
        let cache = Arc::clone(self);
        let url = url.to_string();
        tokio::task::spawn_blocking(move || cache.get_page(&url))
            .await
            .map_err(|e| AppError::ConfigError(format!("cache task failed: {e}")))?
    }

    /// Async wrapper around [`Cache::put_page`].
    pub async fn put_page_async(self: &Arc<Self>, page: &FetchedPage) -> Result<(), AppError> {
        let cache = Arc::clone(self);
        let page = page.clone();
        tokio::task::spawn_blocking(move || cache.put_page(&page))
            .await
            .map_err(|e| AppError::ConfigError(format!("cache task failed: {e}")))?
    }

    /// Async wrapper around [`Cache::get_search`].
    pub async fn get_search_async(
        self: &Arc<Self>,
        query: &str,
        filters_hash: &str,
    ) -> Result<Option<Vec<SearchResult>>, AppError> {
        let cache = Arc::clone(self);
        let query = query.to_string();
        let filters_hash = filters_hash.to_string();
        tokio::task::spawn_blocking(move || cache.get_search(&query, &filters_hash))
            .await
            .map_err(|e| AppError::ConfigError(format!("cache task failed: {e}")))?
    }

    /// Async wrapper around [`Cache::put_search`].
    pub async fn put_search_async(
        self: &Arc<Self>,
        query: &str,
        filters_hash: &str,
        results: &[SearchResult],
    ) -> Result<(), AppError> {
        let cache = Arc::clone(self);
        let query = query.to_string();
        let filters_hash = filters_hash.to_string();
        let results = results.to_vec();
        tokio::task::spawn_blocking(move || cache.put_search(&query, &filters_hash, &results))
            .await
            .map_err(|e| AppError::ConfigError(format!("cache task failed: {e}")))?
    }

    /// Async wrapper around [`Cache::search_pages_fts`].
    pub async fn search_pages_fts_async(
        self: &Arc<Self>,
        text: &str,
        limit: usize,
    ) -> Result<Vec<CachedPage>, AppError> {
        let cache = Arc::clone(self);
        let text = text.to_string();
        tokio::task::spawn_blocking(move || cache.search_pages_fts(&text, limit))
            .await
            .map_err(|e| AppError::ConfigError(format!("cache task failed: {e}")))?
    }

    /// Async wrapper around [`Cache::stats`].
    pub async fn stats_async(self: &Arc<Self>) -> Result<CacheStats, AppError> {
        let cache = Arc::clone(self);
        tokio::task::spawn_blocking(move || cache.stats())
            .await
            .map_err(|e| AppError::ConfigError(format!("cache task failed: {e}")))?
    }
}

/// Cache statistics.
#[derive(Debug, Clone)]
pub struct CacheStats {
    pub page_count: usize,
    pub search_count: usize,
    pub total_size_bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::categories::SearchCategory;
    use crate::config::AppConfig;
    use crate::engines::base::SearchResult;
    use tempfile::TempDir;

    fn test_config() -> (AppConfig, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let mut config = AppConfig::default();
        config.cache.cache_dir = temp_dir.path().to_path_buf();
        config.cache.cache_ttl_seconds = 3600;
        config.cache.cache_max_size_mb = 10; // 10 MB for tests
        (config, temp_dir)
    }

    fn make_fetched_page(url: &str, content: &str) -> FetchedPage {
        FetchedPage {
            url: url.to_string(),
            content: content.to_string(),
            content_type: "text/html".to_string(),
            title: Some("Test Page".to_string()),
            metadata: std::collections::HashMap::new(),
            hash: String::new(),
        }
    }

    fn make_search_result(title: &str, url: &str) -> SearchResult {
        SearchResult {
            title: title.to_string(),
            url: url.to_string(),
            snippet: format!("Snippet for {}", title),
            engine: "test".to_string(),
            rank: 1,
            category: Some(SearchCategory::Web),
            published: None,
        }
    }

    #[test]
    fn test_cache_put_get_page() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let page = make_fetched_page("https://example.com/page1", "Page content here");
        cache.put_page(&page).unwrap();

        let cached = cache.get_page("https://example.com/page1").unwrap();
        assert!(cached.is_some());
        let cached = cached.unwrap();
        assert_eq!(cached.url, "https://example.com/page1");
        assert_eq!(cached.content, "Page content here");
        assert_eq!(cached.title, Some("Test Page".to_string()));
    }

    #[test]
    fn test_cache_readers_parallel_reads_wal_and_reopen() {
        let (mut config, _temp) = test_config();
        config.cache.read_connections = 4;
        let cache = Arc::new(Cache::new(&config).unwrap());
        assert_eq!(
            cache.readers.len(),
            4,
            "four reader connections should be opened"
        );

        for reader in &cache.readers {
            let conn = reader.lock().unwrap();
            let mode: String = conn
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))
                .unwrap();
            assert_eq!(mode.to_lowercase(), "wal", "reader must be in WAL mode");
            let busy_timeout: i64 = conn
                .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
                .unwrap();
            assert_eq!(busy_timeout, 5000, "reader busy_timeout");
        }

        cache
            .put_page(&make_fetched_page(
                "https://example.com/parallel",
                "parallel reader content zebra",
            ))
            .unwrap();
        let stored_search = vec![make_search_result(
            "Parallel",
            "https://example.com/parallel",
        )];
        cache
            .put_search("parallel query", "fh", &stored_search)
            .unwrap();

        let mut handles = Vec::new();
        for _ in 0..8 {
            let cache = Arc::clone(&cache);
            handles.push(std::thread::spawn(move || {
                let page = cache
                    .get_page("https://example.com/parallel")
                    .unwrap()
                    .expect("page must be visible to every reader");
                assert_eq!(page.content, "parallel reader content zebra");

                let found = cache
                    .get_search("parallel query", "fh")
                    .unwrap()
                    .expect("search cache must be visible to every reader");
                assert_eq!(found.len(), 1);
                assert_eq!(found[0].url, "https://example.com/parallel");

                let hits = cache.search_pages_fts("zebra", 10).unwrap();
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].url, "https://example.com/parallel");

                let stats = cache.stats().unwrap();
                assert_eq!(stats.page_count, 1);
                assert_eq!(stats.search_count, 1);
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert!(
            cache
                .reader_cursor
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0,
            "readers should be selected round-robin"
        );

        // Writer path still works after readers exist: new writes are
        // visible to readers, and cleanup (a delete) still removes rows.
        cache
            .put_page(&make_fetched_page(
                "https://example.com/parallel-2",
                "second parallel page",
            ))
            .unwrap();
        assert!(
            cache
                .get_page("https://example.com/parallel-2")
                .unwrap()
                .is_some()
        );
        {
            let conn = cache.lock_conn();
            conn.execute(
                "UPDATE pages SET expires_at = 0 WHERE url = ?1",
                rusqlite::params!["https://example.com/parallel-2"],
            )
            .unwrap();
        }
        let deleted = cache.cleanup_expired().unwrap();
        assert!(deleted >= 1, "cleanup should delete the expired page");
        assert!(
            cache
                .get_page("https://example.com/parallel-2")
                .unwrap()
                .is_none()
        );

        // Reopening the same database (existing schema) preserves data.
        drop(cache);
        let reopened = Cache::new(&config).unwrap();
        let page = reopened
            .get_page("https://example.com/parallel")
            .unwrap()
            .expect("data must survive reopening the same DB");
        assert_eq!(page.content, "parallel reader content zebra");
        let stats = reopened.stats().unwrap();
        assert_eq!(stats.page_count, 1);
        assert_eq!(stats.search_count, 1);
    }

    #[test]
    fn test_cache_get_nonexistent() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let cached = cache.get_page("https://example.com/nonexistent").unwrap();
        assert!(cached.is_none());
    }

    #[test]
    fn test_cache_ttl_expiry() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let page = make_fetched_page("https://example.com/ttl", "TTL content");
        cache.put_page(&page).unwrap();

        // Manually expire by updating expires_at
        {
            let conn = cache.lock_conn();
            conn.execute(
                "UPDATE pages SET expires_at = ?1 WHERE url = ?2",
                params![0, "https://example.com/ttl"],
            )
            .unwrap();
        }

        let cached = cache.get_page("https://example.com/ttl").unwrap();
        assert!(cached.is_none());
    }

    #[test]
    fn test_cache_put_get_search() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let results = vec![
            make_search_result("Result 1", "https://example.com/1"),
            make_search_result("Result 2", "https://example.com/2"),
        ];

        cache
            .put_search("test query", "filters_hash", &results)
            .unwrap();

        let cached = cache.get_search("test query", "filters_hash").unwrap();
        assert!(cached.is_some());
        let cached = cached.unwrap();
        assert_eq!(cached.len(), 2);
        assert_eq!(cached[0].title, "Result 1");
        assert_eq!(cached[1].title, "Result 2");
    }

    #[test]
    fn test_cache_search_different_filters() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let results = vec![make_search_result("Result", "https://example.com")];
        cache.put_search("query", "filter_a", &results).unwrap();

        // Different filters hash should not return the cached result
        let cached = cache.get_search("query", "filter_b").unwrap();
        assert!(cached.is_none());
    }

    #[test]
    fn test_cache_fts_search() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        cache
            .put_page(&make_fetched_page(
                "https://example.com/1",
                "Rust programming language",
            ))
            .unwrap();
        cache
            .put_page(&make_fetched_page(
                "https://example.com/2",
                "Python programming language",
            ))
            .unwrap();
        cache
            .put_page(&make_fetched_page(
                "https://example.com/3",
                "JavaScript web development",
            ))
            .unwrap();

        let results = cache.search_pages_fts("programming", 10).unwrap();
        assert_eq!(results.len(), 2);
        assert!(results.iter().any(|r| r.url.contains("/1")));
        assert!(results.iter().any(|r| r.url.contains("/2")));

        let results = cache.search_pages_fts("Rust", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://example.com/1");
    }

    #[test]
    fn test_cache_fts_thai_unspaced_page_found_by_segmented_query() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let content = "ติดตั้งโปรแกรมภาษาไทยสมัยใหม่";
        cache
            .put_page(&make_fetched_page("https://example.com/thai", content))
            .unwrap();

        // The indexed column holds the segmented text, the stored page keeps
        // the original unspaced content.
        {
            let conn = cache.lock_conn();
            let stored_seg: String = conn
                .query_row(
                    "SELECT content_seg FROM pages WHERE url = ?1",
                    params!["https://example.com/thai"],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                stored_seg.contains("ติดตั้ง โปรแกรม"),
                "content_seg: {stored_seg:?}"
            );
        }
        assert_eq!(
            cache
                .get_page("https://example.com/thai")
                .unwrap()
                .unwrap()
                .content,
            content
        );

        // Unspaced query chunk is segmented into an ordered phrase.
        let results = cache.search_pages_fts("ติดตั้งโปรแกรม", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://example.com/thai");
        assert_eq!(results[0].content, content);

        // Spaced word query and a single segmented word also match.
        let results = cache.search_pages_fts("ติดตั้ง โปรแกรม", 10).unwrap();
        assert_eq!(results.len(), 1);
        let results = cache.search_pages_fts("โปรแกรม", 10).unwrap();
        assert_eq!(results.len(), 1);

        // English content still searches exactly as before.
        cache
            .put_page(&make_fetched_page(
                "https://example.com/eng",
                "rust programming language",
            ))
            .unwrap();
        let results = cache.search_pages_fts("programming", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://example.com/eng");
    }

    #[test]
    fn test_cache_fts_loose_tone_rescue_finds_wrong_tone_query() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let content = "ติดตั้งโปรแกรม";
        cache
            .put_page(&make_fetched_page("https://example.com/tone", content))
            .unwrap();

        // Strict index: the tone-less form must not match.
        {
            let conn = cache.lock_conn();
            let strict: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM pages_fts WHERE content_seg MATCH '\"ติดตัง\"'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(strict, 0, "strict column must not match wrong tone");
            let loose: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM pages_fts WHERE loose MATCH '\"ติดตัง\"'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(loose, 1, "loose column must match the tone-less form");
        }

        // Correct tone matches strictly.
        let results = cache.search_pages_fts("ติดตั้งโปรแกรม", 10).unwrap();
        assert_eq!(results.len(), 1);

        // Wrong tone (่ instead of ้ plus an extra tone mark) misses strictly
        // but the loose rescue finds the page with its original content.
        let results = cache.search_pages_fts("ติ่ดตั้งโปรแกรม", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].content, content);

        // A completely tone-less query rescues the same way.
        let results = cache.search_pages_fts("ติดตัง", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].content, content);
    }

    #[test]
    fn test_cache_fts_thai_replace_drops_stale_entries() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();
        let url = "https://example.com/replaced-thai";

        cache
            .put_page(&make_fetched_page(url, "ติดตั้งโปรแกรม"))
            .unwrap();
        assert_eq!(cache.search_pages_fts("ติดตั้ง", 10).unwrap().len(), 1);

        cache
            .put_page(&make_fetched_page(url, "replacement english content"))
            .unwrap();
        assert!(
            cache.search_pages_fts("ติดตั้ง", 10).unwrap().is_empty(),
            "stale strict Thai entry must be gone"
        );
        assert!(
            cache.search_pages_fts("ติดตัง", 10).unwrap().is_empty(),
            "stale loose Thai entry must be gone"
        );

        let results = cache.search_pages_fts("replacement", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].content, "replacement english content");
    }

    #[test]
    fn test_cache_migrates_legacy_fts_schema_without_losing_pages() {
        let (config, _temp) = test_config();
        let db_path = config.cache.cache_dir.join("cache.db");
        let far_future = 4_102_444_800_i64; // 2100-01-01

        // Build a legacy database exactly like older versions did: raw
        // content/title columns, default tokenizer, no segmented columns.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE pages (
                    url TEXT PRIMARY KEY,
                    content_hash TEXT NOT NULL,
                    content TEXT NOT NULL,
                    content_type TEXT NOT NULL,
                    title TEXT,
                    fetched_at INTEGER NOT NULL,
                    expires_at INTEGER NOT NULL
                );
                CREATE VIRTUAL TABLE pages_fts USING fts5(
                    url UNINDEXED,
                    content,
                    title,
                    content = 'pages',
                    content_rowid = 'rowid'
                );
                CREATE TRIGGER pages_ai AFTER INSERT ON pages BEGIN
                    INSERT INTO pages_fts (rowid, url, content, title)
                    VALUES (new.rowid, new.url, new.content, new.title);
                END;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO pages (url, content_hash, content, content_type, title, fetched_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    "https://example.com/legacy-thai",
                    "hash-thai",
                    "ติดตั้งโปรแกรมภาษาไทย",
                    "text/html",
                    "หน้าไทย",
                    1,
                    far_future
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO pages (url, content_hash, content, content_type, title, fetched_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    "https://example.com/legacy-eng",
                    "hash-eng",
                    "legacy english content",
                    "text/html",
                    "Legacy",
                    1,
                    far_future
                ],
            )
            .unwrap();
        }

        // First open migrates the schema in place.
        {
            let cache = Cache::new(&config).unwrap();

            let thai = cache.search_pages_fts("ติดตั้งโปรแกรม", 10).unwrap();
            assert_eq!(thai.len(), 1);
            assert_eq!(thai[0].content, "ติดตั้งโปรแกรมภาษาไทย");

            let english = cache.search_pages_fts("legacy", 10).unwrap();
            assert_eq!(english.len(), 1);
            assert_eq!(english[0].content, "legacy english content");

            let page = cache
                .get_page("https://example.com/legacy-thai")
                .unwrap()
                .unwrap();
            assert_eq!(page.content, "ติดตั้งโปรแกรมภาษาไทย");
            assert_eq!(page.title.as_deref(), Some("หน้าไทย"));

            let conn = cache.lock_conn();
            let fts_sql: String = conn
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'pages_fts'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                fts_sql.contains("content_seg"),
                "migrated FTS sql: {fts_sql}"
            );
            assert!(fts_sql.contains("ascii"), "migrated FTS sql: {fts_sql}");
        }

        // Migration is idempotent: reopening keeps both pages searchable.
        {
            let cache = Cache::new(&config).unwrap();
            assert_eq!(cache.search_pages_fts("ติดตั้งโปรแกรม", 10).unwrap().len(), 1);
            assert_eq!(cache.search_pages_fts("legacy", 10).unwrap().len(), 1);
            let stats = cache.stats().unwrap();
            assert_eq!(stats.page_count, 2);
        }
    }

    #[test]
    fn test_cache_reindexes_stale_segments_on_old_segment_version() {
        let (config, _temp) = test_config();
        let db_path = config.cache.cache_dir.join("cache.db");
        let url = "https://example.com/stale-thai";
        let content = "เศรษฐกิจดิจิทัลขยายตัว";
        let title = "ข่าวเศรษฐกิจดิจิทัล";

        // Create a current-version database with one Thai page, then
        // simulate a pre-versioning database: segment version 0 and the
        // stale values the old greedy segmenter produced for this text.
        {
            let cache = Cache::new(&config).unwrap();
            cache
                .put_page(&FetchedPage {
                    url: url.to_string(),
                    content: content.to_string(),
                    content_type: "text/html".to_string(),
                    title: Some(title.to_string()),
                    metadata: std::collections::HashMap::new(),
                    hash: String::new(),
                })
                .unwrap();
        }
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch("PRAGMA user_version = 0").unwrap();
            conn.execute(
                "UPDATE pages SET content_seg = ?1, title_seg = ?2, loose = ?3 WHERE url = ?4",
                params!["เ ศ ร ษ ฐ กิ จ ดิ จิ ทั ล", "สเตล", "สเตล", url],
            )
            .unwrap();
        }

        // Reopening with an old segment version recomputes every segmented
        // column from the untouched originals, before triggers/rebuild.
        {
            let cache = Cache::new(&config).unwrap();

            let page = cache.get_page(url).unwrap().expect("page must survive");
            assert_eq!(page.content, content, "original content must be untouched");
            assert_eq!(page.title.as_deref(), Some(title));

            let conn = cache.lock_conn();
            let (content_seg, title_seg, loose): (String, String, String) = conn
                .query_row(
                    "SELECT content_seg, title_seg, loose FROM pages WHERE url = ?1",
                    params![url],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(
                content_seg,
                crate::thai::segment_for_index(content).to_lowercase(),
                "content_seg must be recomputed with the new segmenter"
            );
            assert!(
                content_seg.contains("เศรษฐกิจ ดิจิทัล"),
                "content_seg: {content_seg:?}"
            );
            assert_eq!(
                title_seg,
                crate::thai::segment_for_index(title).to_lowercase()
            );
            assert_eq!(
                loose,
                crate::thai::segment_for_index(&crate::thai::loose_form(content))
            );
            let version: i64 = conn
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(version, SEGMENT_VERSION);
            drop(conn);

            let hits = cache.search_pages_fts("เศรษฐกิจดิจิทัล", 10).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].content, content);
            assert_eq!(cache.search_pages_fts("ดิจิทัล", 10).unwrap().len(), 1);
        }

        // A database already at the current version is not recomputed on
        // the next open: a marker appended to the stored (correct) segment
        // value survives, and the page stays searchable.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "UPDATE pages SET content_seg = content_seg || ' sentinelmarker' WHERE url = ?1",
                params![url],
            )
            .unwrap();
        }
        {
            let cache = Cache::new(&config).unwrap();
            let conn = cache.lock_conn();
            let content_seg: String = conn
                .query_row(
                    "SELECT content_seg FROM pages WHERE url = ?1",
                    params![url],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                content_seg.contains("sentinelmarker"),
                "current-version rows must not be recomputed: {content_seg:?}"
            );
            assert!(content_seg.contains("เศรษฐกิจ ดิจิทัล"));
            let version: i64 = conn
                .query_row("PRAGMA user_version", [], |row| row.get(0))
                .unwrap();
            assert_eq!(version, SEGMENT_VERSION);
            drop(conn);
            assert_eq!(cache.search_pages_fts("เศรษฐกิจดิจิทัล", 10).unwrap().len(), 1);
        }
    }

    #[test]
    fn test_cache_cleanup_expired() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        cache
            .put_page(&make_fetched_page("https://example.com/1", "Content 1"))
            .unwrap();
        cache
            .put_page(&make_fetched_page("https://example.com/2", "Content 2"))
            .unwrap();

        // Expire one entry
        {
            let conn = cache.lock_conn();
            conn.execute(
                "UPDATE pages SET expires_at = ?1 WHERE url = ?2",
                params![0, "https://example.com/1"],
            )
            .unwrap();
        }

        let deleted = cache.cleanup_expired().unwrap();
        assert_eq!(deleted, 1);

        let cached = cache.get_page("https://example.com/1").unwrap();
        assert!(cached.is_none());

        let cached = cache.get_page("https://example.com/2").unwrap();
        assert!(cached.is_some());
    }

    #[test]
    fn test_cache_size_limit_eviction() {
        let (mut config, _temp) = test_config();
        config.cache.cache_max_size_mb = 1; // 1 MB limit
        let cache = Cache::new(&config).unwrap();

        // Insert pages that exceed 1 MB total; `put_page` enforces the limit itself
        let large_content = "x".repeat(500_000); // ~500 KB each
        for i in 0..5 {
            cache
                .put_page(&make_fetched_page(
                    &format!("https://example.com/{}", i),
                    &large_content,
                ))
                .unwrap();
        }

        // Check stats
        let stats = cache.stats().unwrap();
        assert!(stats.total_size_bytes <= 1024 * 1024);
        assert!(stats.page_count < 5);
    }

    #[test]
    fn test_put_page_replace_keeps_rowid_and_fts_consistent() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();
        let url = "https://example.com/replaced";

        cache
            .put_page(&make_fetched_page(url, "alpha bravo zebra"))
            .unwrap();
        let rowid_before: i64 = cache
            .lock_conn()
            .query_row(
                "SELECT rowid FROM pages WHERE url = ?1",
                params![url],
                |r| r.get(0),
            )
            .unwrap();

        cache
            .put_page(&make_fetched_page(url, "charlie delta yak"))
            .unwrap();
        let rowid_after: i64 = cache
            .lock_conn()
            .query_row(
                "SELECT rowid FROM pages WHERE url = ?1",
                params![url],
                |r| r.get(0),
            )
            .unwrap();

        assert_eq!(rowid_before, rowid_after, "upsert must preserve rowid");

        let stale = cache.search_pages_fts("zebra", 10).unwrap();
        assert!(
            stale.iter().all(|p| p.url != url),
            "stale FTS entry for old content must be gone"
        );

        let fresh = cache.search_pages_fts("yak", 10).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].url, url);
        assert_eq!(fresh[0].content, "charlie delta yak");

        // New page inserted after the replace still indexes correctly
        cache
            .put_page(&make_fetched_page(
                "https://example.com/new",
                "quasar nebula",
            ))
            .unwrap();
        let results = cache.search_pages_fts("nebula", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://example.com/new");
    }

    #[test]
    fn test_put_page_enforces_size_limit() {
        let (mut config, _temp) = test_config();
        config.cache.cache_max_size_mb = 1;
        let cache = Cache::new(&config).unwrap();

        let big_content = "y".repeat(2 * 1024 * 1024);
        cache
            .put_page(&make_fetched_page("https://example.com/huge", &big_content))
            .unwrap();

        let stats = cache.stats().unwrap();
        assert!(
            stats.total_size_bytes <= 1024 * 1024,
            "cache must stay under 1 MB after put, got {}",
            stats.total_size_bytes
        );
    }

    #[test]
    fn test_search_pages_fts_sanitizes_user_input() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        cache
            .put_page(&make_fetched_page(
                "https://example.com/rust",
                "rust programming language",
            ))
            .unwrap();

        let hostile = ["\"unbalanced", "foo-bar", "a OR", "*", "(", "NEAR("];
        for input in hostile {
            let result = cache.search_pages_fts(input, 10);
            assert!(result.is_ok(), "input {input:?} must not error");
        }

        let results = cache.search_pages_fts("rust programming", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://example.com/rust");
    }

    #[test]
    fn test_wal_journal_mode_enabled() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let mode: String = cache
            .lock_conn()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
    }

    #[test]
    fn test_cache_stats() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let stats = cache.stats().unwrap();
        assert_eq!(stats.page_count, 0);
        assert_eq!(stats.search_count, 0);
        assert_eq!(stats.total_size_bytes, 0);

        cache
            .put_page(&make_fetched_page("https://example.com/1", "Content"))
            .unwrap();
        cache
            .put_search(
                "query",
                "hash",
                &[make_search_result("R", "https://example.com")],
            )
            .unwrap();

        let stats = cache.stats().unwrap();
        assert_eq!(stats.page_count, 1);
        assert_eq!(stats.search_count, 1);
        assert!(stats.total_size_bytes > 0);
    }

    #[test]
    fn test_cache_content_hash() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        let page1 = make_fetched_page("https://example.com/1", "Same content");
        let page2 = make_fetched_page("https://example.com/2", "Same content");

        cache.put_page(&page1).unwrap();
        cache.put_page(&page2).unwrap();

        let cached1 = cache.get_page("https://example.com/1").unwrap().unwrap();
        let cached2 = cache.get_page("https://example.com/2").unwrap().unwrap();

        assert_eq!(cached1.content_hash, cached2.content_hash);
    }

    #[tokio::test]
    async fn test_cache_async_put_get_page_matches_sync() {
        let (config, _temp) = test_config();
        let cache = Arc::new(Cache::new(&config).unwrap());

        let page = make_fetched_page("https://example.com/async1", "Async page content");

        cache.put_page_async(&page).await.unwrap();
        let cached = cache
            .get_page_async("https://example.com/async1")
            .await
            .unwrap();
        assert!(cached.is_some());
        let cached = cached.unwrap();
        assert_eq!(cached.url, "https://example.com/async1");
        assert_eq!(cached.content, "Async page content");

        // Verify sync read sees the same data written by async path.
        let sync_cached = cache.get_page("https://example.com/async1").unwrap();
        assert_eq!(sync_cached.unwrap().content, "Async page content");
    }

    #[tokio::test]
    async fn test_cache_async_put_get_search_matches_sync() {
        let (config, _temp) = test_config();
        let cache = Arc::new(Cache::new(&config).unwrap());

        let results = vec![make_search_result(
            "Async Result",
            "https://example.com/async",
        )];

        cache
            .put_search_async("async query", "filters", &results)
            .await
            .unwrap();
        let cached = cache
            .get_search_async("async query", "filters")
            .await
            .unwrap();
        assert!(cached.is_some());
        let cached = cached.unwrap();
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].title, "Async Result");

        // Verify sync read sees the same data written by async path.
        let sync_cached = cache.get_search("async query", "filters").unwrap();
        assert_eq!(sync_cached.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_cache_async_search_pages_fts_matches_sync() {
        let (config, _temp) = test_config();
        let cache = Arc::new(Cache::new(&config).unwrap());

        cache
            .put_page(&make_fetched_page(
                "https://example.com/fts1",
                "async full text search",
            ))
            .unwrap();
        cache
            .put_page(&make_fetched_page(
                "https://example.com/fts2",
                "other content",
            ))
            .unwrap();

        let results = cache.search_pages_fts_async("full text", 10).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://example.com/fts1");

        // Verify sync read sees the same data written by async path.
        let sync_results = cache.search_pages_fts("full text", 10).unwrap();
        assert_eq!(sync_results.len(), 1);
        assert_eq!(sync_results[0].url, "https://example.com/fts1");
    }

    #[tokio::test]
    async fn test_cache_async_stats_matches_sync() {
        let (config, _temp) = test_config();
        let cache = Arc::new(Cache::new(&config).unwrap());

        cache
            .put_page(&make_fetched_page("https://example.com/stats", "Content"))
            .unwrap();

        let async_stats = cache.stats_async().await.unwrap();
        let sync_stats = cache.stats().unwrap();
        assert_eq!(async_stats.page_count, sync_stats.page_count);
        assert_eq!(async_stats.search_count, sync_stats.search_count);
        assert_eq!(async_stats.total_size_bytes, sync_stats.total_size_bytes);
    }

    #[test]
    fn test_tracked_total_upsert_same_url_does_not_inflate() {
        let (mut config, _temp) = test_config();
        config.cache.cache_max_size_mb = 1;
        let cache = Cache::new(&config).unwrap();

        // Same 600 KB page rewritten five times: the tracked total must
        // stay at one copy (600_000 chars), never grow past the 1 MB cap
        // and evict the page it just wrote.
        let content = "x".repeat(600_000);
        for _ in 0..5 {
            cache
                .put_page(&make_fetched_page("https://example.com/repeat", &content))
                .unwrap();
        }

        assert_eq!(
            cache.total_content_bytes.load(Ordering::SeqCst),
            600_000,
            "tracked total must count the URL once"
        );
        let stats = cache.stats().unwrap();
        assert_eq!(stats.page_count, 1);
        assert_eq!(stats.total_size_bytes, 600_000);
        assert!(
            cache
                .get_page("https://example.com/repeat")
                .unwrap()
                .is_some(),
            "page must survive repeated upserts under the cap"
        );
    }

    #[test]
    fn test_tracked_total_many_writes_evict_to_cap() {
        let (mut config, _temp) = test_config();
        config.cache.cache_max_size_mb = 1;
        let cache = Cache::new(&config).unwrap();

        let large = "y".repeat(500_000);
        for i in 0..5 {
            cache
                .put_page(&make_fetched_page(
                    &format!("https://example.com/many-{i}"),
                    &large,
                ))
                .unwrap();
        }

        let stats = cache.stats().unwrap();
        assert!(
            stats.total_size_bytes <= 1024 * 1024,
            "stats: {}",
            stats.total_size_bytes
        );
        assert!(stats.page_count < 5, "oldest pages must be evicted");
        assert_eq!(
            cache.total_content_bytes.load(Ordering::SeqCst),
            stats.total_size_bytes as i64,
            "tracked total must match the database after eviction"
        );
    }

    #[test]
    fn test_tracked_total_cleanup_and_reopen_resync() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        cache
            .put_page(&make_fetched_page(
                "https://example.com/keep",
                "keep-content",
            ))
            .unwrap();
        cache
            .put_page(&make_fetched_page(
                "https://example.com/drop",
                "drop-content-longer",
            ))
            .unwrap();
        assert_eq!(
            cache.total_content_bytes.load(Ordering::SeqCst),
            "keep-content".len() as i64 + "drop-content-longer".len() as i64
        );

        // Cleanup adjusts the tracked total by the expired page's size.
        {
            let conn = cache.lock_conn();
            conn.execute(
                "UPDATE pages SET expires_at = ?1 WHERE url = ?2",
                params![0, "https://example.com/drop"],
            )
            .unwrap();
        }
        cache.cleanup_expired().unwrap();
        assert_eq!(
            cache.total_content_bytes.load(Ordering::SeqCst),
            "keep-content".len() as i64,
            "cleanup must subtract the expired page"
        );

        // Reopening the same database reseeds the tracked total from SUM,
        // and further writes keep adjusting it (cap enforcement included).
        drop(cache);
        let reopened = Cache::new(&config).unwrap();
        assert_eq!(
            reopened.total_content_bytes.load(Ordering::SeqCst),
            "keep-content".len() as i64
        );
        reopened
            .put_page(&make_fetched_page(
                "https://example.com/after",
                "after-reopen",
            ))
            .unwrap();
        let stats = reopened.stats().unwrap();
        assert_eq!(stats.page_count, 2);
        assert_eq!(
            reopened.total_content_bytes.load(Ordering::SeqCst),
            stats.total_size_bytes as i64
        );
    }
}
