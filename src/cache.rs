//! SQLite cache layer with FTS5 full-text search support.
//!
//! Provides persistent caching for fetched pages and search results.
//! Uses `rusqlite` with the `bundled` feature for SQLite + FTS5.
//! Implements TTL-based expiry and size-based LRU eviction.

use crate::config::AppConfig;
use crate::engines::base::SearchResult;
use crate::error::AppError;
use crate::fetcher::FetchedPage;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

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
    config: AppConfig,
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

        // Create tables
        Self::init_schema(&conn)?;

        let cache = Self {
            conn: Arc::new(Mutex::new(conn)),
            config: config.clone(),
        };

        // Run cleanup on startup
        cache.cleanup_expired()?;
        cache.enforce_size_limit()?;

        Ok(cache)
    }

    /// Acquire the connection lock, recovering from a poisoned mutex instead of
    /// panicking (a panic elsewhere must not make the cache unusable).
    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Initialize database schema.
    fn init_schema(conn: &Connection) -> Result<(), AppError> {
        // Pages table: stores fetched page content
        conn.execute(
            "CREATE TABLE IF NOT EXISTS pages (
                url TEXT PRIMARY KEY,
                content_hash TEXT NOT NULL,
                content TEXT NOT NULL,
                content_type TEXT NOT NULL,
                title TEXT,
                fetched_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create pages table: {e}")))?;

        // FTS5 virtual table for full-text search on page content
        conn.execute(
            "CREATE VIRTUAL TABLE IF NOT EXISTS pages_fts USING fts5(
                url UNINDEXED,
                content,
                title,
                content = 'pages',
                content_rowid = 'rowid'
            )",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create pages_fts table: {e}")))?;

        // Triggers to keep FTS5 in sync with pages table
        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS pages_ai AFTER INSERT ON pages BEGIN
                INSERT INTO pages_fts (rowid, url, content, title)
                VALUES (new.rowid, new.url, new.content, new.title);
            END",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create pages_ai trigger: {e}")))?;

        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS pages_ad AFTER DELETE ON pages BEGIN
                INSERT INTO pages_fts (pages_fts, rowid, url, content, title)
                VALUES ('delete', old.rowid, old.url, old.content, old.title);
            END",
            [],
        )
        .map_err(|e| AppError::ConfigError(format!("failed to create pages_ad trigger: {e}")))?;

        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS pages_au AFTER UPDATE ON pages BEGIN
                INSERT INTO pages_fts (pages_fts, rowid, url, content, title)
                VALUES ('delete', old.rowid, old.url, old.content, old.title);
                INSERT INTO pages_fts (rowid, url, content, title)
                VALUES (new.rowid, new.url, new.content, new.title);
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
        let conn = self.lock_conn();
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

        {
            let conn = self.lock_conn();
            conn.execute(
                "INSERT INTO pages (url, content_hash, content, content_type, title, fetched_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(url) DO UPDATE SET
                     content_hash = excluded.content_hash,
                     content = excluded.content,
                     content_type = excluded.content_type,
                     title = excluded.title,
                     fetched_at = excluded.fetched_at,
                     expires_at = excluded.expires_at",
                params![
                    page.url,
                    content_hash,
                    page.content,
                    page.content_type,
                    page.title,
                    now,
                    expires_at
                ],
            )
            .map_err(|e| AppError::ConfigError(format!("upsert page failed: {e}")))?;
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
        let conn = self.lock_conn();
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

    /// Sanitize free-form user text into a safe FTS5 MATCH expression.
    ///
    /// Splits on whitespace, drops FTS5 operators/punctuation, and wraps every
    /// remaining token in double quotes so phrase/token semantics stay intact.
    /// Returns an empty string when no usable token remains.
    fn sanitize_fts_query(text: &str) -> String {
        let mut tokens: Vec<String> = Vec::new();
        for raw in text.split_whitespace() {
            let cleaned: String = raw
                .chars()
                .filter(|c| !matches!(c, '"' | '(' | ')' | '*' | ':' | '^'))
                .collect();
            if cleaned.is_empty() {
                continue;
            }
            tokens.push(format!("\"{cleaned}\""));
        }
        tokens.join(" ")
    }

    /// Search cached pages using FTS5.
    pub fn search_pages_fts(&self, text: &str, limit: usize) -> Result<Vec<CachedPage>, AppError> {
        let match_expr = Self::sanitize_fts_query(text);
        if match_expr.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.lock_conn();
        let now = Self::now();

        // Use FTS5 MATCH for full-text search
        let mut stmt = conn.prepare(
            "SELECT p.url, p.content_hash, p.content, p.content_type, p.title, p.fetched_at, p.expires_at
             FROM pages p
             JOIN pages_fts f ON p.rowid = f.rowid
             WHERE f.content MATCH ?1 AND p.expires_at > ?2
             ORDER BY rank
             LIMIT ?3"
        ).map_err(|e| AppError::ConfigError(format!("prepare failed: {e}")))?;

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

    /// Remove expired entries from both tables.
    pub fn cleanup_expired(&self) -> Result<usize, AppError> {
        let conn = self.lock_conn();
        let now = Self::now();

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

        Ok(deleted_pages + deleted_search)
    }

    /// Enforce cache size limit by evicting oldest entries (LRU by fetched_at).
    pub fn enforce_size_limit(&self) -> Result<usize, AppError> {
        let max_size_bytes = self.config.cache.cache_max_size_mb * 1024 * 1024;

        let conn = self.lock_conn();

        // Get current cache size
        let current_size: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(content)), 0) FROM pages",
                [],
                |row| row.get(0),
            )
            .map_err(|e| AppError::ConfigError(format!("get cache size failed: {e}")))?;

        if current_size <= max_size_bytes as i64 {
            return Ok(0);
        }

        // Delete oldest entries until under limit
        let mut deleted = 0;
        let mut remaining = current_size;

        // We delete in batches of oldest entries
        while remaining > max_size_bytes as i64 {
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

            // Recalculate size
            remaining = conn
                .query_row(
                    "SELECT COALESCE(SUM(LENGTH(content)), 0) FROM pages",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| AppError::ConfigError(format!("get cache size failed: {e}")))?;
        }

        Ok(deleted)
    }

    /// Get cache statistics.
    pub fn stats(&self) -> Result<CacheStats, AppError> {
        let conn = self.lock_conn();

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
}
