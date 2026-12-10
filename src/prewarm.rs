//! Startup prewarm: clean expired cache entries, enforce size limits, and
//! report the resulting cache statistics.

use crate::cache::Cache;
use crate::error::AppError;

/// Result of a prewarm run.
#[derive(Debug, Clone)]
pub struct PrewarmReport {
    pub expired_removed: usize,
    pub bytes_evicted: usize,
    pub pages: u64,
    pub size_bytes: u64,
}

/// Run prewarm on `cache`: remove expired entries, enforce the size limit,
/// then report statistics.
pub fn prewarm(cache: &Cache) -> Result<PrewarmReport, AppError> {
    let expired_removed = cache.cleanup_expired()?;
    let bytes_evicted = cache.enforce_size_limit()?;
    let stats = cache.stats()?;
    Ok(PrewarmReport {
        expired_removed,
        bytes_evicted,
        pages: stats.page_count as u64,
        size_bytes: stats.total_size_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::fetcher::FetchedPage;
    use tempfile::TempDir;

    fn make_page(url: &str, content: &str) -> FetchedPage {
        FetchedPage {
            url: url.to_string(),
            content: content.to_string(),
            content_type: "text/html".to_string(),
            title: Some("Test".to_string()),
            metadata: std::collections::HashMap::new(),
            hash: String::new(),
        }
    }

    fn test_config() -> (AppConfig, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let mut config = AppConfig::default();
        config.cache.cache_dir = temp_dir.path().to_path_buf();
        config.cache.cache_ttl_seconds = 0; // entries expire immediately
        config.cache.cache_max_size_mb = 10;
        (config, temp_dir)
    }

    #[test]
    fn test_prewarm_cleans_expired_and_reports() {
        let (config, _temp) = test_config();
        let cache = Cache::new(&config).unwrap();

        cache
            .put_page(&make_page("https://example.com/1", "Content 1"))
            .unwrap();
        cache
            .put_page(&make_page("https://example.com/2", "Content 2"))
            .unwrap();

        let report = prewarm(&cache).unwrap();
        assert_eq!(report.expired_removed, 2);
        assert_eq!(report.pages, 0);
        assert_eq!(report.size_bytes, 0);

        let cached = cache.get_page("https://example.com/1").unwrap();
        assert!(cached.is_none());
        let cached = cache.get_page("https://example.com/2").unwrap();
        assert!(cached.is_none());
    }
}
