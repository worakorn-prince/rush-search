//! Rate limiting with a token bucket algorithm.
//!
//! Every engine gets its own bucket, and one global bucket is shared by all
//! engines, so a burst on one engine cannot exhaust the whole process budget.
//! `acquire(name)` is async and waits until both buckets yield a token;
//! `try_acquire(name)` never waits and is used by tests and fast paths.

use crate::config::AppConfig;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::time::Instant;

/// One token bucket: `capacity` tokens, refilled continuously at
/// `refill_per_sec`, starting full.
#[derive(Debug, Clone)]
struct Bucket {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last: Instant,
}

impl Bucket {
    fn new(rate_per_min: u32) -> Self {
        let rate = f64::from(rate_per_min);
        Self {
            tokens: rate,
            capacity: rate,
            refill_per_sec: rate / 60.0,
            last: Instant::now(),
        }
    }

    /// Refill tokens for the time elapsed since the last update.
    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last);
        self.last = now;
        if self.tokens < self.capacity {
            self.tokens =
                (self.tokens + elapsed.as_secs_f64() * self.refill_per_sec).min(self.capacity);
        }
    }

    /// Duration to wait for one token, or `None` if one is available now.
    fn wait_time(&mut self, now: Instant) -> Option<Duration> {
        self.refill(now);
        if self.tokens >= 1.0 {
            None
        } else if self.refill_per_sec > 0.0 {
            Some(Duration::from_secs_f64(
                (1.0 - self.tokens) / self.refill_per_sec,
            ))
        } else {
            Some(Duration::from_secs(60))
        }
    }

    fn consume(&mut self) {
        self.tokens -= 1.0;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Per-engine plus global rate limiter (requests per minute).
#[derive(Debug)]
pub struct TokenBucket {
    global: Mutex<Bucket>,
    engines: Mutex<HashMap<String, Bucket>>,
    default_engine_rate_per_min: u32,
    engine_rate_overrides: HashMap<String, u32>,
}

impl TokenBucket {
    /// One shared rate for the global bucket and every engine bucket.
    pub fn new(rate_per_min: u32) -> Self {
        Self::with_rates(rate_per_min, rate_per_min)
    }

    /// Explicit rates: `global_rate_per_min` for the shared bucket and
    /// `default_engine_rate_per_min` for each engine bucket.
    pub fn with_rates(global_rate_per_min: u32, default_engine_rate_per_min: u32) -> Self {
        Self {
            global: Mutex::new(Bucket::new(global_rate_per_min)),
            engines: Mutex::new(HashMap::new()),
            default_engine_rate_per_min,
            engine_rate_overrides: HashMap::new(),
        }
    }

    /// Build from configuration: `network.rate_limit_per_min` applies to the
    /// global bucket and, by default, to each engine bucket.
    pub fn from_config(config: &AppConfig) -> Self {
        Self::new(config.network.rate_limit_per_min)
    }

    /// Override the per-minute rate for one engine (builder style).
    pub fn with_engine_rate(mut self, engine: &str, rate_per_min: u32) -> Self {
        self.engine_rate_overrides
            .insert(engine.to_string(), rate_per_min);
        self
    }

    fn rate_for(&self, engine: &str) -> u32 {
        self.engine_rate_overrides
            .get(engine)
            .copied()
            .unwrap_or(self.default_engine_rate_per_min)
    }

    /// Try to take one token from the global bucket and the engine bucket.
    /// `None` on success; `Some(wait)` when a token is not yet available.
    fn try_take(&self, engine: &str) -> Option<Duration> {
        let now = Instant::now();
        let mut global = lock(&self.global);
        let global_wait = global.wait_time(now);
        let mut engines = lock(&self.engines);
        let engine_wait = engines
            .entry(engine.to_string())
            .or_insert_with(|| Bucket::new(self.rate_for(engine)))
            .wait_time(now);
        match (global_wait, engine_wait) {
            (None, None) => {
                global.consume();
                engines
                    .get_mut(engine)
                    .expect("bucket was just created")
                    .consume();
                None
            }
            (gw, ew) => Some(
                gw.unwrap_or(Duration::ZERO)
                    .max(ew.unwrap_or(Duration::ZERO)),
            ),
        }
    }

    /// Take one token if available without waiting.
    pub fn try_acquire(&self, engine: &str) -> bool {
        self.try_take(engine).is_none()
    }

    /// Wait until the global bucket and the engine bucket both yield a token.
    pub async fn acquire(&self, engine: &str) {
        while let Some(wait) = self.try_take(engine) {
            tokio::time::sleep(wait).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_try_acquire_respects_quota() {
        let bucket = TokenBucket::new(3);
        assert!(bucket.try_acquire("ddg"));
        assert!(bucket.try_acquire("ddg"));
        assert!(bucket.try_acquire("ddg"));
        assert!(!bucket.try_acquire("ddg"), "quota must be exhausted");
    }

    #[test]
    fn test_buckets_are_per_engine() {
        // Use a high global rate to isolate per-engine bucket behavior
        let bucket = TokenBucket::with_rates(100, 1);
        assert!(bucket.try_acquire("ddg"));
        assert!(!bucket.try_acquire("ddg"));
        assert!(
            bucket.try_acquire("bing"),
            "another engine must have its own tokens"
        );
    }

    #[test]
    fn test_global_bucket_is_shared() {
        let bucket = TokenBucket::with_rates(2, 100);
        assert!(bucket.try_acquire("a"));
        assert!(bucket.try_acquire("a"));
        assert!(!bucket.try_acquire("a"), "global quota exhausted");
        assert!(
            !bucket.try_acquire("b"),
            "engine b must be blocked by the empty global bucket"
        );
    }

    #[test]
    fn test_engine_rate_override() {
        let bucket = TokenBucket::with_rates(100, 100).with_engine_rate("slow", 1);
        assert!(bucket.try_acquire("slow"));
        assert!(!bucket.try_acquire("slow"), "slow engine hit its own limit");
        assert!(
            bucket.try_acquire("fast"),
            "other engine unaffected by the override"
        );
    }

    #[tokio::test]
    async fn test_acquire_waits_for_refill() {
        let bucket = TokenBucket::new(600);
        for _ in 0..600 {
            assert!(bucket.try_acquire("e"));
        }
        assert!(!bucket.try_acquire("e"));

        let started = std::time::Instant::now();
        bucket.acquire("e").await;
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(50),
            "acquire must wait for a refilled token, waited {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn test_acquire_returns_immediately_when_tokens_available() {
        let bucket = TokenBucket::new(10);
        let started = std::time::Instant::now();
        bucket.acquire("e").await;
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn test_from_config_uses_network_rate() {
        let mut config = AppConfig::default();
        config.network.rate_limit_per_min = 5;
        let bucket = TokenBucket::from_config(&config);
        for _ in 0..5 {
            assert!(bucket.try_acquire("any"));
        }
        assert!(!bucket.try_acquire("any"));
    }
}
