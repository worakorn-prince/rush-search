//! Shared HTTP session.
//!
//! Builds one `reqwest::Client` from `AppConfig` and reuses it for every
//! request in the process: connection pooling, cookies, compression and
//! timeouts are configured once. `Session` is `Clone`; clones share the
//! same underlying connection pool.

use crate::config::AppConfig;
use crate::error::AppError;
use std::time::Duration;

/// Process-wide HTTP session (shared `reqwest::Client`).
#[derive(Debug, Clone)]
pub struct Session {
    client: reqwest::Client,
}

impl Session {
    /// Create a session from application configuration:
    /// request timeout, user agent, cookie store, gzip/brotli.
    pub fn from_config(config: &AppConfig) -> Result<Self, AppError> {
        let client = reqwest::Client::builder()
            .user_agent(config.network.user_agent.clone())
            .timeout(Duration::from_secs(config.network.request_timeout_seconds))
            .cookie_store(true)
            .gzip(true)
            .brotli(true)
            .build()
            .map_err(|e| AppError::ConfigError(format!("failed to build HTTP session: {e}")))?;
        tracing::debug!(
            timeout_seconds = config.network.request_timeout_seconds,
            "HTTP session created"
        );
        Ok(Self { client })
    }

    /// Access the underlying client (for `HttpFetcher` and direct requests).
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_from_config_builds_and_is_cloneable() {
        let config = AppConfig::default();
        let session = Session::from_config(&config).expect("session builds");
        let cloned = session.clone();
        let _ = session.client();
        let _ = cloned.client();
    }

    #[test]
    fn test_session_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Session>();
    }
}
