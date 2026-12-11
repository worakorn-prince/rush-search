//! Engine health tracking with a circuit breaker.
//!
//! One `CircuitBreaker` per engine. After `failure_threshold` consecutive
//! failures the circuit opens and `can_attempt()` returns false until the
//! cooldown elapses; the next attempt becomes a half-open probe. A successful
//! probe closes the circuit again, a failed one re-opens it.

use crate::config::{AppConfig, HealthConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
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

impl CircuitState {
    /// Stable lowercase label used by the admin status endpoint and dashboard.
    pub fn as_str(&self) -> &'static str {
        match self {
            CircuitState::Closed => "closed",
            CircuitState::Open => "open",
            CircuitState::HalfOpen => "half_open",
        }
    }

    fn mirror(&self) -> u8 {
        match self {
            CircuitState::Closed => 0,
            CircuitState::Open => 1,
            CircuitState::HalfOpen => 2,
        }
    }

    fn from_mirror(value: u8) -> Self {
        match value {
            1 => CircuitState::Open,
            2 => CircuitState::HalfOpen,
            _ => CircuitState::Closed,
        }
    }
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
    state_mirror: AtomicU8,
    consecutive_failures: AtomicU32,
    opened_at: RwLock<Option<Instant>>,
    probe_in_flight: AtomicBool,
    cooldown: Duration,
    failure_threshold: u32,
}

impl CircuitBreaker {
    /// A breaker with the given cooldown and failure threshold, starting closed.
    pub fn new(cooldown: Duration, failure_threshold: u32) -> Self {
        Self {
            inner: Arc::new(CircuitBreakerInner {
                state: RwLock::new(CircuitState::Closed),
                state_mirror: AtomicU8::new(CircuitState::Closed.mirror()),
                consecutive_failures: AtomicU32::new(0),
                opened_at: RwLock::new(None),
                probe_in_flight: AtomicBool::new(false),
                cooldown,
                failure_threshold: failure_threshold.max(1),
            }),
        }
    }

    /// Build from configuration: cooldown from `health.engine_cooldown_seconds`
    /// and threshold from `health.engine_failure_threshold`.
    pub fn from_config(config: &AppConfig) -> Self {
        Self::from_health_config(&config.health)
    }

    /// Build from health configuration: cooldown and failure threshold both
    /// come from `health`.
    pub fn from_health_config(health: &HealthConfig) -> Self {
        Self::new(
            Duration::from_secs(health.engine_cooldown_seconds),
            health.engine_failure_threshold,
        )
    }

    /// Cooldown before an open circuit allows a half-open probe.
    pub fn cooldown(&self) -> Duration {
        self.inner.cooldown
    }

    /// Consecutive failures that open the circuit.
    pub fn failure_threshold(&self) -> u32 {
        self.inner.failure_threshold
    }

    /// Current state.
    pub async fn state(&self) -> CircuitState {
        *self.inner.state.read().await
    }

    /// Consecutive failures recorded while the circuit is closed.
    pub fn consecutive_failures(&self) -> u32 {
        self.inner.consecutive_failures.load(Ordering::SeqCst)
    }

    /// Synchronous snapshot `(state, consecutive_failures)` for callers that
    /// cannot await (the admin page). The state comes from an atomic mirror
    /// updated on every transition guarded by the async state lock.
    pub fn snapshot(&self) -> (CircuitState, u32) {
        (
            CircuitState::from_mirror(self.inner.state_mirror.load(Ordering::SeqCst)),
            self.consecutive_failures(),
        )
    }

    fn set_state_mirror(&self, state: CircuitState) {
        self.inner
            .state_mirror
            .store(state.mirror(), Ordering::SeqCst);
    }

    /// Claim the single half-open probe slot. Only one caller wins.
    fn try_claim_probe(&self) -> bool {
        self.inner
            .probe_in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    fn release_probe(&self) {
        self.inner.probe_in_flight.store(false, Ordering::SeqCst);
    }

    /// Readiness decision shared by [`CircuitBreaker::can_attempt`] and
    /// [`CircuitBreaker::can_attempt_with_guard`]: an attempt is either
    /// refused, allowed without claiming anything (closed circuit), or
    /// allowed as the single half-open probe (slot claimed atomically).
    async fn try_attempt(&self) -> AttemptKind {
        let state = *self.inner.state.read().await;
        match state {
            CircuitState::Closed => AttemptKind::AllowedUnclaimed,
            CircuitState::HalfOpen => {
                if self.try_claim_probe() {
                    AttemptKind::AllowedProbe
                } else {
                    AttemptKind::Refused
                }
            }
            CircuitState::Open => {
                let opened_at = *self.inner.opened_at.read().await;
                let ready = opened_at
                    .map(|opened| opened.elapsed() >= self.inner.cooldown)
                    .unwrap_or(true);
                if !ready {
                    return AttemptKind::Refused;
                }
                // Claim + transition under the write lock so exactly one
                // parallel caller wins the probe slot.
                let mut guard = self.inner.state.write().await;
                match *guard {
                    CircuitState::Closed => AttemptKind::AllowedUnclaimed,
                    CircuitState::HalfOpen => {
                        if self.try_claim_probe() {
                            AttemptKind::AllowedProbe
                        } else {
                            AttemptKind::Refused
                        }
                    }
                    CircuitState::Open => {
                        if !self.try_claim_probe() {
                            return AttemptKind::Refused;
                        }
                        *guard = CircuitState::HalfOpen;
                        self.set_state_mirror(CircuitState::HalfOpen);
                        AttemptKind::AllowedProbe
                    }
                }
            }
        }
    }

    /// True when a request to this engine may go through right now.
    /// An `Open` circuit transitions to `HalfOpen` once the cooldown elapsed,
    /// and only the first caller after the cooldown claims the single probe:
    /// parallel callers receive `false` while that probe is in flight.
    ///
    /// Limitation: this boolean form claims the probe slot without handing
    /// back anything that could release it if the caller is cancelled before
    /// recording an outcome. Prefer [`CircuitBreaker::can_attempt_with_guard`]
    /// for new callers; the boolean form stays for existing callers that
    /// always record success/failure afterwards.
    pub async fn can_attempt(&self) -> bool {
        !matches!(self.try_attempt().await, AttemptKind::Refused)
    }

    /// Like [`CircuitBreaker::can_attempt`], but an allowed attempt carries
    /// a [`ProbeGuard`]: dropping the guard (task cancelled, future aborted)
    /// releases a claimed probe slot, so the next caller can probe right
    /// away while the circuit stays half-open. Hold the guard for the whole
    /// duration of the engine call and record the outcome through it.
    pub async fn can_attempt_with_guard(&self) -> Option<ProbeGuard> {
        match self.try_attempt().await {
            AttemptKind::Refused => None,
            AttemptKind::AllowedUnclaimed => Some(ProbeGuard::new(self.clone(), false)),
            AttemptKind::AllowedProbe => Some(ProbeGuard::new(self.clone(), true)),
        }
    }

    /// Record a successful request: closes the circuit, resets failures and
    /// releases the probe slot.
    pub async fn record_success(&self) {
        *self.inner.state.write().await = CircuitState::Closed;
        self.set_state_mirror(CircuitState::Closed);
        self.inner.consecutive_failures.store(0, Ordering::SeqCst);
        *self.inner.opened_at.write().await = None;
        self.release_probe();
    }

    /// Record a failed request. Returns true only when this failure
    /// transitions the circuit to `Open`. Every exit path releases the
    /// probe slot so the right to probe can never stick permanently.
    pub async fn record_failure(&self) -> bool {
        let state = *self.inner.state.read().await;
        let tripped = match state {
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
        };
        self.release_probe();
        tripped
    }

    async fn trip(&self) {
        *self.inner.state.write().await = CircuitState::Open;
        self.set_state_mirror(CircuitState::Open);
        *self.inner.opened_at.write().await = Some(Instant::now());
    }
}

/// Outcome of a single readiness check inside [`CircuitBreaker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptKind {
    /// Caller refused: open circuit still cooling down, or another probe
    /// is already in flight.
    Refused,
    /// Caller allowed on a closed circuit; no probe slot claimed.
    AllowedUnclaimed,
    /// Caller allowed as the one half-open probe; the slot is claimed.
    AllowedProbe,
}

/// RAII handle for one granted attempt, returned by
/// [`CircuitBreaker::can_attempt_with_guard`].
///
/// The guard owns the half-open probe slot when the attempt claimed one:
/// [`Drop`] releases the slot exactly once, so a probe task that is
/// cancelled or abandoned mid-flight frees the slot for the next caller
/// (the circuit itself stays half-open). Recording the outcome through
/// [`ProbeGuard::record_success`] / [`ProbeGuard::record_failure`] marks
/// the guard released first, so the later drop is a no-op and can never
/// release a *newer* caller's probe that started after this one recorded.
/// Guards for closed-circuit attempts claimed nothing and drop silently.
#[derive(Debug)]
pub struct ProbeGuard {
    breaker: CircuitBreaker,
    claimed: bool,
    released: AtomicBool,
}

impl ProbeGuard {
    fn new(breaker: CircuitBreaker, claimed: bool) -> Self {
        Self {
            breaker,
            claimed,
            released: AtomicBool::new(false),
        }
    }

    /// True when this guard holds the half-open probe slot.
    pub fn is_probe(&self) -> bool {
        self.claimed
    }

    /// Record a successful attempt through the breaker (closes the circuit
    /// and releases the probe slot), and mark this guard released so its
    /// drop stays a no-op.
    pub async fn record_success(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.breaker.record_success().await;
    }

    /// Record a failed attempt through the breaker (same release rules as
    /// [`ProbeGuard::record_success`]); returns true when this failure
    /// opened the circuit.
    pub async fn record_failure(&self) -> bool {
        self.released.store(true, Ordering::SeqCst);
        self.breaker.record_failure().await
    }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        if self.claimed && !self.released.swap(true, Ordering::SeqCst) {
            self.breaker.release_probe();
        }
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

    #[tokio::test]
    async fn test_from_config_uses_threshold() {
        let mut config = AppConfig::default();
        config.health.engine_cooldown_seconds = 300;
        config.health.engine_failure_threshold = 2;
        let cb = CircuitBreaker::from_config(&config);
        assert!(!cb.record_failure().await, "first failure must not open");
        assert_eq!(cb.state().await, CircuitState::Closed);
        assert!(cb.can_attempt().await);
        assert!(
            cb.record_failure().await,
            "second failure opens at threshold 2"
        );
        assert_eq!(cb.state().await, CircuitState::Open);
        assert!(!cb.can_attempt().await);

        let mut config5 = AppConfig::default();
        config5.health.engine_cooldown_seconds = 300;
        config5.health.engine_failure_threshold = 5;
        let cb5 = CircuitBreaker::from_config(&config5);
        for _ in 0..4 {
            assert!(!cb5.record_failure().await);
        }
        assert_eq!(cb5.state().await, CircuitState::Closed);
        assert!(
            cb5.record_failure().await,
            "fifth failure opens at threshold 5"
        );
        assert_eq!(cb5.snapshot(), (CircuitState::Open, 5));
    }

    #[tokio::test]
    async fn test_snapshot_reports_state_and_failures() {
        let cb = breaker();
        assert_eq!(cb.snapshot(), (CircuitState::Closed, 0));
        cb.record_failure().await;
        cb.record_failure().await;
        assert_eq!(cb.snapshot(), (CircuitState::Closed, 2));
        assert_eq!(cb.snapshot().0.as_str(), "closed");
    }

    #[tokio::test]
    async fn test_halfopen_probe_has_single_winner_under_concurrency() {
        let cb = breaker();
        for _ in 0..3 {
            cb.record_failure().await;
        }
        assert_eq!(cb.state().await, CircuitState::Open);
        assert!(!cb.can_attempt().await, "still cooling down");

        tokio::time::sleep(TINY_COOLDOWN + Duration::from_millis(30)).await;

        let mut handles = Vec::new();
        for _ in 0..16 {
            let cb = cb.clone();
            handles.push(tokio::spawn(async move { cb.can_attempt().await }));
        }
        let mut winners = 0usize;
        for handle in handles {
            if handle.await.expect("probe task") {
                winners += 1;
            }
        }
        assert_eq!(winners, 1, "exactly one parallel caller may probe");
        assert_eq!(cb.state().await, CircuitState::HalfOpen);
        assert!(
            !cb.can_attempt().await,
            "probe already in flight: further callers are refused"
        );

        cb.record_success().await;
        assert_eq!(cb.state().await, CircuitState::Closed);
        assert!(cb.can_attempt().await, "released probe closes the circuit");

        for _ in 0..3 {
            cb.record_failure().await;
        }
        tokio::time::sleep(TINY_COOLDOWN + Duration::from_millis(30)).await;
        assert!(cb.can_attempt().await, "first caller claims the probe");
        assert!(
            !cb.can_attempt().await,
            "parallel caller refused while probe in flight"
        );
        assert!(cb.record_failure().await, "failed probe re-opens");
        assert_eq!(cb.state().await, CircuitState::Open);
        assert!(
            !cb.can_attempt().await,
            "re-opened circuit cools down again"
        );
    }

    #[tokio::test]
    async fn test_probe_guard_drop_without_record_frees_slot() {
        let cb = breaker();
        for _ in 0..3 {
            cb.record_failure().await;
        }
        assert_eq!(cb.state().await, CircuitState::Open);

        tokio::time::sleep(TINY_COOLDOWN + Duration::from_millis(30)).await;
        let guard = cb
            .can_attempt_with_guard()
            .await
            .expect("cooldown elapsed: probe guard granted");
        assert!(guard.is_probe(), "half-open attempt must claim the slot");
        assert!(
            cb.can_attempt_with_guard().await.is_none(),
            "parallel caller refused while the guard is held"
        );

        // Dropping the guard without recording (cancelled probe task) must
        // free the slot immediately, leaving the circuit half-open.
        drop(guard);
        assert_eq!(cb.state().await, CircuitState::HalfOpen);
        let next = cb
            .can_attempt_with_guard()
            .await
            .expect("next caller may probe right after the drop");
        assert!(next.is_probe());

        next.record_success().await;
        assert_eq!(cb.state().await, CircuitState::Closed);
    }

    #[tokio::test]
    async fn test_probe_guard_drop_after_record_does_not_steal_new_probe() {
        let cb = breaker();
        for _ in 0..3 {
            cb.record_failure().await;
        }
        tokio::time::sleep(TINY_COOLDOWN + Duration::from_millis(30)).await;

        let first = cb.can_attempt_with_guard().await.expect("first probe");
        assert!(first.record_failure().await, "failed probe re-opens");
        assert_eq!(cb.state().await, CircuitState::Open);

        tokio::time::sleep(TINY_COOLDOWN + Duration::from_millis(30)).await;
        let second = cb
            .can_attempt_with_guard()
            .await
            .expect("second probe after cooldown");
        assert!(second.is_probe());

        // The first guard already recorded; dropping it late must be a
        // no-op and must not release the second probe's slot.
        drop(first);
        assert!(
            cb.can_attempt_with_guard().await.is_none(),
            "second probe still holds the slot after the stale guard drops"
        );

        second.record_success().await;
        drop(second);
        assert_eq!(cb.state().await, CircuitState::Closed);
        let allowed = cb
            .can_attempt_with_guard()
            .await
            .expect("closed circuit allows attempts again");
        assert!(!allowed.is_probe(), "closed attempt claims no probe slot");
    }

    #[tokio::test]
    async fn test_probe_guard_single_winner_under_concurrency() {
        let cb = breaker();
        for _ in 0..3 {
            cb.record_failure().await;
        }
        tokio::time::sleep(TINY_COOLDOWN + Duration::from_millis(30)).await;

        let mut handles = Vec::new();
        for _ in 0..16 {
            let cb = cb.clone();
            handles.push(tokio::spawn(
                async move { cb.can_attempt_with_guard().await },
            ));
        }
        // Keep every guard alive until the join completes: a guard dropped
        // inside its task would legitimately free the slot for the next one.
        let mut guards = Vec::new();
        for handle in handles {
            guards.push(handle.await.expect("probe task"));
        }
        let winners = guards.iter().filter(|guard| guard.is_some()).count();
        assert_eq!(winners, 1, "exactly one parallel caller may hold a guard");
        assert_eq!(cb.state().await, CircuitState::HalfOpen);
    }
}
