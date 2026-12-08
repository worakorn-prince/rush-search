//! Engine health tracking with a circuit breaker.
//!
//! One `CircuitBreaker` per engine. After `failure_threshold` consecutive
//! failures the circuit opens and `can_attempt()` returns false until the
//! cooldown elapses; the next attempt becomes a half-open probe. A successful
//! probe closes the circuit again, a failed one re-opens it.

use crate::config::AppConfig;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// State of a circuit breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    /// Normal operation: requests go through.
    Closed,
    /// Failures exceeded the threshold: requests are refused until cooldown.
    Open,
    /// Cooldown elapsed: a single probe request is allowed through.
    HalfOpen,
}

/// Circuit breaker for one search engine.
///
/// Uses atomic operations and RwLock for thread-safe concurrent access.
#[derive(Debug, Clone)]
pub struct CircuitBreaker {
    inner: Arc<CircuitBreakerInner>,
}

#[derive(Debug)]
struct CircuitBreakerInner {
    state: RwLock<CircuitState>,
    consecutive_failures: AtomicU32,
    opened_at: RwLock<Option<Instant>>,
    cooldown: Duration,
    failure_threshold: u32,
}

impl CircuitBreaker {
    /// A breaker with the given cooldown and failure threshold, starting closed.
    pub fn new(cooldown: Duration, failure_threshold: u32) -> Self {
        Self {
            inner: Arc::new(CircuitBreakerInner {
                state: RwLock::new(CircuitState::Closed),
                consecutive_failures: AtomicU32::new(0),
                opened_at: RwLock::new(None),
                cooldown,
                failure_threshold: failure_threshold.max(1),
            }),
        }
    }

    /// Build from configuration: cooldown from `health.engine_cooldown_seconds`,
    /// threshold fixed at 3 consecutive failures.
    pub fn from_config(config: &AppConfig) -> Self {
        Self::new(
            Duration::from_secs(config.health.engine_cooldown_seconds),
            3,
        )
    }

    /// Current state.
    pub async fn state(&self) -> CircuitState {
        *self.inner.state.read().await
    }

    /// Consecutive failures recorded while the circuit is closed.
    pub fn consecutive_failures(&self) -> u32 {
        self.inner.consecutive_failures.load(Ordering::SeqCst)
    }

    /// True when a request to this engine may go through right now.
    /// An `Open` circuit transitions to `HalfOpen` once the cooldown elapsed.
    pub async fn can_attempt(&self) -> bool {
        let state = *self.inner.state.read().await;
        match state {
            CircuitState::Closed | CircuitState::HalfOpen => true,
            CircuitState::Open => {
                let opened_at = *self.inner.opened_at.read().await;
                let ready = opened_at
                    .map(|opened| opened.elapsed() >= self.inner.cooldown)
                    .unwrap_or(true);
                if ready {
                    *self.inner.state.write().await = CircuitState::HalfOpen;
                }
                ready
            }
        }
    }

    /// Record a successful request: closes the circuit and resets failures.
    pub async fn record_success(&self) {
        *self.inner.state.write().await = CircuitState::Closed;
        self.inner.consecutive_failures.store(0, Ordering::SeqCst);
        *self.inner.opened_at.write().await = None;
    }

    /// Record a failed request. Returns true only when this failure
    /// transitions the circuit to `Open`.
    pub async fn record_failure(&self) -> bool {
        let state = *self.inner.state.read().await;
        match state {
            CircuitState::Open => false,
            CircuitState::HalfOpen => {
                self.trip().await;
                true
            }
            CircuitState::Closed => {
                let failures = self
                    .inner
                    .consecutive_failures
                    .fetch_add(1, Ordering::SeqCst)
                    + 1;
                if failures >= self.inner.failure_threshold {
                    self.trip().await;
                    true
                } else {
                    false
                }
            }
        }
    }

    async fn trip(&self) {
        *self.inner.state.write().await = CircuitState::Open;
        *self.inner.opened_at.write().await = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_COOLDOWN: Duration = Duration::from_millis(50);

    fn breaker() -> CircuitBreaker {
        CircuitBreaker::new(TINY_COOLDOWN, 3)
    }

    #[tokio::test]
    async fn test_starts_closed_and_allows_attempts() {
        let cb = breaker();
        assert_eq!(cb.state().await, CircuitState::Closed);
        assert!(cb.can_attempt().await);
        assert_eq!(cb.consecutive_failures(), 0);
    }

    #[tokio::test]
    async fn test_opens_after_threshold_failures() {
        let cb = breaker();
        assert!(!cb.record_failure().await, "first failure must not open");
        assert!(!cb.record_failure().await, "second failure must not open");
        assert_eq!(cb.consecutive_failures(), 2);
        assert!(cb.record_failure().await, "third failure opens the circuit");
        assert_eq!(cb.state().await, CircuitState::Open);
        assert!(!cb.can_attempt().await, "open circuit refuses requests");
    }

    #[tokio::test]
    async fn test_success_resets_failure_count() {
        let cb = breaker();
        cb.record_failure().await;
        cb.record_failure().await;
        cb.record_success().await;
        assert_eq!(cb.consecutive_failures(), 0);
        assert_eq!(cb.state().await, CircuitState::Closed);
        assert!(cb.can_attempt().await);
    }

    #[tokio::test]
    async fn test_full_transition_closed_open_halfopen_closed() {
        let cb = breaker();
        for _ in 0..3 {
            cb.record_failure().await;
        }
        assert_eq!(cb.state().await, CircuitState::Open);
        assert!(!cb.can_attempt().await);

        tokio::time::sleep(TINY_COOLDOWN + Duration::from_millis(30)).await;
        assert!(cb.can_attempt().await, "cooldown elapsed: probe allowed");
        assert_eq!(cb.state().await, CircuitState::HalfOpen);

        cb.record_success().await;
        assert_eq!(cb.state().await, CircuitState::Closed);
        assert_eq!(cb.consecutive_failures(), 0);
        assert!(cb.can_attempt().await);
    }

    #[tokio::test]
    async fn test_failed_probe_reopens_circuit() {
        let cb = breaker();
        for _ in 0..3 {
            cb.record_failure().await;
        }
        tokio::time::sleep(TINY_COOLDOWN + Duration::from_millis(30)).await;
        assert!(cb.can_attempt().await);
        assert_eq!(cb.state().await, CircuitState::HalfOpen);

        assert!(
            cb.record_failure().await,
            "failed probe re-opens the circuit"
        );
        assert_eq!(cb.state().await, CircuitState::Open);
        assert!(!cb.can_attempt().await);
    }

    #[tokio::test]
    async fn test_record_failure_while_open_is_noop() {
        let cb = breaker();
        for _ in 0..3 {
            cb.record_failure().await;
        }
        assert!(
            !cb.record_failure().await,
            "already open: no new transition"
        );
        assert_eq!(cb.state().await, CircuitState::Open);
    }

    #[tokio::test]
    async fn test_from_config_uses_cooldown() {
        let mut config = AppConfig::default();
        config.health.engine_cooldown_seconds = 300;
        let cb = CircuitBreaker::from_config(&config);
        for _ in 0..3 {
            cb.record_failure().await;
        }
        assert_eq!(cb.state().await, CircuitState::Open);
        assert!(!cb.can_attempt().await);
    }
}
