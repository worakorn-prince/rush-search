//! Configuration layer for rush-search.
//! Loads settings in priority order: environment variables (`RUSH_SEARCH_*`),
//! then `.env` file (dotenvy), then hard-coded defaults.
//! Uses `serde` for deserialization and `clap` for CLI overrides.

use crate::error::AppError;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;

/// Browser configuration for the Chromium-based render fallback.
///
/// `enabled` is `false` by default so the browser is never used unless the
/// operator explicitly opts in. `chromium_path` points at a specific browser
/// binary; when unset the renderer searches the system PATH for a known
/// Chromium/Chrome/Edge executable.
#[derive(Debug, Clone, Deserialize)]
pub struct BrowserConfig {
    pub enabled: bool,
    pub chromium_path: Option<PathBuf>,
    pub headless: bool,
    pub pool_size: u32,
    pub timeout_seconds: u64,
}

fn default_cache_read_connections() -> usize {
    4
}

/// Default maximum response-body size (bytes) accepted for a fetched page
/// (5 MiB; env `RUSH_SEARCH_MAX_RESPONSE_BYTES`).
pub(crate) const DEFAULT_MAX_RESPONSE_BYTES: u64 = 5_242_880;

/// Minimum accepted value for `max_response_bytes` (64 KiB); smaller env
/// values are clamped up to this floor.
pub(crate) const MIN_MAX_RESPONSE_BYTES: u64 = 64 * 1024;

fn default_max_response_bytes() -> u64 {
    DEFAULT_MAX_RESPONSE_BYTES
}

/// Cache settings.
#[derive(Debug, Clone, Deserialize)]
pub struct CacheConfig {
    pub cache_dir: PathBuf,
    pub cache_ttl_seconds: u64,
    pub cache_max_size_mb: u64,
    pub prewarm_enabled: bool,
    #[serde(default = "default_cache_read_connections")]
    pub read_connections: usize,
}

/// Keystore settings: path to the JSON keystore file.
#[derive(Debug, Clone, Deserialize)]
pub struct KeystoreConfig {
    pub path: PathBuf,
}

/// Engine settings.
#[derive(Debug, Clone, Deserialize)]
pub struct EnginesConfig {
    pub default_engines: Vec<String>,
    pub fallback_engines: Vec<String>,
}

/// Health settings (engine circuit breaker cooldown and failure threshold).
#[derive(Debug, Clone, Deserialize)]
pub struct HealthConfig {
    pub engine_cooldown_seconds: u64,
    pub engine_failure_threshold: u32,
}

/// Network settings.
#[derive(Debug, Clone, Deserialize)]
pub struct NetworkConfig {
    pub request_timeout_seconds: u64,
    pub user_agent: String,
    pub max_concurrent_fetch: usize,
    pub rate_limit_per_min: u32,
}

/// Safety settings (SSRF guard, content limits, download sandbox).
#[derive(Debug, Clone, Deserialize)]
pub struct SafetyConfig {
    pub allow_private_hosts: bool,
    pub max_content_chars: usize,
    /// Maximum response-body bytes accepted for a fetched page before
    /// decoding (env `RUSH_SEARCH_MAX_RESPONSE_BYTES`, default 5 MiB,
    /// clamped to at least 64 KiB when set via env). Independent of
    /// `max_content_chars`, which still truncates the decoded content.
    #[serde(default = "default_max_response_bytes")]
    pub max_response_bytes: u64,
    pub download_dir: PathBuf,
    pub max_download_bytes: u64,
    pub doc_sandbox_dir: Option<PathBuf>,
    pub max_doc_bytes: u64,
    /// Timeout (seconds) per external OCR command (`pdftoppm`/`tesseract`)
    /// invocation (env `RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS`).
    pub doc_ocr_timeout_seconds: u64,
}

/// Agent settings (optional LLM summarization backend).
#[derive(Debug, Clone, Deserialize)]
pub struct AgentConfig {
    pub agent_backend: String,
    pub api_url: String,
    pub api_key: Option<String>,
    pub model: String,
    pub timeout_seconds: u64,
}

/// Admin page settings (loopback-only HTTP status/config).
#[derive(Clone, Deserialize)]
pub struct AdminConfig {
    pub enabled: bool,
    pub bind: String,
    /// Optional bearer token for the admin HTTP page
    /// (env `RUSH_SEARCH_ADMIN_TOKEN`). `None` keeps the original
    /// behaviour: loopback-only with no authentication. The value is
    /// never rendered by `redact_config` or written to logs (see the
    /// redacting `Debug` impl below).
    pub token: Option<String>,
}

impl std::fmt::Debug for AdminConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let token = match &self.token {
            Some(_) => "<redacted>",
            None => "<none>",
        };
        f.debug_struct("AdminConfig")
            .field("enabled", &self.enabled)
            .field("bind", &self.bind)
            .field("token", &token)
            .finish()
    }
}

/// Paper-graph settings for the `paper_graph` tool (OpenAlex primary,
/// Crossref / Semantic Scholar fallbacks).
#[derive(Debug, Clone, Deserialize)]
pub struct PaperConfig {
    /// Base URL of the OpenAlex API (env `RUSH_SEARCH_OPENALEX_BASE_URL`).
    pub openalex_base_url: String,
    /// Base URL of the Crossref REST API (env `RUSH_SEARCH_CROSSREF_BASE_URL`).
    pub crossref_base_url: String,
    /// Base URL of the Semantic Scholar Graph API
    /// (env `RUSH_SEARCH_SEMANTICSCHOLAR_BASE_URL`).
    pub semanticscholar_base_url: String,
}

impl Default for PaperConfig {
    fn default() -> Self {
        Self {
            openalex_base_url: "https://api.openalex.org".to_string(),
            crossref_base_url: "https://api.crossref.org".to_string(),
            semanticscholar_base_url: "https://api.semanticscholar.org/graph/v1".to_string(),
        }
    }
}

/// Top-level application configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct AppConfig {
    pub log_level: String,
    pub cache: CacheConfig,
    pub engines: EnginesConfig,
    pub health: HealthConfig,
    pub network: NetworkConfig,
    pub browser: BrowserConfig,
    pub safety: SafetyConfig,
    pub agent: AgentConfig,
    pub paper: PaperConfig,
    pub keystore: KeystoreConfig,
    pub admin: AdminConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            log_level: "info".to_string(),
            cache: CacheConfig {
                cache_dir: PathBuf::from(".rush-cache"),
                cache_ttl_seconds: 86400,
                cache_max_size_mb: 500,
                prewarm_enabled: true,
                read_connections: 4,
            },
            engines: EnginesConfig {
                default_engines: vec![
                    "duckduckgo".to_string(),
                    "bing".to_string(),
                    "mojeek".to_string(),
                ],
                fallback_engines: vec!["mojeek".to_string()],
            },
            health: HealthConfig {
                engine_cooldown_seconds: 300,
                engine_failure_threshold: 3,
            },
            network: NetworkConfig {
                request_timeout_seconds: 30,
                user_agent: "rush-search/0.3.0".to_string(),
                max_concurrent_fetch: 8,
                rate_limit_per_min: 60,
            },
            browser: BrowserConfig {
                enabled: false,
                chromium_path: None,
                headless: true,
                pool_size: 2,
                timeout_seconds: 60,
            },
            safety: SafetyConfig {
                allow_private_hosts: false,
                max_content_chars: 100_000,
                max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
                download_dir: PathBuf::from("./downloads"),
                max_download_bytes: 52_428_800,
                doc_sandbox_dir: None,
                max_doc_bytes: 20_971_520,
                doc_ocr_timeout_seconds: 30,
            },
            agent: AgentConfig {
                agent_backend: "off".to_string(),
                api_url: "https://api.openai.com/v1/chat/completions".to_string(),
                api_key: None,
                model: "gpt-4o-mini".to_string(),
                timeout_seconds: 60,
            },
            paper: PaperConfig::default(),
            keystore: KeystoreConfig {
                path: PathBuf::from(".rush-cache/keystore.json"),
            },
            admin: AdminConfig {
                enabled: false,
                bind: "127.0.0.1:7878".to_string(),
                token: None,
            },
        }
    }
}

impl AppConfig {
    /// Load configuration from environment, `.env`, then defaults.
    ///
    /// Priority: `RUSH_SEARCH_*` env vars > `.env` file > defaults.
    pub fn load() -> Result<Self, AppError> {
        dotenvy::dotenv().ok();
        Self::from_env()
    }

    /// Load configuration purely from environment variables and defaults.
    pub fn from_env() -> Result<Self, AppError> {
        Self::from_env_vars(std::env::vars())
    }

    /// Load configuration from an iterator of `(key, value)` pairs.
    ///
    /// Used by tests (and by `from_env`) so env parsing can be exercised
    /// without mutating process-wide environment variables.
    fn from_env_vars<I: Iterator<Item = (String, String)>>(vars: I) -> Result<Self, AppError> {
        let env: HashMap<String, String> = vars.collect();
        let get = |key: &str| env.get(key).cloned();

        let mut config = AppConfig::default();

        // --- log_level ---
        if let Some(v) = get("RUSH_SEARCH_LOG_LEVEL") {
            config.log_level = v;
        }

        // --- Cache ---
        if let Some(v) = get("RUSH_SEARCH_CACHE_DIR") {
            config.cache.cache_dir = PathBuf::from(v);
        }
        if let Some(v) = get("RUSH_SEARCH_CACHE_TTL_SECONDS") {
            config.cache.cache_ttl_seconds = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_CACHE_TTL_SECONDS: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_CACHE_MAX_SIZE_MB") {
            config.cache.cache_max_size_mb = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_CACHE_MAX_SIZE_MB: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_CACHE_READ_CONNECTIONS") {
            let parsed: usize = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_CACHE_READ_CONNECTIONS: {e}"))
            })?;
            config.cache.read_connections = parsed.clamp(1, 16);
        }

        // --- Engines ---
        if let Some(v) = get("RUSH_SEARCH_DEFAULT_ENGINES") {
            config.engines.default_engines = split_comma(&v);
        }
        if let Some(v) = get("RUSH_SEARCH_FALLBACK_ENGINES") {
            config.engines.fallback_engines = split_comma(&v);
        }

        // --- Health ---
        if let Some(v) = get("RUSH_SEARCH_ENGINE_COOLDOWN_SECONDS") {
            config.health.engine_cooldown_seconds = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_ENGINE_COOLDOWN_SECONDS: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_ENGINE_FAILURE_THRESHOLD") {
            let parsed: u32 = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_ENGINE_FAILURE_THRESHOLD: {e}"))
            })?;
            config.health.engine_failure_threshold = parsed.max(1);
        }

        // --- Network ---
        if let Some(v) = get("RUSH_SEARCH_REQUEST_TIMEOUT_SECONDS") {
            config.network.request_timeout_seconds = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_REQUEST_TIMEOUT_SECONDS: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_USER_AGENT") {
            config.network.user_agent = v;
        }
        if let Some(v) = get("RUSH_SEARCH_MAX_CONCURRENT_FETCH") {
            config.network.max_concurrent_fetch = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_MAX_CONCURRENT_FETCH: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_RATE_LIMIT_PER_MIN") {
            config.network.rate_limit_per_min = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_RATE_LIMIT_PER_MIN: {e}"))
            })?;
        }

        // --- Browser ---
        if let Some(v) = get("RUSH_SEARCH_BROWSER_HEADLESS") {
            config.browser.headless = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_BROWSER_HEADLESS: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_BROWSER_POOL_SIZE") {
            config.browser.pool_size = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_BROWSER_POOL_SIZE: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_BROWSER_TIMEOUT_SECONDS") {
            config.browser.timeout_seconds = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_BROWSER_TIMEOUT_SECONDS: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_BROWSER_ENABLED") {
            config.browser.enabled = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_BROWSER_ENABLED: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_CHROMIUM_PATH") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                config.browser.chromium_path = Some(PathBuf::from(trimmed));
            }
        }

        // --- Safety ---
        if let Some(v) = get("RUSH_SEARCH_ALLOW_PRIVATE_HOSTS") {
            config.safety.allow_private_hosts = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_ALLOW_PRIVATE_HOSTS: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_MAX_CONTENT_CHARS") {
            config.safety.max_content_chars = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_MAX_CONTENT_CHARS: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_MAX_RESPONSE_BYTES") {
            let parsed: u64 = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_MAX_RESPONSE_BYTES: {e}"))
            })?;
            config.safety.max_response_bytes = parsed.max(MIN_MAX_RESPONSE_BYTES);
        }
        if let Some(v) = get("RUSH_SEARCH_DOWNLOAD_DIR") {
            config.safety.download_dir = PathBuf::from(v);
        }
        if let Some(v) = get("RUSH_SEARCH_MAX_DOWNLOAD_BYTES") {
            let parsed: u64 = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_MAX_DOWNLOAD_BYTES: {e}"))
            })?;
            if parsed == 0 {
                return Err(AppError::ConfigError(
                    "RUSH_SEARCH_MAX_DOWNLOAD_BYTES must be at least 1".to_string(),
                ));
            }
            config.safety.max_download_bytes = parsed;
        }
        if let Some(v) = get("RUSH_SEARCH_DOC_SANDBOX_DIR") {
            let trimmed = v.trim();
            config.safety.doc_sandbox_dir = if trimmed.is_empty() {
                None
            } else {
                Some(PathBuf::from(trimmed))
            };
        }
        if let Some(v) = get("RUSH_SEARCH_MAX_DOC_BYTES") {
            let parsed: u64 = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_MAX_DOC_BYTES: {e}"))
            })?;
            if parsed == 0 {
                return Err(AppError::ConfigError(
                    "RUSH_SEARCH_MAX_DOC_BYTES must be at least 1".to_string(),
                ));
            }
            config.safety.max_doc_bytes = parsed;
        }
        if let Some(v) = get("RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS") {
            let parsed: u64 = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS: {e}"))
            })?;
            if parsed == 0 {
                return Err(AppError::ConfigError(
                    "RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS must be at least 1".to_string(),
                ));
            }
            config.safety.doc_ocr_timeout_seconds = parsed;
        }

        // --- Agent ---
        if let Some(v) = get("RUSH_SEARCH_AGENT_BACKEND") {
            config.agent.agent_backend = v;
        }
        if let Some(v) = get("RUSH_SEARCH_AGENT_API_URL") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                config.agent.api_url = trimmed.to_string();
            }
        }
        if let Some(v) = get("RUSH_SEARCH_AGENT_API_KEY") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                config.agent.api_key = Some(trimmed.to_string());
            }
        }
        if let Some(v) = get("RUSH_SEARCH_AGENT_MODEL") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                config.agent.model = trimmed.to_string();
            }
        }
        if let Some(v) = get("RUSH_SEARCH_AGENT_TIMEOUT_SECONDS") {
            config.agent.timeout_seconds = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_AGENT_TIMEOUT_SECONDS: {e}"))
            })?;
        }

        // --- Paper / OpenAlex, Crossref, Semantic Scholar ---
        if let Some(v) = get("RUSH_SEARCH_OPENALEX_BASE_URL") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                config.paper.openalex_base_url = trimmed.to_string();
            }
        }
        if let Some(v) = get("RUSH_SEARCH_CROSSREF_BASE_URL") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                config.paper.crossref_base_url = trimmed.to_string();
            }
        }
        if let Some(v) = get("RUSH_SEARCH_SEMANTICSCHOLAR_BASE_URL") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                config.paper.semanticscholar_base_url = trimmed.to_string();
            }
        }

        // --- Keystore ---
        if let Some(v) = get("RUSH_SEARCH_KEYSTORE_PATH") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                config.keystore.path = PathBuf::from(trimmed);
            }
        }

        // --- Prewarm ---
        if let Some(v) = get("RUSH_SEARCH_PREWARM") {
            config.cache.prewarm_enabled = v
                .parse()
                .map_err(|e| AppError::ConfigError(format!("invalid RUSH_SEARCH_PREWARM: {e}")))?;
        }

        // --- Admin ---
        if let Some(v) = get("RUSH_SEARCH_ADMIN_ENABLED") {
            config.admin.enabled = v.parse().map_err(|e| {
                AppError::ConfigError(format!("invalid RUSH_SEARCH_ADMIN_ENABLED: {e}"))
            })?;
        }
        if let Some(v) = get("RUSH_SEARCH_ADMIN_BIND") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                config.admin.bind = trimmed.to_string();
            }
        }
        if let Some(v) = get("RUSH_SEARCH_ADMIN_TOKEN") {
            let trimmed = v.trim();
            config.admin.token = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }

        tracing::debug!(config = ?config, "loaded app configuration");
        Ok(config)
    }
}

/// Split a comma-separated env value into a trimmed, non-empty Vec<String>.
fn split_comma(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Resolve the effective log level.
///
/// `config.log_level` is the source of truth: it already merges
/// `RUSH_SEARCH_LOG_LEVEL` from the environment and `.env` with the default.
/// A CLI override (when the user passed `--log-level`) wins over it.
pub fn resolve_log_level(config_level: &str, cli_override: Option<&str>) -> String {
    cli_override.unwrap_or(config_level).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn test_defaults_when_no_env() {
        let config =
            AppConfig::from_env_vars(env_map(&[]).into_iter()).expect("defaults should load");
        assert_eq!(config.log_level, "info");
        assert_eq!(config.cache.cache_ttl_seconds, 86400);
        assert_eq!(config.cache.cache_max_size_mb, 500);
        assert_eq!(config.cache.read_connections, 4);
        assert_eq!(
            config.engines.default_engines,
            vec!["duckduckgo", "bing", "mojeek"]
        );
        assert_eq!(config.health.engine_cooldown_seconds, 300);
        assert_eq!(config.health.engine_failure_threshold, 3);
        assert_eq!(config.network.request_timeout_seconds, 30);
        assert_eq!(config.network.user_agent, "rush-search/0.3.0");
        assert_eq!(config.network.max_concurrent_fetch, 8);
        assert_eq!(config.network.rate_limit_per_min, 60);
        assert!(!config.browser.enabled);
        assert_eq!(config.browser.chromium_path, None);
        assert!(config.browser.headless);
        assert_eq!(config.browser.pool_size, 2);
        assert_eq!(config.browser.timeout_seconds, 60);
        assert!(!config.safety.allow_private_hosts);
        assert_eq!(config.safety.max_content_chars, 100_000);
        assert_eq!(config.safety.max_response_bytes, 5_242_880);
        assert_eq!(
            config.safety.download_dir,
            std::path::PathBuf::from("./downloads")
        );
        assert_eq!(config.safety.max_download_bytes, 52_428_800);
        assert_eq!(config.safety.doc_sandbox_dir, None);
        assert_eq!(config.safety.max_doc_bytes, 20_971_520);
        assert_eq!(config.agent.agent_backend, "off");
    }

    #[test]
    fn test_env_overrides_defaults() {
        let config = AppConfig::from_env_vars(
            env_map(&[
                ("RUSH_SEARCH_LOG_LEVEL", "debug"),
                ("RUSH_SEARCH_CACHE_TTL_SECONDS", "7200"),
                ("RUSH_SEARCH_DEFAULT_ENGINES", "bing, mojeek"),
                ("RUSH_SEARCH_ALLOW_PRIVATE_HOSTS", "true"),
                ("RUSH_SEARCH_AGENT_BACKEND", "api"),
            ])
            .into_iter(),
        )
        .expect("env overrides should load");
        assert_eq!(config.log_level, "debug");
        assert_eq!(config.cache.cache_ttl_seconds, 7200);
        assert_eq!(config.engines.default_engines, vec!["bing", "mojeek"]);
        assert!(config.safety.allow_private_hosts);
        assert_eq!(config.agent.agent_backend, "api");
        // untouched defaults remain
        assert_eq!(config.network.request_timeout_seconds, 30);
    }

    #[test]
    fn cache_read_connections_env_clamped() {
        for (raw, expected) in [("0", 1usize), ("3", 3), ("99", 16)] {
            let config = AppConfig::from_env_vars(
                env_map(&[("RUSH_SEARCH_CACHE_READ_CONNECTIONS", raw)]).into_iter(),
            )
            .expect("read connections should load");
            assert_eq!(config.cache.read_connections, expected, "raw={raw}");
        }
    }

    #[test]
    fn test_max_response_bytes_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_MAX_RESPONSE_BYTES", "10485760")]).into_iter(),
        )
        .expect("max response bytes override should load");
        assert_eq!(config.safety.max_response_bytes, 10_485_760);
    }

    #[test]
    fn test_max_response_bytes_clamped_to_minimum() {
        for raw in ["0", "1", "1024", "65535"] {
            let config = AppConfig::from_env_vars(
                env_map(&[("RUSH_SEARCH_MAX_RESPONSE_BYTES", raw)]).into_iter(),
            )
            .expect("small max response bytes should load clamped");
            assert_eq!(config.safety.max_response_bytes, 64 * 1024, "raw={raw}");
        }
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_MAX_RESPONSE_BYTES", "65536")]).into_iter(),
        )
        .expect("exact minimum should load");
        assert_eq!(config.safety.max_response_bytes, 64 * 1024);
    }

    #[test]
    fn test_invalid_max_response_bytes_returns_app_error() {
        let result = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_MAX_RESPONSE_BYTES", "huge")]).into_iter(),
        );
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("RUSH_SEARCH_MAX_RESPONSE_BYTES"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[test]
    fn test_download_dir_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_DOWNLOAD_DIR", "D:/rush-downloads")]).into_iter(),
        )
        .expect("download dir override should load");
        assert_eq!(
            config.safety.download_dir,
            std::path::PathBuf::from("D:/rush-downloads")
        );
    }

    #[test]
    fn test_max_download_bytes_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_MAX_DOWNLOAD_BYTES", "1048576")]).into_iter(),
        )
        .expect("max download bytes override should load");
        assert_eq!(config.safety.max_download_bytes, 1_048_576);
    }

    #[test]
    fn test_invalid_max_download_bytes_returns_app_error() {
        let result = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_MAX_DOWNLOAD_BYTES", "huge")]).into_iter(),
        );
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("RUSH_SEARCH_MAX_DOWNLOAD_BYTES"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[test]
    fn test_zero_max_download_bytes_returns_app_error() {
        let result = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_MAX_DOWNLOAD_BYTES", "0")]).into_iter(),
        );
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("RUSH_SEARCH_MAX_DOWNLOAD_BYTES"));
                assert!(msg.contains("at least 1"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[test]
    fn test_doc_sandbox_dir_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_DOC_SANDBOX_DIR", "D:/rush-docs")]).into_iter(),
        )
        .expect("doc sandbox dir override should load");
        assert_eq!(
            config.safety.doc_sandbox_dir,
            Some(std::path::PathBuf::from("D:/rush-docs"))
        );
    }

    #[test]
    fn test_max_doc_bytes_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_MAX_DOC_BYTES", "1048576")]).into_iter(),
        )
        .expect("max doc bytes override should load");
        assert_eq!(config.safety.max_doc_bytes, 1_048_576);
    }

    #[test]
    fn test_invalid_max_doc_bytes_returns_app_error() {
        let result =
            AppConfig::from_env_vars(env_map(&[("RUSH_SEARCH_MAX_DOC_BYTES", "huge")]).into_iter());
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("RUSH_SEARCH_MAX_DOC_BYTES"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[test]
    fn test_zero_max_doc_bytes_returns_app_error() {
        let result =
            AppConfig::from_env_vars(env_map(&[("RUSH_SEARCH_MAX_DOC_BYTES", "0")]).into_iter());
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("RUSH_SEARCH_MAX_DOC_BYTES"));
                assert!(msg.contains("at least 1"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[test]
    fn test_doc_ocr_timeout_default_is_30() {
        let config =
            AppConfig::from_env_vars(env_map(&[]).into_iter()).expect("defaults should load");
        assert_eq!(config.safety.doc_ocr_timeout_seconds, 30);
    }

    #[test]
    fn test_doc_ocr_timeout_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS", "7")]).into_iter(),
        )
        .expect("ocr timeout override should load");
        assert_eq!(config.safety.doc_ocr_timeout_seconds, 7);
    }

    #[test]
    fn test_doc_ocr_timeout_invalid_and_zero_return_app_error() {
        for value in ["soon", "0"] {
            let result = AppConfig::from_env_vars(
                env_map(&[("RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS", value)]).into_iter(),
            );
            assert!(result.is_err(), "value {value:?} should be rejected");
            match result.err().unwrap() {
                AppError::ConfigError(msg) => {
                    assert!(msg.contains("RUSH_SEARCH_DOC_OCR_TIMEOUT_SECONDS"));
                }
                other => panic!("expected ConfigError, got {other:?}"),
            }
        }
    }

    #[test]
    fn test_invalid_numeric_env_returns_app_error() {
        let result = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_CACHE_TTL_SECONDS", "not-a-number")]).into_iter(),
        );
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("RUSH_SEARCH_CACHE_TTL_SECONDS"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[test]
    fn test_engine_failure_threshold_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_ENGINE_FAILURE_THRESHOLD", "5")]).into_iter(),
        )
        .expect("threshold override should load");
        assert_eq!(config.health.engine_failure_threshold, 5);
    }

    #[test]
    fn test_engine_failure_threshold_zero_is_clamped_to_one() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_ENGINE_FAILURE_THRESHOLD", "0")]).into_iter(),
        )
        .expect("zero threshold should load clamped");
        assert_eq!(config.health.engine_failure_threshold, 1);
    }

    #[test]
    fn test_engine_failure_threshold_invalid_returns_app_error() {
        let result = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_ENGINE_FAILURE_THRESHOLD", "many")]).into_iter(),
        );
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("RUSH_SEARCH_ENGINE_FAILURE_THRESHOLD"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[test]
    fn test_load_calls_dotenv() {
        // `load()` should not panic even without a `.env` file; it falls back to defaults.
        let config = AppConfig::load().expect("load should succeed without .env");
        assert_eq!(config.log_level, "info");
    }

    #[test]
    fn test_resolve_log_level_cli_overrides_config() {
        assert_eq!(resolve_log_level("debug", Some("warn")), "warn");
    }

    #[test]
    fn test_resolve_log_level_config_is_source_of_truth_without_cli() {
        assert_eq!(resolve_log_level("debug", None), "debug");
        assert_eq!(resolve_log_level("trace", Some("")), "");
    }

    #[test]
    fn test_paper_config_default() {
        let config =
            AppConfig::from_env_vars(env_map(&[]).into_iter()).expect("defaults should load");
        assert_eq!(config.paper.openalex_base_url, "https://api.openalex.org");
        assert_eq!(config.paper.crossref_base_url, "https://api.crossref.org");
        assert_eq!(
            config.paper.semanticscholar_base_url,
            "https://api.semanticscholar.org/graph/v1"
        );
    }

    #[test]
    fn test_paper_config_crossref_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_CROSSREF_BASE_URL", "http://127.0.0.1:9100")]).into_iter(),
        )
        .expect("crossref base url override should load");
        assert_eq!(config.paper.crossref_base_url, "http://127.0.0.1:9100");
        assert_eq!(config.paper.openalex_base_url, "https://api.openalex.org");
    }

    #[test]
    fn test_paper_config_semanticscholar_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[(
                "RUSH_SEARCH_SEMANTICSCHOLAR_BASE_URL",
                "http://127.0.0.1:9200/graph/v1",
            )])
            .into_iter(),
        )
        .expect("semanticscholar base url override should load");
        assert_eq!(
            config.paper.semanticscholar_base_url,
            "http://127.0.0.1:9200/graph/v1"
        );
    }

    #[test]
    fn test_paper_config_crossref_s2_empty_env_keeps_default() {
        let config = AppConfig::from_env_vars(
            env_map(&[
                ("RUSH_SEARCH_CROSSREF_BASE_URL", "  "),
                ("RUSH_SEARCH_SEMANTICSCHOLAR_BASE_URL", ""),
            ])
            .into_iter(),
        )
        .expect("empty fallback base urls should keep defaults");
        assert_eq!(config.paper.crossref_base_url, "https://api.crossref.org");
        assert_eq!(
            config.paper.semanticscholar_base_url,
            "https://api.semanticscholar.org/graph/v1"
        );
    }

    #[test]
    fn test_paper_config_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_OPENALEX_BASE_URL", "http://127.0.0.1:9000")]).into_iter(),
        )
        .expect("openalex base url override should load");
        assert_eq!(config.paper.openalex_base_url, "http://127.0.0.1:9000");
    }

    #[test]
    fn test_paper_config_empty_env_keeps_default() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_OPENALEX_BASE_URL", "  ")]).into_iter(),
        )
        .expect("empty openalex base url should keep default");
        assert_eq!(config.paper.openalex_base_url, "https://api.openalex.org");
    }

    #[test]
    fn test_keystore_config_default_path() {
        let config =
            AppConfig::from_env_vars(env_map(&[]).into_iter()).expect("defaults should load");
        assert_eq!(
            config.keystore.path,
            PathBuf::from(".rush-cache/keystore.json")
        );
    }

    #[test]
    fn test_keystore_config_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_KEYSTORE_PATH", "D:/rush-cache/keystore.json")]).into_iter(),
        )
        .expect("keystore path override should load");
        assert_eq!(
            config.keystore.path,
            PathBuf::from("D:/rush-cache/keystore.json")
        );
    }

    #[test]
    fn test_prewarm_enabled_default_true() {
        let config =
            AppConfig::from_env_vars(env_map(&[]).into_iter()).expect("defaults should load");
        assert!(config.cache.prewarm_enabled);
    }

    #[test]
    fn test_prewarm_enabled_env_override() {
        let config =
            AppConfig::from_env_vars(env_map(&[("RUSH_SEARCH_PREWARM", "false")]).into_iter())
                .expect("prewarm override should load");
        assert!(!config.cache.prewarm_enabled);
    }

    #[test]
    fn test_browser_enabled_default_false() {
        let config =
            AppConfig::from_env_vars(env_map(&[]).into_iter()).expect("defaults should load");
        assert!(!config.browser.enabled);
    }

    #[test]
    fn test_browser_enabled_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_BROWSER_ENABLED", "true")]).into_iter(),
        )
        .expect("browser enabled override should load");
        assert!(config.browser.enabled);
    }

    #[test]
    fn test_chromium_path_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[(
                "RUSH_SEARCH_CHROMIUM_PATH",
                "C:/Program Files/Google/Chrome/Application/chrome.exe",
            )])
            .into_iter(),
        )
        .expect("chromium path override should load");
        assert_eq!(
            config.browser.chromium_path,
            Some(std::path::PathBuf::from(
                "C:/Program Files/Google/Chrome/Application/chrome.exe"
            ))
        );
    }

    #[test]
    fn test_invalid_prewarm_env_returns_app_error() {
        let result =
            AppConfig::from_env_vars(env_map(&[("RUSH_SEARCH_PREWARM", "not-a-bool")]).into_iter());
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("RUSH_SEARCH_PREWARM"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[test]
    fn test_admin_config_default() {
        let config =
            AppConfig::from_env_vars(env_map(&[]).into_iter()).expect("defaults should load");
        assert!(!config.admin.enabled);
        assert_eq!(config.admin.bind, "127.0.0.1:7878");
    }

    #[test]
    fn test_admin_config_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[
                ("RUSH_SEARCH_ADMIN_ENABLED", "true"),
                ("RUSH_SEARCH_ADMIN_BIND", "127.0.0.1:9999"),
            ])
            .into_iter(),
        )
        .expect("admin env override should load");
        assert!(config.admin.enabled);
        assert_eq!(config.admin.bind, "127.0.0.1:9999");
    }

    #[test]
    fn test_admin_token_default_none() {
        let config =
            AppConfig::from_env_vars(env_map(&[]).into_iter()).expect("defaults should load");
        assert_eq!(config.admin.token, None);
    }

    #[test]
    fn test_admin_token_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_ADMIN_TOKEN", "test-admin-token-037")]).into_iter(),
        )
        .expect("admin token override should load");
        assert_eq!(config.admin.token, Some("test-admin-token-037".to_string()));
    }

    #[test]
    fn test_admin_token_empty_env_is_none() {
        for value in ["", "   ", "\t "] {
            let config = AppConfig::from_env_vars(
                env_map(&[("RUSH_SEARCH_ADMIN_TOKEN", value)]).into_iter(),
            )
            .expect("empty admin token should load");
            assert_eq!(config.admin.token, None, "value {value:?} should be None");
        }
    }

    #[test]
    fn test_admin_token_debug_redacts_value() {
        let mut config = AppConfig::default();
        config.admin.token = Some("test-admin-token-037".to_string());
        let debug = format!("{:?}", config.admin);
        assert!(
            !debug.contains("test-admin-token-037"),
            "admin token leaked into Debug output"
        );
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn test_admin_bind_invalid_bool_returns_app_error() {
        let result = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_ADMIN_ENABLED", "not-a-bool")]).into_iter(),
        );
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("RUSH_SEARCH_ADMIN_ENABLED"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }

    #[test]
    fn test_agent_config_default() {
        let config =
            AppConfig::from_env_vars(env_map(&[]).into_iter()).expect("defaults should load");
        assert_eq!(config.agent.agent_backend, "off");
        assert_eq!(
            config.agent.api_url,
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(config.agent.api_key, None);
        assert_eq!(config.agent.model, "gpt-4o-mini");
        assert_eq!(config.agent.timeout_seconds, 60);
    }

    #[test]
    fn test_agent_config_env_override() {
        let config = AppConfig::from_env_vars(
            env_map(&[
                ("RUSH_SEARCH_AGENT_BACKEND", "api"),
                (
                    "RUSH_SEARCH_AGENT_API_URL",
                    "http://127.0.0.1:9000/v1/chat/completions",
                ),
                ("RUSH_SEARCH_AGENT_API_KEY", "sk-test-1234"),
                ("RUSH_SEARCH_AGENT_MODEL", "gpt-4o"),
                ("RUSH_SEARCH_AGENT_TIMEOUT_SECONDS", "120"),
            ])
            .into_iter(),
        )
        .expect("agent env overrides should load");
        assert_eq!(config.agent.agent_backend, "api");
        assert_eq!(
            config.agent.api_url,
            "http://127.0.0.1:9000/v1/chat/completions"
        );
        assert_eq!(config.agent.api_key, Some("sk-test-1234".to_string()));
        assert_eq!(config.agent.model, "gpt-4o");
        assert_eq!(config.agent.timeout_seconds, 120);
    }

    #[test]
    fn test_agent_backend_default_stays_off() {
        let config =
            AppConfig::from_env_vars(env_map(&[]).into_iter()).expect("defaults should load");
        assert_eq!(config.agent.agent_backend, "off");
    }

    #[test]
    fn test_agent_invalid_timeout_returns_app_error() {
        let result = AppConfig::from_env_vars(
            env_map(&[("RUSH_SEARCH_AGENT_TIMEOUT_SECONDS", "not-a-number")]).into_iter(),
        );
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::ConfigError(msg) => {
                assert!(msg.contains("RUSH_SEARCH_AGENT_TIMEOUT_SECONDS"));
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
    }
}
