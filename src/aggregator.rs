//! Search result aggregator with RRF fusion, deduplication, filtering,
//! decoy detection, circuit breaker integration, and rescue fallback.

#![allow(unused_imports)]

use crate::cache::Cache;
use crate::categories::{SearchCategory, SearchFilters, matches_filters};
use crate::config::HealthConfig;
use crate::dedup::{is_near_duplicate, normalize_for_dedup, title_similarity};
use crate::engines::{Engine, EngineRegistry, SearchResult};
use crate::error::AppError;
use crate::health::{CircuitBreaker, CircuitState, ProbeGuard};
use crate::ratelimit::TokenBucket;
use futures::stream::{FuturesUnordered, StreamExt};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;

/// Freshness hint for search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Freshness {
    #[default]
    All,
    Today,
    ThisWeek,
    ThisMonth,
}

impl From<&str> for Freshness {
    fn from(s: &str) -> Self {
        match s.trim() {
            "วันนี้" => Freshness::Today,
            "สัปดาห์นี้" => Freshness::ThisWeek,
            "เดือนนี้" => Freshness::ThisMonth,
            "ทั้งหมด" => Freshness::All,
            _ => Freshness::All,
        }
    }
}

/// Options controlling aggregator behavior.
#[derive(Debug, Clone)]
pub struct AggregatorOptions {
    pub max_results: usize,
    pub filters: Option<SearchFilters>,
    pub concurrency_limit: usize,
    pub rrf_k: u32,
    pub dedup_threshold: f64,
    pub freshness: Option<Freshness>,
    pub enable_decoy_detection: bool,
    pub rescue_enabled: bool,
    pub rescue_max_engines: usize,
}

#[allow(clippy::derivable_impls)]
impl Default for AggregatorOptions {
    fn default() -> Self {
        Self {
            max_results: 10,
            filters: None,
            concurrency_limit: 8,
            rrf_k: 60,
            dedup_threshold: 0.85,
            freshness: None,
            enable_decoy_detection: true,
            rescue_enabled: true,
            rescue_max_engines: 3,
        }
    }
}

fn requested_categories(filters: Option<&SearchFilters>) -> Vec<SearchCategory> {
    filters
        .and_then(|filters| filters.categories.clone())
        .filter(|categories| !categories.is_empty())
        .unwrap_or_default()
}

fn engine_matches_requested_categories(
    engine_categories: &[SearchCategory],
    requested: &[SearchCategory],
) -> bool {
    requested.is_empty()
        || engine_categories
            .iter()
            .any(|category| requested.contains(category))
}

/// Outcome of one fan-out pass: the successful engines' (non-empty)
/// results plus enough bookkeeping to tell a partial failure apart from
/// every attempted engine failing.
#[derive(Debug)]
struct FanOutOutcome {
    results: Vec<(String, Vec<SearchResult>)>,
    /// Engines that responded successfully, including empty result sets.
    succeeded: usize,
    /// Names of engines that failed, in spawn order.
    failed_names: Vec<String>,
}

/// Maximum length, in characters, of the most recent engine error kept in
/// [`EngineStats`].
const MAX_LAST_ERROR_CHARS: usize = 200;

/// Snapshot of the per-engine counters reported by the admin page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineStat {
    pub name: String,
    pub successes: u64,
    pub failures: u64,
    pub last_error: Option<String>,
}

/// Per-engine counters without the name (the name is the map key).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct EngineStatEntry {
    successes: u64,
    failures: u64,
    last_error: Option<String>,
}

/// Thread-safe per-engine success/failure counters shared between the
/// [`Aggregator`], the MCP server (`AppServer`) and the admin page.
#[derive(Debug, Default)]
pub struct EngineStats {
    inner: Mutex<HashMap<String, EngineStatEntry>>,
}

impl EngineStats {
    /// Create an empty statistics store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, EngineStatEntry>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Record one successful engine response (even an empty result set is a
    /// success).
    pub fn record_success(&self, name: &str) {
        let mut inner = self.lock();
        inner.entry(name.to_string()).or_default().successes += 1;
    }

    /// Record one failed engine response, keeping only the first
    /// [`MAX_LAST_ERROR_CHARS`] characters of the error message.
    pub fn record_failure(&self, name: &str, error: &str) {
        let short: String = error.chars().take(MAX_LAST_ERROR_CHARS).collect();
        let mut inner = self.lock();
        let entry = inner.entry(name.to_string()).or_default();
        entry.failures += 1;
        entry.last_error = Some(short);
    }

    /// Snapshot for one engine, or `None` when it was never recorded.
    pub fn get(&self, name: &str) -> Option<EngineStat> {
        let inner = self.lock();
        inner.get(name).map(|entry| EngineStat {
            name: name.to_string(),
            successes: entry.successes,
            failures: entry.failures,
            last_error: entry.last_error.clone(),
        })
    }

    /// Snapshot of every recorded engine, sorted by name for stable output.
    pub fn snapshot(&self) -> Vec<EngineStat> {
        let inner = self.lock();
        let mut stats: Vec<EngineStat> = inner
            .iter()
            .map(|(name, entry)| EngineStat {
                name: name.clone(),
                successes: entry.successes,
                failures: entry.failures,
                last_error: entry.last_error.clone(),
            })
            .collect();
        stats.sort_by(|a, b| a.name.cmp(&b.name));
        stats
    }
}

/// Main aggregator: coordinates engines, applies RRF fusion, dedup, filters.
#[derive(Debug)]
pub struct Aggregator {
    registry: Arc<EngineRegistry>,
    circuit_breakers: HashMap<String, CircuitBreaker>,
    rate_limiter: Arc<TokenBucket>,
    options: AggregatorOptions,
    engine_stats: Arc<EngineStats>,
    /// Optional search-result cache, wired in by the server so repeated
    /// identical searches skip the fan-out entirely. `None` (the default
    /// for tests and direct construction) keeps the uncached behaviour.
    search_cache: Option<Arc<Cache>>,
}

impl Aggregator {
    /// Create a new aggregator with the given registry, rate limiter, health
    /// configuration (circuit-breaker cooldown + failure threshold) and
    /// default options. Per-request choices are passed to
    /// [`Aggregator::search_with_options`]; the stored `options` only serve
    /// the legacy [`Aggregator::search`] entry point.
    pub fn new(
        registry: Arc<EngineRegistry>,
        rate_limiter: Arc<TokenBucket>,
        health: &HealthConfig,
        options: AggregatorOptions,
    ) -> Self {
        let circuit_breakers = registry
            .iter()
            .map(|e| {
                (
                    e.name().to_string(),
                    CircuitBreaker::from_health_config(health),
                )
            })
            .collect();

        Self {
            registry,
            circuit_breakers,
            rate_limiter,
            options,
            engine_stats: Arc::new(EngineStats::new()),
            search_cache: None,
        }
    }

    /// Create a new aggregator recording per-engine outcomes into the shared
    /// `engine_stats` (used by the server and the admin page).
    pub fn new_with_engine_stats(
        registry: Arc<EngineRegistry>,
        rate_limiter: Arc<TokenBucket>,
        health: &HealthConfig,
        options: AggregatorOptions,
        engine_stats: Arc<EngineStats>,
    ) -> Self {
        let mut aggregator = Self::new(registry, rate_limiter, health, options);
        aggregator.engine_stats = engine_stats;
        aggregator
    }

    /// Shared per-engine statistics recorded by this aggregator.
    pub fn engine_stats(&self) -> Arc<EngineStats> {
        Arc::clone(&self.engine_stats)
    }

    /// Attach a search-result cache (builder style, so every existing
    /// constructor keeps its signature and uncached behaviour). The server
    /// wires the same `Cache` it uses for pages into its aggregator.
    pub fn with_search_cache(mut self, cache: Arc<Cache>) -> Self {
        self.search_cache = Some(cache);
        self
    }

    /// The circuit breaker for `engine`, if one was registered.
    pub fn circuit_breaker(&self, engine: &str) -> Option<&CircuitBreaker> {
        self.circuit_breakers.get(engine)
    }

    /// Snapshot of every circuit breaker, sorted by engine name:
    /// `(engine_name, state, consecutive_failures)`.
    pub fn circuit_snapshots(&self) -> Vec<(String, CircuitState, u32)> {
        let mut snapshots: Vec<(String, CircuitState, u32)> = self
            .circuit_breakers
            .iter()
            .map(|(name, breaker)| {
                let (state, consecutive_failures) = breaker.snapshot();
                (name.clone(), state, consecutive_failures)
            })
            .collect();
        snapshots.sort_by(|a, b| a.0.cmp(&b.0));
        snapshots
    }

    /// Create aggregator with custom circuit breaker cooldown (threshold
    /// kept at the historical default of 3). Prefer [`Aggregator::new`]
    /// with the real health configuration in production paths.
    pub fn with_cooldown(
        registry: Arc<EngineRegistry>,
        rate_limiter: Arc<TokenBucket>,
        options: AggregatorOptions,
        cooldown_seconds: u64,
    ) -> Self {
        let health = HealthConfig {
            engine_cooldown_seconds: cooldown_seconds,
            engine_failure_threshold: 3,
        };
        Self::new(registry, rate_limiter, &health, options)
    }

    /// Search using the options stored at construction time.
    ///
    /// Kept for backwards compatibility (research orchestration and tests);
    /// long-lived servers should prefer [`Aggregator::search_with_options`]
    /// so per-request choices never become aggregator state.
    pub async fn search(&self, query: &str) -> Result<Vec<SearchResult>, AppError> {
        self.search_with_options(query, &self.options).await
    }

    /// Deterministic key material for the search cache: every input that
    /// can change the result set — query, `max_results`, `rrf_k`,
    /// `dedup_threshold` (by exact bits, so 0.85 and a near-equal float can
    /// never collide), the whole filter set, freshness, decoy detection,
    /// and both rescue settings.
    ///
    /// `concurrency_limit` is deliberately excluded: it only bounds how
    /// many engine tasks run in parallel. Every engine is still queried
    /// with the same arguments and outcomes are reassembled in spawn
    /// order, so it cannot change the fused content.
    ///
    /// The material is passed as the `filters_hash` half of the cache's
    /// existing `hash_query(query, material)`, keeping one hashing path.
    fn search_cache_material(query: &str, options: &AggregatorOptions) -> String {
        let freshness_label = match options.freshness {
            None => "none",
            Some(Freshness::All) => "all",
            Some(Freshness::Today) => "today",
            Some(Freshness::ThisWeek) => "this_week",
            Some(Freshness::ThisMonth) => "this_month",
        };
        let filters_material = match &options.filters {
            None => "filters:none".to_string(),
            Some(filters) => {
                let mut categories: Vec<String> = filters
                    .categories
                    .as_ref()
                    .map(|categories| categories.iter().map(ToString::to_string).collect())
                    .unwrap_or_default();
                categories.sort();
                let mut include_domains = filters.include_domains.clone().unwrap_or_default();
                include_domains.sort();
                let mut exclude_domains = filters.exclude_domains.clone().unwrap_or_default();
                exclude_domains.sort();
                format!(
                    "categories=[{}]|include_domains=[{}]|exclude_domains=[{}]|include_text={:?}|exclude_text={:?}|freshness={:?}",
                    categories.join(","),
                    include_domains.join(","),
                    exclude_domains.join(","),
                    filters.include_text,
                    filters.exclude_text,
                    filters.freshness,
                )
            }
        };
        format!(
            "q={query}|max_results={}|rrf_k={}|dedup_bits={:016x}|{filters_material}|freshness={freshness_label}|decoy={}|rescue={}|rescue_max_engines={}",
            options.max_results,
            options.rrf_k,
            options.dedup_threshold.to_bits(),
            u8::from(options.enable_decoy_detection),
            u8::from(options.rescue_enabled),
            options.rescue_max_engines,
        )
    }

    /// Main search entry point with per-request options:
    /// fan-out → RRF → dedup → filters → decoy → rescue.
    ///
    /// The circuit breakers and rate limiter live on this (long-lived)
    /// aggregator and therefore persist across requests; `options` only
    /// governs this single call.
    ///
    /// If every attempted engine fails, or no engine may be attempted
    /// because every circuit breaker is open, this returns an
    /// [`AppError::EngineError`] naming the failed/unavailable engines
    /// instead of an empty `Ok`, so callers can tell "system down" apart
    /// from "no results". A partial failure with at least one successful
    /// engine (even one returning zero results) stays `Ok`, and results
    /// filtered down to empty still go through rescue as before.
    pub async fn search_with_options(
        &self,
        query: &str,
        options: &AggregatorOptions,
    ) -> Result<Vec<SearchResult>, AppError> {
        // 0. Search cache lookup, before any circuit-breaker decision or
        //    fan-out: a hit returns immediately without calling engines and
        //    without recording stats/CB activity for this round. A cache
        //    error (e.g. a corrupt stored row) degrades to a miss.
        let cache_material = self
            .search_cache
            .as_ref()
            .map(|_| Self::search_cache_material(query, options));
        if let (Some(cache), Some(material)) = (&self.search_cache, &cache_material) {
            match cache.get_search_async(query, material).await {
                Ok(Some(cached)) => return Ok(cached),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(error = %error, "search cache lookup failed; treating as miss");
                }
            }
        }

        let requested = requested_categories(options.filters.as_ref());
        if !requested.is_empty()
            && !self
                .registry
                .iter()
                .any(|engine| engine_matches_requested_categories(&engine.categories(), &requested))
        {
            let labels: Vec<String> = requested.iter().map(ToString::to_string).collect();
            return Err(AppError::EngineError {
                engine: "all engines".to_string(),
                message: format!(
                    "no search engines available for requested categories: {}",
                    labels.join(", ")
                ),
            });
        }

        // 1. Fan-out to all available engines (respecting circuit breakers).
        //    Purely async: each guard decision is awaited in turn — no
        //    blocking executor inside the async runtime. The guard travels
        //    with the engine's job so a cancelled probe releases its slot.
        let mut engines_to_query: Vec<(Arc<dyn Engine>, Option<ProbeGuard>)> = Vec::new();
        let mut skipped_names: Vec<String> = Vec::new();
        for engine in self.registry.iter() {
            if !engine_matches_requested_categories(&engine.categories(), &requested) {
                continue;
            }
            let (allowed, guard) = match self.circuit_breakers.get(engine.name()) {
                Some(breaker) => match breaker.can_attempt_with_guard().await {
                    Some(guard) => (true, Some(guard)),
                    None => (false, None),
                },
                None => (true, None),
            };
            if allowed {
                engines_to_query.push((Arc::clone(engine), guard));
            } else {
                skipped_names.push(engine.name().to_string());
            }
        }
        let primary_names: Vec<String> = engines_to_query
            .iter()
            .map(|(engine, _)| engine.name().to_string())
            .collect();

        if engines_to_query.is_empty() {
            let message = if skipped_names.is_empty() {
                "no search engines available: engine registry is empty".to_string()
            } else {
                format!(
                    "all search engines unavailable: circuit breakers open for {}",
                    skipped_names.join(", ")
                )
            };
            return Err(AppError::EngineError {
                engine: "all engines".to_string(),
                message,
            });
        }

        let outcome = self
            .fan_out_and_collect(query, engines_to_query, options)
            .await?;

        // Every attempted engine failed: surface a named error instead of
        // an empty Ok, and do not enter rescue (nothing succeeded to fall
        // back from). Partial success — even with empty results from the
        // successful engines — continues through the pipeline below.
        if outcome.succeeded == 0 && !outcome.failed_names.is_empty() {
            return Err(AppError::EngineError {
                engine: "all engines".to_string(),
                message: format!(
                    "all {} attempted search engines failed: {}",
                    outcome.failed_names.len(),
                    outcome.failed_names.join(", ")
                ),
            });
        }

        // 2. Apply RRF fusion. The raw per-engine results are cloned first
        //    so the relaxed rescue pass (step 7) can re-run the pipeline on
        //    the same raw set without calling any engine again.
        let raw_results = outcome.results;
        let mut fused = Self::apply_rrf(raw_results.clone(), options.rrf_k);

        // 3. Deduplicate
        fused = Self::deduplicate(fused, options.dedup_threshold);

        // 4. Apply filters
        if let Some(filters) = &options.filters {
            fused = Self::apply_filters(fused, filters);
        }

        // Apply freshness if set in options (overrides filters.freshness)
        if let Some(freshness) = options.freshness {
            fused = Self::apply_freshness(fused, freshness);
        }

        // 5. Decoy detection
        if options.enable_decoy_detection {
            fused = Self::detect_decoy(fused, query);
        }

        // 6. Truncate to max_results
        fused.truncate(options.max_results);

        // 7. Rescue if empty, in two stages:
        //    a. Relaxed pass: when engines returned raw results but the
        //       filters/freshness above emptied the fused list, re-run the
        //       pipeline on the same raw results with no filters and no
        //       freshness override (dedup/RRF/decoy/truncate unchanged).
        //       No engine is called again. Raw-empty results skip this
        //       stage entirely and go straight to the fallback rescue.
        //    b. Fallback engines not used in the primary fan-out (the
        //       historical rescue), only when the relaxed pass is still
        //       empty. With `rescue_enabled` off neither stage runs.
        if fused.is_empty() && options.rescue_enabled {
            if !raw_results.is_empty() {
                let mut relaxed = Self::apply_rrf(raw_results, options.rrf_k);
                relaxed = Self::deduplicate(relaxed, options.dedup_threshold);
                if options.enable_decoy_detection {
                    relaxed = Self::detect_decoy(relaxed, query);
                }
                relaxed.truncate(options.max_results);
                fused = relaxed;
            }
            if fused.is_empty() {
                let rescue_results = self.rescue_if_empty(query, &primary_names, options).await?;
                if !rescue_results.is_empty() {
                    // Merge rescue results and re-apply dedup/filters
                    fused.extend(rescue_results);
                    fused = Self::deduplicate(fused, options.dedup_threshold);
                    if let Some(filters) = &options.filters {
                        fused = Self::apply_filters(fused, filters);
                    }
                    if let Some(freshness) = options.freshness {
                        fused = Self::apply_freshness(fused, freshness);
                    }
                    fused.truncate(options.max_results);
                }
            }
        }

        // Store only this final Ok outcome (post pipeline + rescue). The
        // all-engines-failed and no-engines-available errors return above
        // and never reach the cache. An empty Ok is a real answer from
        // successful engines, so it is cached like any other result. A
        // store failure must not fail the search either.
        if let (Some(cache), Some(material)) = (&self.search_cache, &cache_material) {
            if let Err(error) = cache.put_search_async(query, material, &fused).await {
                tracing::warn!(error = %error, "search cache store failed; continuing without caching");
            }
        }

        Ok(fused)
    }

    /// Fan-out to engines and collect results, updating circuit breakers.
    ///
    /// The outcome distinguishes "at least one engine succeeded (possibly
    /// with zero results)" from "every attempted engine failed", which the
    /// primary path needs to decide between `Ok` and an all-engines-failed
    /// error. Successful-but-empty engines count as successes but
    /// contribute no entries to `results`, as before.
    async fn fan_out_and_collect(
        &self,
        query: &str,
        engines: Vec<(Arc<dyn Engine>, Option<ProbeGuard>)>,
        options: &AggregatorOptions,
    ) -> Result<FanOutOutcome, AppError> {
        let filters = options.filters.as_ref();
        let max_results = options.max_results;
        let concurrency_limit = options.concurrency_limit.max(1);
        let semaphore = Arc::new(Semaphore::new(concurrency_limit));

        let mut futures: FuturesUnordered<_> = FuturesUnordered::new();
        for (index, (engine, guard)) in engines.into_iter().enumerate() {
            let query = query.to_string();
            let filters = filters.cloned();
            let fallback_name = engine.name().to_string();
            let semaphore = Arc::clone(&semaphore);
            let rate_limiter = Arc::clone(&self.rate_limiter);

            // The probe guard moves into the engine task and comes back
            // with its outcome, so the slot stays held for the whole call
            // and is released by recording (or by dropping if cancelled).
            let handle = tokio::spawn(async move {
                let name = engine.name().to_string();
                rate_limiter.acquire(&name).await;
                let _permit = match semaphore.acquire_owned().await {
                    Ok(permit) => permit,
                    Err(e) => {
                        return (
                            index,
                            name.clone(),
                            Err(AppError::EngineError {
                                engine: name,
                                message: format!("concurrency semaphore closed: {e}"),
                            }),
                            guard,
                        );
                    }
                };
                let result = engine.search(&query, max_results, filters.as_ref()).await;
                (index, name, result, guard)
            });

            futures.push(async move {
                match handle.await {
                    Ok(v) => v,
                    Err(_) => (
                        index,
                        fallback_name.clone(),
                        Err(AppError::EngineError {
                            engine: fallback_name,
                            message: "engine task failed".to_string(),
                        }),
                        // A panicked task dropped its guard on the way out,
                        // which already released any claimed probe slot.
                        None,
                    ),
                }
            });
        }

        let mut ok_results: Vec<(usize, String, Vec<SearchResult>)> = Vec::new();
        let mut failures: Vec<(usize, String)> = Vec::new();
        let mut succeeded: usize = 0;
        while let Some((index, name, result, guard)) = futures.next().await {
            match result {
                Ok(results) => {
                    succeeded += 1;
                    self.engine_stats.record_success(&name);
                    if let Some(guard) = guard {
                        guard.record_success().await;
                    }
                    if !results.is_empty() {
                        ok_results.push((index, name, results));
                    }
                }
                Err(error) => {
                    self.engine_stats.record_failure(&name, &error.to_string());
                    if let Some(guard) = guard {
                        let _ = guard.record_failure().await;
                    }
                    failures.push((index, name));
                }
            }
        }

        ok_results.sort_by_key(|(index, _, _)| *index);
        failures.sort_by_key(|(index, _)| *index);
        Ok(FanOutOutcome {
            results: ok_results
                .into_iter()
                .map(|(_, name, results)| (name, results))
                .collect(),
            succeeded,
            failed_names: failures.into_iter().map(|(_, name)| name).collect(),
        })
    }

    /// Reciprocal Rank Fusion (RRF) to merge results from multiple engines.
    /// Formula: score = sum(1 / (k + rank)) for each engine where result appears.
    pub fn apply_rrf(results: Vec<(String, Vec<SearchResult>)>, k: u32) -> Vec<SearchResult> {
        use std::collections::hash_map::Entry;

        #[derive(Debug)]
        struct ScoredResult {
            result: SearchResult,
            score: f64,
            engines: Vec<String>,
        }

        let mut scores: HashMap<String, ScoredResult> = HashMap::new();

        for (engine_name, engine_results) in results {
            for (rank, mut result) in engine_results.into_iter().enumerate() {
                // Use normalised URL as the deduplication key
                let key = normalize_for_dedup(&result.url);

                let rrf_score = 1.0 / (k as f64 + (rank + 1) as f64);

                match scores.entry(key) {
                    Entry::Occupied(mut entry) => {
                        let scored = entry.get_mut();
                        scored.score += rrf_score;
                        if !scored.engines.contains(&engine_name) {
                            scored.engines.push(engine_name.clone());
                        }
                        // Keep the best rank (lowest number) from any engine
                        if result.rank < scored.result.rank {
                            scored.result.rank = result.rank;
                        }
                    }
                    Entry::Vacant(entry) => {
                        result.engine = engine_name.clone();
                        entry.insert(ScoredResult {
                            result,
                            score: rrf_score,
                            engines: vec![engine_name.clone()],
                        });
                    }
                }
            }
        }

        // Sort by score descending, then by best rank ascending
        let mut sorted: Vec<ScoredResult> = scores.into_values().collect();
        sorted.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.result.rank.cmp(&b.result.rank))
        });

        // Assign new global ranks
        sorted
            .into_iter()
            .enumerate()
            .map(|(i, mut scored)| {
                scored.result.rank = i + 1;
                scored.result
            })
            .collect()
    }

    /// Fuzzy deduplication: remove near-duplicate results based on title similarity and URL.
    pub fn deduplicate(results: Vec<SearchResult>, threshold: f64) -> Vec<SearchResult> {
        let mut unique = Vec::new();

        for candidate in results {
            let is_dup = unique
                .iter()
                .any(|existing| is_near_duplicate(existing, &candidate, threshold));

            if !is_dup {
                unique.push(candidate);
            }
        }

        unique
    }

    /// Apply category, domain, text, and freshness filters.
    pub fn apply_filters(results: Vec<SearchResult>, filters: &SearchFilters) -> Vec<SearchResult> {
        results
            .into_iter()
            .filter(|r| matches_filters(r, filters))
            .collect()
    }

    /// Apply freshness filter independently (for options.freshness override).
    fn apply_freshness(results: Vec<SearchResult>, freshness: Freshness) -> Vec<SearchResult> {
        let label = match freshness {
            Freshness::Today => "วันนี้",
            Freshness::ThisWeek => "สัปดาห์นี้",
            Freshness::ThisMonth => "เดือนนี้",
            Freshness::All => return results,
        };

        results
            .into_iter()
            .filter(|r| {
                let filters = SearchFilters {
                    freshness: Some(label.to_string()),
                    ..Default::default()
                };
                matches_filters(r, &filters)
            })
            .collect()
    }

    /// Detect decoy-like results and **demote** them instead of removing
    /// them:
    /// - Results with empty or near-empty snippets (trimmed length < 20 bytes)
    /// - Results where title is excessively similar to the query (exact
    ///   match or near-exact), or contains the query as a substring in a
    ///   very short title
    ///
    /// Demoted results keep their relative order within their group but
    /// have their score multiplied by 0.1, after which the list is
    /// re-sorted (and ranks reassigned) before `max_results` truncation.
    /// `SearchResult` carries no fused score, so a monotone proxy of the
    /// RRF score — `1 / (60 + rank)` — is scaled; within either group the
    /// factor cancels out, preserving the group's relative order. Nothing
    /// is dropped here, so an official page whose title matches the query
    /// exactly (e.g. "Rust" from rust-lang.org) survives the pipeline.
    pub fn detect_decoy(results: Vec<SearchResult>, query: &str) -> Vec<SearchResult> {
        let query_lower = query.to_lowercase();

        let mut scored: Vec<(f64, usize, SearchResult)> = results
            .into_iter()
            .enumerate()
            .map(|(index, result)| {
                let base_score = 1.0 / (60.0 + result.rank.max(1) as f64);
                let score = if Self::is_decoy_like(&result, &query_lower) {
                    base_score * 0.1
                } else {
                    base_score
                };
                (score, index, result)
            })
            .collect();

        // Stable order by demoted score; original index breaks ties so
        // equal-ranked results keep their incoming relative order.
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });

        scored
            .into_iter()
            .enumerate()
            .map(|(i, (_, _, mut result))| {
                result.rank = i + 1;
                result
            })
            .collect()
    }

    /// Whether `result` matches a historical decoy condition for the
    /// already-lowercased `query_lower`. Used only to decide demotion.
    fn is_decoy_like(result: &SearchResult, query_lower: &str) -> bool {
        // Empty or very short snippet (byte length after trimming, as before)
        let snippet = result.snippet.trim();
        if snippet.is_empty() || snippet.len() < 20 {
            return true;
        }

        let title_lower = result.title.to_lowercase();
        // Title nearly identical to the query (decoy pages often do this)
        if title_similarity(&title_lower, query_lower) > 0.95 {
            return true;
        }

        // Title contains the query as an exact substring AND is very short
        title_lower.contains(query_lower) && title_lower.len() < query_lower.len() + 10
    }

    /// Rescue: if primary results are empty, try fallback engines not yet queried.
    async fn rescue_if_empty(
        &self,
        query: &str,
        primary_names: &[String],
        options: &AggregatorOptions,
    ) -> Result<Vec<SearchResult>, AppError> {
        let primary: std::collections::HashSet<&str> =
            primary_names.iter().map(String::as_str).collect();

        // Find fallback engines (engines in registry but not in primary),
        // awaiting each circuit-breaker guard decision in turn (purely
        // async); each guard then travels with its engine's job.
        let requested = requested_categories(options.filters.as_ref());
        let mut fallback_engines: Vec<(Arc<dyn Engine>, Option<ProbeGuard>)> = Vec::new();
        for engine in self.registry.iter() {
            if fallback_engines.len() >= options.rescue_max_engines {
                break;
            }
            if primary.contains(engine.name()) {
                continue;
            }
            if !engine_matches_requested_categories(&engine.categories(), &requested) {
                continue;
            }
            let (allowed, guard) = match self.circuit_breakers.get(engine.name()) {
                Some(breaker) => match breaker.can_attempt_with_guard().await {
                    Some(guard) => (true, Some(guard)),
                    None => (false, None),
                },
                None => (true, None),
            };
            if allowed {
                fallback_engines.push((Arc::clone(engine), guard));
            }
        }

        if fallback_engines.is_empty() {
            return Ok(Vec::new());
        }

        let outcome = self
            .fan_out_and_collect(query, fallback_engines, options)
            .await?;

        // Flatten and return. Rescue keeps its historical semantics:
        // failed fallback engines are recorded in stats/circuit breakers
        // by the fan-out but do not turn an otherwise empty rescue into an
        // error — the all-engines-failed error applies to the primary
        // fan-out only.
        Ok(outcome
            .results
            .into_iter()
            .flat_map(|(_, results)| results)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::categories::{SearchCategory, SearchFilters};
    use crate::engines::base::SearchResult;
    use crate::health::CircuitBreaker;
    use crate::ratelimit::TokenBucket;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct FakeEngine {
        name: String,
        result_count: usize,
        fail: bool,
        results: Vec<SearchResult>,
        delay: Duration,
        active: Option<Arc<AtomicUsize>>,
        max_active: Option<Arc<AtomicUsize>>,
        calls: Option<Arc<AtomicUsize>>,
        engine_categories: Vec<SearchCategory>,
    }

    impl FakeEngine {
        fn new(name: &str, result_count: usize) -> Self {
            Self {
                name: name.to_string(),
                result_count,
                fail: false,
                results: Vec::new(),
                delay: Duration::ZERO,
                active: None,
                max_active: None,
                calls: None,
                engine_categories: vec![SearchCategory::Web],
            }
        }

        fn with_call_counter(mut self, calls: Arc<AtomicUsize>) -> Self {
            self.calls = Some(calls);
            self
        }

        fn with_categories(mut self, categories: Vec<SearchCategory>) -> Self {
            self.engine_categories = categories;
            self
        }

        fn with_delay(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }

        fn with_shared_counters(
            mut self,
            active: Arc<AtomicUsize>,
            max_active: Arc<AtomicUsize>,
        ) -> Self {
            self.active = Some(active);
            self.max_active = Some(max_active);
            self
        }

        #[allow(dead_code)]
        fn with_results(mut self, results: Vec<SearchResult>) -> Self {
            self.results = results;
            self
        }

        fn failing(name: &str) -> Self {
            Self {
                name: name.to_string(),
                result_count: 0,
                fail: true,
                results: Vec::new(),
                delay: Duration::ZERO,
                active: None,
                max_active: None,
                calls: None,
                engine_categories: vec![SearchCategory::Web],
            }
        }
    }

    impl Engine for FakeEngine {
        fn name(&self) -> &str {
            &self.name
        }

        fn categories(&self) -> Vec<SearchCategory> {
            self.engine_categories.clone()
        }

        fn description(&self) -> &str {
            "offline fake engine for tests"
        }

        fn build_url(
            &self,
            query: &str,
            _max_results: usize,
            _filters: Option<&SearchFilters>,
        ) -> String {
            format!("https://fake.test/?q={query}")
        }

        fn parse(&self, _html: &str) -> Result<Vec<SearchResult>, AppError> {
            Ok(Vec::new())
        }

        fn search<'a>(
            &'a self,
            _query: &'a str,
            _max_results: usize,
            _filters: Option<&'a SearchFilters>,
        ) -> futures::future::BoxFuture<'a, Result<Vec<SearchResult>, AppError>> {
            Box::pin(async move {
                if let Some(calls) = &self.calls {
                    calls.fetch_add(1, Ordering::SeqCst);
                }
                if let Some(active) = &self.active {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    if let Some(max_active) = &self.max_active {
                        max_active.fetch_max(current, Ordering::SeqCst);
                    }
                }
                if !self.delay.is_zero() {
                    tokio::time::sleep(self.delay).await;
                }
                let result = if self.fail {
                    Err(AppError::EngineError {
                        engine: self.name.clone(),
                        message: "fake failure".to_string(),
                    })
                } else if !self.results.is_empty() {
                    Ok(self.results.clone())
                } else {
                    Ok((0..self.result_count)
                        .map(|i| SearchResult {
                            title: format!("{} result {i}", self.name),
                            url: format!("https://fake.test/{}/{}", self.name, i),
                            snippet: format!(
                                "This is a snippet for {} result number {i} with enough content",
                                self.name
                            ),
                            engine: self.name.clone(),
                            rank: i + 1,
                            category: Some(SearchCategory::Web),
                            published: None,
                        })
                        .collect())
                };
                if let Some(active) = &self.active {
                    active.fetch_sub(1, Ordering::SeqCst);
                }
                result
            })
        }
    }

    /// Fake engine whose `search` runs a real `parse` over a truncated JSON
    /// payload and propagates the failure with `?`, exactly like a real
    /// engine (TASK-061): the aggregator must record it as a failure, not
    /// as a successful empty result.
    struct ParseFailEngine;

    impl Engine for ParseFailEngine {
        fn name(&self) -> &str {
            "parsefail"
        }

        fn categories(&self) -> Vec<SearchCategory> {
            vec![SearchCategory::Web]
        }

        fn description(&self) -> &str {
            "offline fake engine whose parse always fails"
        }

        fn build_url(
            &self,
            query: &str,
            _max_results: usize,
            _filters: Option<&SearchFilters>,
        ) -> String {
            format!("https://fake.test/?q={query}")
        }

        fn parse(&self, payload: &str) -> Result<Vec<SearchResult>, AppError> {
            serde_json::from_str::<serde_json::Value>(payload).map_err(|e| {
                AppError::EngineError {
                    engine: self.name().to_string(),
                    message: format!("invalid JSON: {e}"),
                }
            })?;
            Ok(Vec::new())
        }

        fn search<'a>(
            &'a self,
            _query: &'a str,
            _max_results: usize,
            _filters: Option<&'a SearchFilters>,
        ) -> futures::future::BoxFuture<'a, Result<Vec<SearchResult>, AppError>> {
            Box::pin(async move {
                // Truncated mid-array: `parse` must Err and `?` must carry
                // it out of `search` instead of returning Ok(empty).
                let results = self.parse("{\"results\":[")?;
                Ok(results)
            })
        }
    }

    fn make_result(
        engine: &str,
        idx: usize,
        title: &str,
        url: &str,
        snippet: &str,
    ) -> SearchResult {
        SearchResult {
            title: title.to_string(),
            url: url.to_string(),
            snippet: snippet.to_string(),
            engine: engine.to_string(),
            rank: idx + 1,
            category: Some(SearchCategory::Web),
            published: None,
        }
    }

    fn make_registry_with_engines(engines: Vec<Arc<dyn Engine>>) -> Arc<EngineRegistry> {
        let mut registry = EngineRegistry::new();
        for e in engines {
            registry.register(e);
        }
        Arc::new(registry)
    }

    fn test_health() -> HealthConfig {
        HealthConfig {
            engine_cooldown_seconds: 300,
            engine_failure_threshold: 3,
        }
    }

    fn make_aggregator(
        registry: Arc<EngineRegistry>,
        options: Option<AggregatorOptions>,
    ) -> Aggregator {
        let rate_limiter = Arc::new(TokenBucket::new(1000));
        Aggregator::new(
            registry,
            rate_limiter,
            &test_health(),
            options.unwrap_or_default(),
        )
    }

    #[tokio::test]
    async fn fan_out_respects_concurrency_limit_and_records_all_engines() {
        let delay = Duration::from_millis(60);
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let topics = [
            "Alpha gardening guide for beginners",
            "Beta quantum physics lecture notes",
            "Gamma traditional cooking recipes",
            "Delta mountain travel itinerary",
        ];
        let mut engines: Vec<Arc<dyn Engine>> = Vec::new();
        for (i, topic) in topics.iter().enumerate() {
            let engine_name = format!("e{i}");
            engines.push(Arc::new(
                FakeEngine::new(&engine_name, 1)
                    .with_results(vec![make_result(
                        &engine_name,
                        0,
                        topic,
                        &format!("https://fake.test/{engine_name}/0"),
                        "A sufficiently long and distinctive snippet for this fake result",
                    )])
                    .with_delay(delay)
                    .with_shared_counters(Arc::clone(&active), Arc::clone(&max_active)),
            ));
        }
        engines.push(Arc::new(
            FakeEngine::failing("bad")
                .with_delay(delay)
                .with_shared_counters(Arc::clone(&active), Arc::clone(&max_active)),
        ));
        let registry = make_registry_with_engines(engines);
        let stats = Arc::new(EngineStats::new());
        let agg = Aggregator::new_with_engine_stats(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );
        let options = AggregatorOptions {
            concurrency_limit: 2,
            ..Default::default()
        };

        let started = std::time::Instant::now();
        let results = agg
            .search_with_options("rust concurrency", &options)
            .await
            .unwrap();
        let elapsed = started.elapsed();

        let observed_max = max_active.load(Ordering::SeqCst);
        assert!(
            observed_max <= 2,
            "at most 2 engines may run at once, observed {observed_max}"
        );
        assert_eq!(observed_max, 2, "the limit should actually be reached");
        // Five engines at 60ms would take 300ms sequentially; with a limit
        // of 2 the ideal is three 60ms batches (~180ms). Keep the bound
        // loose so a slow CI runner does not flake.
        assert!(
            elapsed < Duration::from_millis(270),
            "fan-out should beat sequential time, elapsed {elapsed:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(120),
            "engines should actually delay, elapsed {elapsed:?}"
        );

        assert_eq!(results.len(), 4, "one fused result per successful engine");
        let mut result_engines: Vec<String> = results.iter().map(|r| r.engine.clone()).collect();
        result_engines.sort();
        assert_eq!(result_engines, vec!["e0", "e1", "e2", "e3"]);
        let mut urls: Vec<&str> = results.iter().map(|r| r.url.as_str()).collect();
        urls.sort();
        urls.dedup();
        assert_eq!(urls.len(), 4, "RRF must keep every engine result");

        for i in 0..4 {
            let stat = stats
                .get(&format!("e{i}"))
                .unwrap_or_else(|| panic!("stats missing for e{i}"));
            assert_eq!(stat.successes, 1, "e{i} successes");
            assert_eq!(stat.failures, 0, "e{i} failures");
        }
        let bad_stat = stats.get("bad").expect("stats missing for bad");
        assert_eq!(bad_stat.successes, 0);
        assert_eq!(bad_stat.failures, 1);
        assert!(
            bad_stat
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("fake failure")),
            "bad engine last_error: {:?}",
            bad_stat.last_error
        );

        let snapshots = agg.circuit_snapshots();
        assert_eq!(snapshots.len(), 5);
        for name in ["e0", "e1", "e2", "e3"] {
            let snap = snapshots
                .iter()
                .find(|(n, _, _)| n == name)
                .unwrap_or_else(|| panic!("circuit snapshot missing for {name}"));
            assert_eq!(snap.1, CircuitState::Closed, "{name} circuit state");
            assert_eq!(snap.2, 0, "{name} consecutive failures");
        }
        let bad_snap = snapshots
            .iter()
            .find(|(n, _, _)| n == "bad")
            .expect("circuit snapshot missing for bad");
        assert_eq!(bad_snap.1, CircuitState::Closed);
        assert_eq!(bad_snap.2, 1, "one failure must reach the circuit breaker");
    }

    #[tokio::test]
    async fn test_rrf_fusion_three_engines() {
        let registry = make_registry_with_engines(vec![
            Arc::new(FakeEngine::new("engine_a", 3)),
            Arc::new(FakeEngine::new("engine_b", 3)),
            Arc::new(FakeEngine::new("engine_c", 3)),
        ]);

        let agg = make_aggregator(registry, None);
        let results = agg.search("test query").await.unwrap();

        assert!(!results.is_empty());
        // All three engines return rank-1 results with identical RRF scores.
        // After RRF + dedup + decoy, at least one result should remain.
        let engines: Vec<&str> = results.iter().map(|r| r.engine.as_str()).collect();
        let allowed = ["engine_a", "engine_b", "engine_c"];
        assert!(
            engines.iter().all(|e| allowed.contains(e)),
            "unexpected engine in results: {engines:?}"
        );
        assert!(
            engines.contains(&"engine_a")
                || engines.contains(&"engine_b")
                || engines.contains(&"engine_c"),
            "no expected engine in results: {engines:?}"
        );
    }

    #[tokio::test]
    async fn test_rrf_fusion_different_orderings() {
        // Test RRF fusion with manually constructed results (bypassing FakeEngine)
        let results_a = vec![
            make_result(
                "engine_a",
                0,
                "Common Result",
                "https://common.com/1",
                "snippet a",
            ),
            make_result("engine_a", 1, "A Only", "https://a.com/2", "snippet a2"),
        ];
        let results_b = vec![
            make_result("engine_b", 0, "B Only", "https://b.com/1", "snippet b"),
            make_result(
                "engine_b",
                1,
                "Common Result",
                "https://common.com/1",
                "snippet b2",
            ),
        ];

        // Directly test the RRF fusion logic
        let fused = Aggregator::apply_rrf(
            vec![
                ("engine_a".to_string(), results_a),
                ("engine_b".to_string(), results_b),
            ],
            60,
        );

        assert!(!fused.is_empty());
        assert_eq!(fused[0].title, "Common Result");
        assert_eq!(fused[0].url, "https://common.com/1");
    }

    #[tokio::test]
    async fn test_dedup_removes_near_duplicates() {
        let results = vec![
            make_result("a", 0, "Rust Programming", "https://a.com/1", "snippet"),
            make_result(
                "b",
                0,
                "Rust Programming Lang",
                "https://a.com/2",
                "snippet",
            ),
            make_result("c", 0, "Python Tutorial", "https://c.com/1", "snippet"),
        ];

        let deduped = Aggregator::deduplicate(results, 0.85);
        assert_eq!(deduped.len(), 2);
        assert!(deduped.iter().any(|r| r.title == "Rust Programming"));
        assert!(deduped.iter().any(|r| r.title == "Python Tutorial"));
    }

    #[tokio::test]
    async fn test_dedup_same_url_different_engines() {
        let results = vec![
            make_result("a", 0, "Title A", "https://example.com/1", "snippet"),
            make_result("b", 0, "Title B", "https://example.com/1", "snippet"),
        ];

        let deduped = Aggregator::deduplicate(results, 0.85);
        assert_eq!(deduped.len(), 1);
    }

    #[tokio::test]
    async fn test_apply_filters_category() {
        let mut results = vec![
            make_result("a", 0, "Web Result", "https://a.com/1", "snippet"),
            make_result("b", 0, "News Result", "https://b.com/1", "snippet"),
        ];
        // Set category to News for the second result
        results[1].category = Some(SearchCategory::News);

        let filters = SearchFilters {
            categories: Some(vec![SearchCategory::News]),
            ..Default::default()
        };

        let filtered = Aggregator::apply_filters(results, &filters);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].title, "News Result");
    }

    #[tokio::test]
    async fn test_apply_filters_domain_include() {
        let results = vec![
            make_result("a", 0, "Rust Site", "https://rust-lang.org/1", "snippet"),
            make_result("b", 0, "Other Site", "https://example.com/1", "snippet"),
        ];

        let filters = SearchFilters {
            include_domains: Some(vec!["rust-lang.org".to_string()]),
            ..Default::default()
        };

        let filtered = Aggregator::apply_filters(results, &filters);
        assert_eq!(filtered.len(), 1);
        assert!(filtered[0].url.contains("rust-lang.org"));
    }

    #[tokio::test]
    async fn test_apply_filters_domain_exclude() {
        let results = vec![
            make_result("a", 0, "Rust Site", "https://rust-lang.org/1", "snippet"),
            make_result("b", 0, "Other Site", "https://example.com/1", "snippet"),
        ];

        let filters = SearchFilters {
            exclude_domains: Some(vec!["rust-lang.org".to_string()]),
            ..Default::default()
        };

        let filtered = Aggregator::apply_filters(results, &filters);
        assert_eq!(filtered.len(), 1);
        assert!(filtered[0].url.contains("example.com"));
    }

    #[tokio::test]
    async fn test_apply_filters_text_include() {
        let results = vec![
            make_result("a", 0, "Rust Programming", "https://a.com/1", "Learn Rust"),
            make_result("b", 0, "Python Tutorial", "https://b.com/1", "Learn Python"),
        ];

        let filters = SearchFilters {
            include_text: Some("Rust".to_string()),
            ..Default::default()
        };

        let filtered = Aggregator::apply_filters(results, &filters);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].title, "Rust Programming");
    }

    #[tokio::test]
    async fn test_apply_filters_text_exclude() {
        let results = vec![
            make_result("a", 0, "Rust Programming", "https://a.com/1", "Learn Rust"),
            make_result("b", 0, "Python Tutorial", "https://b.com/1", "Learn Python"),
        ];

        let filters = SearchFilters {
            exclude_text: Some("Rust".to_string()),
            ..Default::default()
        };

        let filtered = Aggregator::apply_filters(results, &filters);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].title, "Python Tutorial");
    }

    #[tokio::test]
    async fn test_apply_filters_freshness() {
        use chrono::{Duration, Utc};

        let recent = make_result("a", 0, "Recent", "https://a.com/1", "snippet");
        let mut recent_r = recent.clone();
        recent_r.published = Some(Utc::now() - Duration::hours(2));

        let old = make_result("b", 0, "Old", "https://b.com/1", "snippet");
        let mut old_r = old.clone();
        old_r.published = Some(Utc::now() - Duration::days(30));

        let results = vec![recent_r, old_r];

        let filters = SearchFilters {
            freshness: Some("วันนี้".to_string()),
            ..Default::default()
        };

        let filtered = Aggregator::apply_filters(results, &filters);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].title, "Recent");
    }

    #[tokio::test]
    async fn test_detect_decoy_empty_snippet() {
        let results = vec![
            make_result(
                "a",
                0,
                "Good Result",
                "https://a.com/1",
                "This is a good snippet with enough content",
            ),
            make_result("b", 1, "Bad Result", "https://b.com/1", ""),
            make_result("c", 2, "Short Snippet", "https://c.com/1", "Hi"),
        ];

        // Decoy demotion, not removal: everything survives, the
        // empty/short-snippet results sink below the good one and keep
        // their relative order among themselves.
        let demoted = Aggregator::detect_decoy(results, "test query");
        assert_eq!(demoted.len(), 3);
        assert_eq!(demoted[0].title, "Good Result");
        assert_eq!(demoted[1].title, "Bad Result");
        assert_eq!(demoted[2].title, "Short Snippet");
        assert_eq!(
            demoted.iter().map(|r| r.rank).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[tokio::test]
    async fn test_detect_decoy_title_matches_query() {
        let results = vec![
            make_result(
                "a",
                0,
                "Test Query",
                "https://a.com/1",
                "Good snippet here with enough content",
            ),
            make_result(
                "b",
                1,
                "Different Title",
                "https://b.com/1",
                "Good snippet here with enough content",
            ),
        ];

        // The exact-title result is demoted, not dropped.
        let demoted = Aggregator::detect_decoy(results, "test query");
        assert_eq!(demoted.len(), 2);
        assert_eq!(demoted[0].title, "Different Title");
        assert_eq!(demoted[1].title, "Test Query");
    }

    #[tokio::test]
    async fn test_detect_decoy_official_exact_title_survives() {
        // Official page: title is exactly the query, snippet is normal.
        let results = vec![
            make_result(
                "a",
                0,
                "Rust",
                "https://rust-lang.org/",
                "The Rust programming language empowers everyone to build reliable software",
            ),
            make_result(
                "b",
                1,
                "Rust tutorial for beginners",
                "https://example-b.com/rust",
                "A friendly tutorial covering ownership and borrowing basics",
            ),
        ];

        let demoted = Aggregator::detect_decoy(results, "rust");
        assert_eq!(demoted.len(), 2);
        assert!(
            demoted.iter().any(|r| r.url == "https://rust-lang.org/"),
            "official exact-title result must survive demotion: {:?}",
            demoted.iter().map(|r| r.url.as_str()).collect::<Vec<_>>()
        );
        // Demoted below the non-decoy result, but still present.
        assert_eq!(demoted[0].url, "https://example-b.com/rust");
        assert_eq!(demoted[1].url, "https://rust-lang.org/");
    }

    #[tokio::test]
    async fn test_decoy_detection_disabled_keeps_original_order() {
        let official = make_result(
            "only",
            0,
            "Rust",
            "https://rust-lang.org/",
            "The Rust programming language empowers everyone to build reliable software",
        );
        let other = make_result(
            "only",
            1,
            "Rust tutorial for beginners",
            "https://example-b.com/rust",
            "A friendly tutorial covering ownership and borrowing basics",
        );
        let registry = make_registry_with_engines(vec![Arc::new(
            FakeEngine::new("only", 0).with_results(vec![official, other]),
        )]);
        let agg = make_aggregator(registry, None);

        let enabled = AggregatorOptions {
            enable_decoy_detection: true,
            ..Default::default()
        };
        let demoted = agg.search_with_options("rust", &enabled).await.unwrap();
        assert_eq!(demoted.len(), 2);
        assert_eq!(demoted[0].url, "https://example-b.com/rust");
        assert_eq!(demoted[1].url, "https://rust-lang.org/");

        let disabled = AggregatorOptions {
            enable_decoy_detection: false,
            ..Default::default()
        };
        let original = agg.search_with_options("rust", &disabled).await.unwrap();
        assert_eq!(original.len(), 2);
        assert_eq!(
            original[0].url, "https://rust-lang.org/",
            "with decoy detection disabled the original RRF order is kept"
        );
        assert_eq!(original[1].url, "https://example-b.com/rust");
    }

    #[tokio::test]
    async fn test_circuit_breaker_skips_failing_engine() {
        let mut registry = EngineRegistry::new();
        registry.register(Arc::new(FakeEngine::new("good", 2)));
        registry.register(Arc::new(FakeEngine::failing("bad")));
        registry.register(Arc::new(FakeEngine::new("also_good", 1)));
        let registry = Arc::new(registry);

        let rate_limiter = Arc::new(TokenBucket::new(1000));
        let mut agg = Aggregator::new(
            registry,
            rate_limiter,
            &test_health(),
            AggregatorOptions::default(),
        );

        // Manually open circuit breaker for "bad"
        if let Some(cb) = agg.circuit_breakers.get_mut("bad") {
            for _ in 0..3 {
                cb.record_failure().await;
            }
        }

        let results = agg.search("test").await.unwrap();

        let engines: Vec<&str> = results.iter().map(|r| r.engine.as_str()).collect();
        assert!(engines.contains(&"good"));
        assert!(engines.contains(&"also_good"));
        assert!(!engines.contains(&"bad"));
    }

    #[tokio::test]
    async fn test_search_all_engines_failed_returns_named_error() {
        let registry = make_registry_with_engines(vec![
            Arc::new(FakeEngine::failing("bad_a")),
            Arc::new(FakeEngine::failing("bad_b")),
        ]);
        let stats = Arc::new(EngineStats::new());
        let agg = Aggregator::new_with_engine_stats(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );

        let result = agg.search("test query").await;
        assert!(
            result.is_err(),
            "all-engines-failed must be Err, not Ok empty"
        );
        match result.err().unwrap() {
            AppError::EngineError { message, .. } => {
                assert!(message.contains("bad_a"), "missing engine name: {message}");
                assert!(message.contains("bad_b"), "missing engine name: {message}");
                assert!(
                    message.contains("all"),
                    "message should say all engines failed: {message}"
                );
            }
            other => panic!("expected EngineError, got {other:?}"),
        }

        // Failures were still recorded before the error surfaced.
        for name in ["bad_a", "bad_b"] {
            let stat = stats.get(name).expect("failure recorded");
            assert_eq!(stat.failures, 1, "{name} failures");
            assert_eq!(stat.successes, 0, "{name} successes");
        }
    }

    #[tokio::test]
    async fn test_search_success_empty_plus_failure_is_ok_empty() {
        let registry = make_registry_with_engines(vec![
            Arc::new(FakeEngine::new("empty_ok", 0)),
            Arc::new(FakeEngine::failing("bad")),
        ]);
        let stats = Arc::new(EngineStats::new());
        let agg = Aggregator::new_with_engine_stats(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );

        // One engine succeeded (with zero results): still Ok, not an error.
        let results = agg.search("test query").await.unwrap();
        assert!(results.is_empty());
        assert_eq!(stats.get("empty_ok").expect("recorded").successes, 1);
        assert_eq!(stats.get("bad").expect("recorded").failures, 1);
    }

    #[tokio::test]
    async fn test_search_all_circuits_open_returns_unavailable_error() {
        let registry = make_registry_with_engines(vec![
            Arc::new(FakeEngine::new("e_a", 1)),
            Arc::new(FakeEngine::new("e_b", 1)),
        ]);
        let stats = Arc::new(EngineStats::new());
        let mut agg = Aggregator::new_with_engine_stats(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );

        for name in ["e_a", "e_b"] {
            if let Some(cb) = agg.circuit_breakers.get_mut(name) {
                for _ in 0..3 {
                    cb.record_failure().await;
                }
            }
        }

        let result = agg.search("test query").await;
        assert!(result.is_err(), "all circuits open must be Err");
        match result.err().unwrap() {
            AppError::EngineError { message, .. } => {
                assert!(
                    message.contains("unavailable"),
                    "message should say unavailable: {message}"
                );
                assert!(
                    message.contains("circuit"),
                    "message should mention circuit breakers: {message}"
                );
                assert!(message.contains("e_a"), "missing engine name: {message}");
                assert!(message.contains("e_b"), "missing engine name: {message}");
            }
            other => panic!("expected EngineError, got {other:?}"),
        }

        // No engine was attempted while every circuit was open.
        assert!(stats.get("e_a").is_none());
        assert!(stats.get("e_b").is_none());
    }

    #[tokio::test]
    async fn test_search_partial_failure_with_results_ok_and_stats_cb() {
        let registry = make_registry_with_engines(vec![
            Arc::new(FakeEngine::new("good", 2)),
            Arc::new(FakeEngine::failing("bad")),
        ]);
        let stats = Arc::new(EngineStats::new());
        let agg = Aggregator::new_with_engine_stats(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );

        let results = agg.search("test query").await.unwrap();
        assert!(!results.is_empty(), "partial success must return results");
        assert!(results.iter().all(|r| r.engine == "good"));

        assert_eq!(stats.get("good").expect("good recorded").successes, 1);
        let bad = stats.get("bad").expect("bad recorded");
        assert_eq!(bad.failures, 1);
        assert!(
            bad.last_error
                .as_deref()
                .is_some_and(|msg| msg.contains("fake failure")),
            "bad last_error: {:?}",
            bad.last_error
        );

        let snapshots = agg.circuit_snapshots();
        let bad_snap = snapshots
            .iter()
            .find(|(name, _, _)| name == "bad")
            .expect("bad breaker snapshot");
        assert_eq!(bad_snap.1, CircuitState::Closed);
        assert_eq!(bad_snap.2, 1, "one failure must reach the circuit breaker");
    }

    #[tokio::test]
    async fn test_search_parse_failure_recorded_in_stats_and_circuit_breaker() {
        // TASK-061 mandatory: an engine whose parse fails (malformed JSON
        // propagated out of search via `?`) is recorded as a failure in
        // stats and counted by its circuit breaker — never a silent
        // successful-empty.
        let registry = make_registry_with_engines(vec![
            Arc::new(FakeEngine::new("good", 2)),
            Arc::new(ParseFailEngine),
        ]);
        let stats = Arc::new(EngineStats::new());
        let agg = Aggregator::new_with_engine_stats(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );

        let results = agg.search("test query").await.unwrap();
        assert!(!results.is_empty(), "partial success must return results");
        assert!(results.iter().all(|r| r.engine == "good"));

        assert_eq!(stats.get("good").expect("good recorded").successes, 1);
        let failed = stats.get("parsefail").expect("parsefail recorded");
        assert_eq!(failed.failures, 1);
        assert_eq!(failed.successes, 0);
        assert!(
            failed
                .last_error
                .as_deref()
                .is_some_and(|msg| msg.contains("invalid JSON")),
            "parsefail last_error: {:?}",
            failed.last_error
        );

        let snapshots = agg.circuit_snapshots();
        let snap = snapshots
            .iter()
            .find(|(name, _, _)| name == "parsefail")
            .expect("parsefail breaker snapshot");
        assert_eq!(snap.1, CircuitState::Closed);
        assert_eq!(snap.2, 1, "parse failure must reach the circuit breaker");
    }

    #[tokio::test]
    async fn test_rescue_if_empty() {
        // Test rescue logic directly by calling rescue_if_empty method
        // (bypassing FakeEngine with_results issue)

        let primary_a = FakeEngine::new("primary_a", 0);
        let primary_b = FakeEngine::new("primary_b", 0);

        // Create a registry with primary engines only
        let mut primary_registry = EngineRegistry::new();
        primary_registry.register(Arc::new(primary_a));
        primary_registry.register(Arc::new(primary_b));

        // Create a full registry with fallback engine
        let fallback = FakeEngine::new("fallback", 1); // result_count = 1
        let mut full_registry = EngineRegistry::new();
        full_registry.register(Arc::new(FakeEngine::new("primary_a", 0)));
        full_registry.register(Arc::new(FakeEngine::new("primary_b", 0)));
        full_registry.register(Arc::new(fallback));

        let rate_limiter = Arc::new(TokenBucket::new(1000));
        let options = AggregatorOptions {
            rescue_enabled: true,
            rescue_max_engines: 1,
            ..Default::default()
        };

        // Create aggregator with full registry (includes fallback)
        let agg = Aggregator::new(
            Arc::new(full_registry),
            rate_limiter,
            &test_health(),
            options,
        );

        // Test that when primary engines return empty, rescue finds fallback
        // Note: current architecture queries ALL engines in primary fan-out
        // so fallback is queried in primary phase, not rescue phase
        let results = agg.search("test").await.unwrap();

        // Fallback engine (result_count=1) returns 1 result in primary fan-out
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].engine, "fallback");
    }

    #[tokio::test]
    async fn test_rescue_disabled() {
        // Only primary engine in registry (returns 0 results)
        // No fallback engines registered
        let primary_a = FakeEngine::new("primary_a", 0);

        let mut registry = EngineRegistry::new();
        registry.register(Arc::new(primary_a));
        let registry = Arc::new(registry);

        let rate_limiter = Arc::new(TokenBucket::new(1000));
        let options = AggregatorOptions {
            rescue_enabled: false,
            ..Default::default()
        };
        let agg = Aggregator::new(registry, rate_limiter, &test_health(), options);

        let results = agg.search("test").await.unwrap();

        assert!(results.is_empty());
    }

    #[test]
    fn test_apply_rrf_empty_input() {
        let results = Aggregator::apply_rrf(vec![], 60);
        assert!(results.is_empty());
    }

    #[test]
    fn test_deduplicate_empty_input() {
        let results = Aggregator::deduplicate(vec![], 0.85);
        assert!(results.is_empty());
    }

    #[test]
    fn test_apply_filters_empty_input() {
        let results = Aggregator::apply_filters(vec![], &SearchFilters::default());
        assert!(results.is_empty());
    }

    #[test]
    fn test_detect_decoy_empty_input() {
        let results = Aggregator::detect_decoy(vec![], "query");
        assert!(results.is_empty());
    }

    #[test]
    fn test_engine_stats_record_success_and_failure() {
        let stats = EngineStats::new();
        assert!(stats.get("bing").is_none());

        stats.record_success("bing");
        stats.record_success("bing");
        stats.record_success("mojeek");
        stats.record_failure("bing", "boom");

        let bing = stats.get("bing").expect("bing recorded");
        assert_eq!(bing.name, "bing");
        assert_eq!(bing.successes, 2);
        assert_eq!(bing.failures, 1);
        assert_eq!(bing.last_error.as_deref(), Some("boom"));

        let mojeek = stats.get("mojeek").expect("mojeek recorded");
        assert_eq!(mojeek.successes, 1);
        assert_eq!(mojeek.failures, 0);
        assert_eq!(mojeek.last_error, None);

        let snapshot = stats.snapshot();
        assert_eq!(
            snapshot.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["bing", "mojeek"]
        );
    }

    #[test]
    fn test_engine_stats_truncates_long_last_error() {
        let stats = EngineStats::new();
        let long = "x".repeat(500);
        stats.record_failure("bing", &long);
        let stat = stats.get("bing").expect("bing recorded");
        let last = stat.last_error.expect("last error kept");
        assert_eq!(last.chars().count(), MAX_LAST_ERROR_CHARS);
    }

    #[test]
    fn test_engine_stats_concurrent_recording() {
        let stats = Arc::new(EngineStats::new());
        let mut handles = Vec::new();
        for _ in 0..4 {
            let stats = Arc::clone(&stats);
            handles.push(std::thread::spawn(move || {
                for _ in 0..25 {
                    stats.record_success("bing");
                }
            }));
        }
        for handle in handles {
            handle.join().expect("worker thread");
        }
        assert_eq!(stats.get("bing").expect("bing recorded").successes, 100);
    }

    #[tokio::test]
    async fn test_aggregator_records_engine_stats_on_failure() {
        let registry = make_registry_with_engines(vec![
            Arc::new(FakeEngine::new("good", 2)),
            Arc::new(FakeEngine::failing("bad")),
            Arc::new(FakeEngine::new("empty", 0)),
        ]);
        let stats = Arc::new(EngineStats::new());
        let rate_limiter = Arc::new(TokenBucket::new(1000));
        let agg = Aggregator::new_with_engine_stats(
            registry,
            rate_limiter,
            &test_health(),
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );

        let results = agg.search("test query").await.unwrap();
        assert!(!results.is_empty());

        let good = stats.get("good").expect("good recorded");
        assert_eq!(good.successes, 1);
        assert_eq!(good.failures, 0);
        assert_eq!(good.last_error, None);

        let bad = stats.get("bad").expect("bad recorded");
        assert_eq!(bad.successes, 0);
        assert_eq!(bad.failures, 1);
        assert!(
            bad.last_error
                .as_deref()
                .is_some_and(|msg| msg.contains("fake failure")),
            "last_error: {:?}",
            bad.last_error
        );

        let empty = stats.get("empty").expect("empty recorded");
        assert_eq!(empty.successes, 1);
        assert_eq!(empty.failures, 0);
    }

    #[tokio::test]
    async fn test_same_aggregator_skips_open_engine_on_second_search() {
        let registry = make_registry_with_engines(vec![
            Arc::new(FakeEngine::new("good", 2)),
            Arc::new(FakeEngine::failing("bad")),
        ]);
        let stats = Arc::new(EngineStats::new());
        let rate_limiter = Arc::new(TokenBucket::new(1000));
        let health = HealthConfig {
            engine_cooldown_seconds: 300,
            engine_failure_threshold: 1,
        };
        let agg = Aggregator::new_with_engine_stats(
            registry,
            rate_limiter,
            &health,
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );

        let first = agg.search("test query").await.unwrap();
        let first_engines: Vec<&str> = first.iter().map(|r| r.engine.as_str()).collect();
        assert!(first_engines.contains(&"good"), "first: {first_engines:?}");
        assert!(!first_engines.contains(&"bad"), "first: {first_engines:?}");
        assert_eq!(stats.get("bad").expect("bad recorded").failures, 1);

        let snapshots = agg.circuit_snapshots();
        let bad = snapshots
            .iter()
            .find(|(name, _, _)| name == "bad")
            .expect("bad breaker snapshot");
        assert_eq!(bad.1, CircuitState::Open);
        assert_eq!(bad.2, 1);

        let second = agg
            .search_with_options("test query", &AggregatorOptions::default())
            .await
            .unwrap();
        let second_engines: Vec<&str> = second.iter().map(|r| r.engine.as_str()).collect();
        assert!(
            second_engines.contains(&"good"),
            "second: {second_engines:?}"
        );
        assert!(
            !second_engines.contains(&"bad"),
            "open circuit must skip bad without a new aggregator: {second_engines:?}"
        );
        assert_eq!(
            stats.get("bad").expect("bad recorded").failures,
            1,
            "bad must not be queried again while its circuit is open"
        );
    }

    fn test_search_cache(ttl_seconds: u64) -> (Arc<Cache>, tempfile::TempDir) {
        let temp = tempfile::TempDir::new().unwrap();
        let mut config = crate::config::AppConfig::default();
        config.cache.cache_dir = temp.path().to_path_buf();
        config.cache.cache_ttl_seconds = ttl_seconds;
        (Arc::new(Cache::new(&config).unwrap()), temp)
    }

    fn counting_setup(
        calls: Arc<AtomicUsize>,
        cache: Option<Arc<Cache>>,
    ) -> (Aggregator, Arc<EngineStats>) {
        let registry = make_registry_with_engines(vec![Arc::new(
            FakeEngine::new("counted", 2)
                .with_call_counter(calls)
                .with_categories(vec![SearchCategory::Web, SearchCategory::News]),
        )]);
        let stats = Arc::new(EngineStats::new());
        let agg = Aggregator::new_with_engine_stats(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );
        let agg = match cache {
            Some(cache) => agg.with_search_cache(cache),
            None => agg,
        };
        (agg, stats)
    }

    #[tokio::test]
    async fn test_search_cache_hit_skips_engine_stats_and_ignores_concurrency() {
        let (cache, _temp) = test_search_cache(3600);
        let calls = Arc::new(AtomicUsize::new(0));
        let (agg, stats) = counting_setup(Arc::clone(&calls), Some(cache));

        let first = agg
            .search_with_options("cache hit query", &AggregatorOptions::default())
            .await
            .unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Identical second search: cache hit, engine not called again, no
        // new stats recorded for the round.
        let second = agg
            .search_with_options("cache hit query", &AggregatorOptions::default())
            .await
            .unwrap();
        assert_eq!(second.len(), 2);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "hit must not call the engine"
        );
        assert_eq!(stats.get("counted").expect("recorded").successes, 1);

        // concurrency_limit is not key material (scheduling only), so a
        // different limit still hits.
        let other_concurrency = AggregatorOptions {
            concurrency_limit: 1,
            ..Default::default()
        };
        let third = agg
            .search_with_options("cache hit query", &other_concurrency)
            .await
            .unwrap();
        assert_eq!(third.len(), 2);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "changing only concurrency_limit must still hit"
        );
    }

    #[tokio::test]
    async fn test_search_cache_miss_on_max_results_and_filters() {
        let (cache, _temp) = test_search_cache(3600);
        let calls = Arc::new(AtomicUsize::new(0));
        let (agg, _stats) = counting_setup(Arc::clone(&calls), Some(cache));

        agg.search_with_options("miss query", &AggregatorOptions::default())
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let fewer = AggregatorOptions {
            max_results: 1,
            ..Default::default()
        };
        let one = agg.search_with_options("miss query", &fewer).await.unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "different max_results must miss"
        );

        let news_filter = AggregatorOptions {
            filters: Some(SearchFilters {
                categories: Some(vec![SearchCategory::News]),
                ..Default::default()
            }),
            ..Default::default()
        };
        agg.search_with_options("miss query", &news_filter)
            .await
            .unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "different filters must miss"
        );

        // The original key still hits afterwards.
        agg.search_with_options("miss query", &AggregatorOptions::default())
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn test_search_cache_expired_entry_misses() {
        // TTL 0: stored rows expire immediately (expires_at == now is not > now).
        let (cache, _temp) = test_search_cache(0);
        let calls = Arc::new(AtomicUsize::new(0));
        let (agg, _stats) = counting_setup(Arc::clone(&calls), Some(cache));

        agg.search_with_options("expired query", &AggregatorOptions::default())
            .await
            .unwrap();
        agg.search_with_options("expired query", &AggregatorOptions::default())
            .await
            .unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "expired cache entry must be a miss"
        );
    }

    #[tokio::test]
    async fn test_search_cache_corrupt_row_is_miss_not_failure() {
        let (cache, temp) = test_search_cache(3600);
        let calls = Arc::new(AtomicUsize::new(0));
        let (agg, _stats) = counting_setup(Arc::clone(&calls), Some(cache));

        agg.search_with_options("corrupt query", &AggregatorOptions::default())
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Corrupt the stored JSON directly; the next lookup errors inside
        // the cache and must degrade to a normal engine search.
        let db_path = temp.path().join("cache.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("UPDATE search_cache SET results_json = 'not json'", [])
            .unwrap();
        drop(conn);

        let results = agg
            .search_with_options("corrupt query", &AggregatorOptions::default())
            .await
            .expect("corrupt cache row must not fail the search");
        assert_eq!(results.len(), 2);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "corrupt row counts as a miss"
        );
    }

    #[tokio::test]
    async fn test_search_without_cache_and_all_failed_not_cached() {
        // No cache attached: behaviour is the historical uncached path.
        let calls = Arc::new(AtomicUsize::new(0));
        let (agg, _stats) = counting_setup(Arc::clone(&calls), None);
        agg.search_with_options("plain query", &AggregatorOptions::default())
            .await
            .unwrap();
        agg.search_with_options("plain query", &AggregatorOptions::default())
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // All-engines-failed errors must never be stored: with a cache
        // attached, the second identical search calls the engine again
        // instead of replaying the error.
        let (cache, _temp) = test_search_cache(3600);
        let fail_calls = Arc::new(AtomicUsize::new(0));
        let registry = make_registry_with_engines(vec![Arc::new(
            FakeEngine::failing("bad").with_call_counter(Arc::clone(&fail_calls)),
        )]);
        let agg = Aggregator::new(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
        )
        .with_search_cache(cache);
        assert!(
            agg.search_with_options("doomed query", &AggregatorOptions::default())
                .await
                .is_err()
        );
        assert!(
            agg.search_with_options("doomed query", &AggregatorOptions::default())
                .await
                .is_err()
        );
        assert_eq!(
            fail_calls.load(Ordering::SeqCst),
            2,
            "errors must not be cached"
        );
    }

    fn web_results(engine: &str, count: usize) -> Vec<SearchResult> {
        (0..count)
            .map(|i| {
                make_result(
                    engine,
                    i,
                    &format!("Distinctive {engine} topic number {i}"),
                    &format!("https://fake.test/{engine}/relaxed-{i}"),
                    "A sufficiently long and distinctive snippet for this result",
                )
            })
            .collect()
    }

    async fn relaxed_setup(
        primary_calls: Arc<AtomicUsize>,
        fallback_calls: Arc<AtomicUsize>,
    ) -> Aggregator {
        let registry = make_registry_with_engines(vec![
            Arc::new(
                FakeEngine::new("primary", 0)
                    .with_results(web_results("primary", 2))
                    .with_call_counter(primary_calls)
                    .with_categories(vec![SearchCategory::News]),
            ),
            Arc::new(
                FakeEngine::new("fallback", 0)
                    .with_results(web_results("fallback", 1))
                    .with_call_counter(fallback_calls)
                    .with_categories(vec![SearchCategory::News]),
            ),
        ]);
        let mut agg = Aggregator::new(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
        );
        // Keep the fallback out of the primary fan-out (open circuit) so
        // only the rescue stages can reach it.
        if let Some(cb) = agg.circuit_breakers.get_mut("fallback") {
            for _ in 0..3 {
                cb.record_failure().await;
            }
        }
        agg
    }

    fn news_only_options(rescue_enabled: bool) -> AggregatorOptions {
        AggregatorOptions {
            filters: Some(SearchFilters {
                categories: Some(vec![SearchCategory::News]),
                ..Default::default()
            }),
            rescue_enabled,
            rescue_max_engines: 1,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn test_relaxed_rescue_returns_raw_results_without_new_engine_calls() {
        let primary_calls = Arc::new(AtomicUsize::new(0));
        let fallback_calls = Arc::new(AtomicUsize::new(0));
        let agg = relaxed_setup(Arc::clone(&primary_calls), Arc::clone(&fallback_calls)).await;

        // Engines return Web results; the News filter empties the fused
        // list, so the relaxed pass must return the raw Web results.
        let results = agg
            .search_with_options("relaxed query", &news_only_options(true))
            .await
            .unwrap();
        assert_eq!(results.len(), 2, "relaxed pass returns the raw results");
        assert!(results.iter().all(|r| r.engine == "primary"));
        assert_eq!(
            primary_calls.load(Ordering::SeqCst),
            1,
            "no second engine round"
        );
        assert_eq!(
            fallback_calls.load(Ordering::SeqCst),
            0,
            "fallback rescue must not run when the relaxed pass succeeds"
        );
    }

    #[tokio::test]
    async fn test_relaxed_rescue_disabled_returns_empty() {
        let primary_calls = Arc::new(AtomicUsize::new(0));
        let fallback_calls = Arc::new(AtomicUsize::new(0));
        let agg = relaxed_setup(Arc::clone(&primary_calls), Arc::clone(&fallback_calls)).await;

        let results = agg
            .search_with_options("relaxed query", &news_only_options(false))
            .await
            .unwrap();
        assert!(
            results.is_empty(),
            "with rescue off both stages are skipped"
        );
        assert_eq!(primary_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn test_raw_empty_primary_enters_fallback_rescue() {
        let primary_calls = Arc::new(AtomicUsize::new(0));
        let fallback_calls = Arc::new(AtomicUsize::new(0));
        let primary: Arc<dyn Engine> =
            Arc::new(FakeEngine::new("primary", 0).with_call_counter(Arc::clone(&primary_calls)));
        let registry = make_registry_with_engines(vec![
            Arc::clone(&primary),
            Arc::new(
                FakeEngine::new("fallback", 0)
                    .with_results(web_results("fallback", 1))
                    .with_call_counter(Arc::clone(&fallback_calls))
                    .with_categories(vec![SearchCategory::News]),
            ),
        ]);
        let agg = Aggregator::new(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
        );

        // Raw primary results are empty, so the relaxed pass is skipped
        // and the historical fallback rescue runs.
        let rescued = agg
            .rescue_if_empty(
                "raw empty query",
                &["primary".to_string()],
                &news_only_options(true),
            )
            .await
            .unwrap();
        assert_eq!(rescued.len(), 1);
        assert_eq!(rescued[0].engine, "fallback");
        assert_eq!(primary_calls.load(Ordering::SeqCst), 0);
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_category_pushdown_queries_only_intersecting_engines() {
        let web_calls = Arc::new(AtomicUsize::new(0));
        let news_calls = Arc::new(AtomicUsize::new(0));
        let mut news_result = make_result(
            "newsby",
            0,
            "Distinctive news topic for pushdown",
            "https://fake.test/newsby/0",
            "A sufficiently long and distinctive snippet for this fake result",
        );
        news_result.category = Some(SearchCategory::News);
        let registry = make_registry_with_engines(vec![
            Arc::new(
                FakeEngine::new("webby", 0)
                    .with_results(web_results("webby", 1))
                    .with_call_counter(Arc::clone(&web_calls))
                    .with_categories(vec![SearchCategory::Web]),
            ),
            Arc::new(
                FakeEngine::new("newsby", 0)
                    .with_results(vec![news_result])
                    .with_call_counter(Arc::clone(&news_calls))
                    .with_categories(vec![SearchCategory::News]),
            ),
        ]);
        let stats = Arc::new(EngineStats::new());
        let agg = Aggregator::new_with_engine_stats(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );
        let options = AggregatorOptions {
            filters: Some(SearchFilters {
                categories: Some(vec![SearchCategory::News]),
                ..Default::default()
            }),
            rescue_enabled: false,
            ..Default::default()
        };

        let results = agg
            .search_with_options("pushdown query", &options)
            .await
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].engine, "newsby");
        assert_eq!(
            web_calls.load(Ordering::SeqCst),
            0,
            "web engine must not be called"
        );
        assert_eq!(news_calls.load(Ordering::SeqCst), 1);
        assert!(
            stats.get("webby").is_none(),
            "web engine must not be recorded"
        );
        assert_eq!(stats.get("newsby").expect("news recorded").successes, 1);
    }

    #[tokio::test]
    async fn test_category_pushdown_no_matching_engine_errors_before_fan_out() {
        let web_calls = Arc::new(AtomicUsize::new(0));
        let registry = make_registry_with_engines(vec![Arc::new(
            FakeEngine::new("webby", 1)
                .with_call_counter(Arc::clone(&web_calls))
                .with_categories(vec![SearchCategory::Web]),
        )]);
        let stats = Arc::new(EngineStats::new());
        let agg = Aggregator::new_with_engine_stats(
            registry,
            Arc::new(TokenBucket::new(1000)),
            &test_health(),
            AggregatorOptions::default(),
            Arc::clone(&stats),
        );
        let options = AggregatorOptions {
            filters: Some(SearchFilters {
                categories: Some(vec![SearchCategory::News]),
                ..Default::default()
            }),
            ..Default::default()
        };

        let result = agg.search_with_options("pushdown query", &options).await;
        match result {
            Err(AppError::EngineError { message, .. }) => {
                assert!(
                    message.contains("no search engines available for requested categories"),
                    "got: {message}"
                );
                assert!(message.contains("news"), "got: {message}");
            }
            other => panic!("expected EngineError, got {other:?}"),
        }
        assert_eq!(web_calls.load(Ordering::SeqCst), 0);
        assert!(stats.get("webby").is_none());
    }
}
