//! Engine health tracking with a circuit breaker.
//!
//! One `CircuitBreaker` per engine. After `failure_threshold` consecutive
//! failures the circuit opens and `can_attempt()` returns false until the
//! cooldown elapses; the next attempt becomes a half-open probe. A successful
//! probe closes the circuit again, a failed one re-opens it.

use crate::config::AppConfig;
use std::cell::Cell;
use std::time::{Duration, Instant};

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
/// Interior mutability via `Cell` keeps the documented API
/// (`&self` for every method); instances are owned by the aggregator,
/// not shared across threads without an outer lock.
#[derive(Debug)]
pub struct CircuitBreaker {
    state: Cell<CircuitState>,
    consecutive_failures: Cell<u32>,
    opened_at: Cell<Option<Instant>>,
    cooldown: Duration,
    failure_threshold: u32,
}

impl CircuitBreaker {
    /// A breaker with the given cooldown and failure threshold, starting closed.
    pub fn new(cooldown: Duration, failure_threshold: u32) -> Self {
        Self {
            state: Cell::new(CircuitState::Closed),
            consecutive_failures: Cell::new(0),
            opened_at: Cell::new(None),
            cooldown,
            failure_threshold: failure_threshold.max(1),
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
    pub fn state(&self) -> CircuitState {
        self.state.get()
    }

    /// Consecutive failures recorded while the circuit is closed.
    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures.get()
    }

    /// True when a request to this engine may go through right now.
    /// An `Open` circuit transitions to `HalfOpen` once the cooldown elapsed.
    pub fn can_attempt(&self) -> bool {
        match self.state.get() {
            CircuitState::Closed | CircuitState::HalfOpen => true,
            CircuitState::Open => {
                let ready = self
                    .opened_at
                    .get()
                    .map(|opened| opened.elapsed() >= self.cooldown)
                    .unwrap_or(true);
                if ready {
                    self.state.set(CircuitState::HalfOpen);
                }
                ready
            }
        }
    }

    /// Record a successful request: closes the circuit and resets failures.
    pub fn record_success(&self) {
        self.state.set(CircuitState::Closed);
        self.consecutive_failures.set(0);
        self.opened_at.set(None);
    }

    /// Record a failed request. Returns true only when this failure
    /// transitions the circuit to `Open`.
    pub fn record_failure(&self) -> bool {
        match self.state.get() {
            CircuitState::Open => false,
            CircuitState::HalfOpen => {
                self.trip();
                true
            }
            CircuitState::Closed => {
                let failures = self.consecutive_failures.get() + 1;
                self.consecutive_failures.set(failures);
                if failures >= self.failure_threshold {
                    self.trip();
                    true
                } else {
                    false
                }
            }
        }
    }

    fn trip(&self) {
        self.state.set(CircuitState::Open);
        self.opened_at.set(Some(Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_COOLDOWN: Duration = Duration::from_millis(50);

    fn breaker() -> CircuitBreaker {
        CircuitBreaker::new(TINY_COOLDOWN, 3)
    }

    #[test]
    fn test_starts_closed_and_allows_attempts() {
        let cb = breaker();
        assert_eq!(cb.state(), CircuitState::Closed);
        assert!(cb.can_attempt());
        assert_eq!(cb.consecutive_failures(), 0);
    }

    #[test]
    fn test_opens_after_threshold_failures() {
        let cb = breaker();
        assert!(!cb.record_failure(), "first failure must not open");
        assert!(!cb.record_failure(), "second failure must not open");
        assert_eq!(cb.consecutive_failures(), 2);
        assert!(cb.record_failure(), "third failure opens the circuit");
        assert_eq!(cb.state(), CircuitState::Open);
        assert!(!cb.can_attempt(), "open circuit refuses requests");
    }

    #[test]
    fn test_success_resets_failure_count() {
        let cb = breaker();
        cb.record_failure();
        cb.record_failure();
        cb.record_success();
        assert_eq!(cb.consecutive_failures(), 0);
        assert_eq!(cb.state(), CircuitState::Closed);
        assert!(cb.can_attempt());
    }

    #[test]
    fn test_full_transition_closed_open_halfopen_closed() {
        let cb = breaker();
        for _ in 0..3 {
            cb.record_failure();
        }
        assert_eq!(cb.state(), CircuitState::Open);
        assert!(!cb.can_attempt());

        std::thread::sleep(TINY_COOLDOWN + Duration::from_millis(30));
        assert!(cb.can_attempt(), "cooldown elapsed: probe allowed");
        assert_eq!(cb.state(), CircuitState::HalfOpen);

        cb.record_success();
        assert_eq!(cb.state(), CircuitState::Closed);
        assert_eq!(cb.consecutive_failures(), 0);
        assert!(cb.can_attempt());
    }

    #[test]
    fn test_failed_probe_reopens_circuit() {
        let cb = breaker();
        for _ in 0..3 {
            cb.record_failure();
        }
        std::thread::sleep(TINY_COOLDOWN + Duration::from_millis(30));
        assert!(cb.can_attempt());
        assert_eq!(cb.state(), CircuitState::HalfOpen);

        assert!(cb.record_failure(), "failed probe re-opens the circuit");
        assert_eq!(cb.state(), CircuitState::Open);
        assert!(!cb.can_attempt());
    }

    #[test]
    fn test_record_failure_while_open_is_noop() {
        let cb = breaker();
        for _ in 0..3 {
            cb.record_failure();
        }
        assert!(!cb.record_failure(), "already open: no new transition");
        assert_eq!(cb.state(), CircuitState::Open);
    }

    #[test]
    fn test_from_config_uses_cooldown() {
        let mut config = AppConfig::default();
        config.health.engine_cooldown_seconds = 300;
        let cb = CircuitBreaker::from_config(&config);
        for _ in 0..3 {
            cb.record_failure();
        }
        assert_eq!(cb.state(), CircuitState::Open);
        assert!(!cb.can_attempt());
    }
}
