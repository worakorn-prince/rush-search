//! Offline ranking benchmark: deterministic synthetic scenarios run through
//! the real `Aggregator::search_with_options` pipeline (RRF fusion, dedup,
//! filters, decoy demotion, category pushdown, rescue) with fake engines
//! returning fixed results, plus parser-fixture and locale checks against
//! the fixtures already in `tests/fixtures/`.
//!
//! All relevance labels in this file are synthetic data defined here for
//! regression measurement only. They are not results from real engines.

use futures::future::BoxFuture;
use rush_search::aggregator::{Aggregator, AggregatorOptions};
use rush_search::categories::{SearchCategory, SearchFilters};
use rush_search::config::{AppConfig, HealthConfig};
use rush_search::engines::base::{Engine, SearchResult};
use rush_search::engines::{
    BingEngine, DuckDuckGoEngine, EngineRegistry, GitHubEngine, MojeekEngine, WikipediaEngine,
};
use rush_search::error::AppError;
use rush_search::httpfetch::HttpFetcher;
use rush_search::keystore::Keystore;
use rush_search::ratelimit::TokenBucket;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct FakeEngine {
    name: String,
    engine_categories: Vec<SearchCategory>,
    results: Vec<SearchResult>,
    calls: Arc<AtomicUsize>,
}

impl FakeEngine {
    fn new(
        name: &str,
        engine_categories: Vec<SearchCategory>,
        results: Vec<SearchResult>,
        calls: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            name: name.to_string(),
            engine_categories,
            results,
            calls,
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
        "offline fake engine for ranking benchmark tests"
    }

    fn build_url(
        &self,
        query: &str,
        _max_results: usize,
        _filters: Option<&SearchFilters>,
    ) -> String {
        format!("https://fake.invalid/search?q={query}")
    }

    fn parse(&self, _html: &str) -> Result<Vec<SearchResult>, AppError> {
        Ok(Vec::new())
    }

    fn search<'a>(
        &'a self,
        _query: &'a str,
        max_results: usize,
        _filters: Option<&'a SearchFilters>,
    ) -> BoxFuture<'a, Result<Vec<SearchResult>, AppError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut results = self.results.clone();
            results.truncate(max_results);
            Ok(results)
        })
    }
}

fn res(engine: &str, rank: usize, title: &str, url: &str, snippet: &str) -> SearchResult {
    res_categorized(engine, rank, title, url, snippet, SearchCategory::Web)
}

fn res_categorized(
    engine: &str,
    rank: usize,
    title: &str,
    url: &str,
    snippet: &str,
    category: SearchCategory,
) -> SearchResult {
    SearchResult {
        title: title.to_string(),
        url: url.to_string(),
        snippet: snippet.to_string(),
        engine: engine.to_string(),
        rank,
        category: Some(category),
        published: None,
    }
}

fn aggregator(engines: Vec<Arc<dyn Engine>>) -> Aggregator {
    let mut registry = EngineRegistry::new();
    for engine in engines {
        registry.register(engine);
    }
    let health = HealthConfig {
        engine_cooldown_seconds: 300,
        engine_failure_threshold: 3,
    };
    Aggregator::new(
        Arc::new(registry),
        Arc::new(TokenBucket::new(1000)),
        &health,
        AggregatorOptions::default(),
    )
}

fn options(max_results: usize) -> AggregatorOptions {
    AggregatorOptions {
        max_results,
        ..Default::default()
    }
}

fn grade_of(url: &str, relevance: &HashMap<&str, u8>) -> u8 {
    relevance.get(url).copied().unwrap_or(0)
}

fn precision_at_k(results: &[SearchResult], relevance: &HashMap<&str, u8>, k: usize) -> f64 {
    if results.is_empty() || k == 0 {
        return 0.0;
    }
    let considered = k.min(results.len());
    let relevant = results[..considered]
        .iter()
        .filter(|r| grade_of(&r.url, relevance) > 0)
        .count();
    relevant as f64 / k as f64
}

fn recall_at_k(results: &[SearchResult], relevance: &HashMap<&str, u8>, k: usize) -> f64 {
    let total_relevant = relevance.values().filter(|grade| **grade > 0).count();
    if total_relevant == 0 || results.is_empty() || k == 0 {
        return 0.0;
    }
    let considered = k.min(results.len());
    let relevant = results[..considered]
        .iter()
        .filter(|r| grade_of(&r.url, relevance) > 0)
        .count();
    relevant as f64 / total_relevant as f64
}

fn reciprocal_rank(results: &[SearchResult], relevance: &HashMap<&str, u8>) -> f64 {
    for (index, result) in results.iter().enumerate() {
        if grade_of(&result.url, relevance) > 0 {
            return 1.0 / (index + 1) as f64;
        }
    }
    0.0
}

fn discounted_gain(grade: u8, zero_based_index: usize) -> f64 {
    let gain = f64::from((1u16 << grade) - 1);
    gain / (zero_based_index as f64 + 2.0).log2()
}

fn ndcg_at_k(results: &[SearchResult], relevance: &HashMap<&str, u8>, k: usize) -> f64 {
    if results.is_empty() || k == 0 {
        return 0.0;
    }
    let considered = k.min(results.len());
    let dcg: f64 = results[..considered]
        .iter()
        .enumerate()
        .map(|(index, result)| discounted_gain(grade_of(&result.url, relevance), index))
        .sum();
    let mut ideal_grades: Vec<u8> = relevance.values().copied().collect();
    ideal_grades.sort_by(|a, b| b.cmp(a));
    let idcg: f64 = ideal_grades
        .iter()
        .take(k)
        .enumerate()
        .map(|(index, grade)| discounted_gain(*grade, index))
        .sum();
    if idcg == 0.0 { 0.0 } else { dcg / idcg }
}

#[derive(Debug, Clone, Copy)]
struct ScenarioMetrics {
    precision_at_5: f64,
    recall_at_5: f64,
    reciprocal_rank: f64,
    ndcg_at_5: f64,
    ndcg_at_10: f64,
}

fn print_scenario(
    name: &str,
    query: &str,
    results: &[SearchResult],
    relevance: &HashMap<&str, u8>,
) -> ScenarioMetrics {
    let metrics = ScenarioMetrics {
        precision_at_5: precision_at_k(results, relevance, 5),
        recall_at_5: recall_at_k(results, relevance, 5),
        reciprocal_rank: reciprocal_rank(results, relevance),
        ndcg_at_5: ndcg_at_k(results, relevance, 5),
        ndcg_at_10: ndcg_at_k(results, relevance, 10),
    };
    eprintln!("\n=== ranking benchmark scenario: {name} ===");
    eprintln!("query: {query}");
    eprintln!("rank grade url title");
    for (index, result) in results.iter().enumerate() {
        eprintln!(
            "{} {} {} {}",
            index + 1,
            grade_of(&result.url, relevance),
            result.url,
            result.title
        );
    }
    eprintln!(
        "metrics precision@5={:.3} recall@5={:.3} reciprocal_rank={:.3} ndcg@5={:.3} ndcg@10={:.3}",
        metrics.precision_at_5,
        metrics.recall_at_5,
        metrics.reciprocal_rank,
        metrics.ndcg_at_5,
        metrics.ndcg_at_10
    );
    metrics
}

fn position_of(results: &[SearchResult], url: &str) -> Option<usize> {
    results.iter().position(|r| r.url == url).map(|i| i + 1)
}

fn first_relevant_position(
    results: &[SearchResult],
    relevance: &HashMap<&str, u8>,
) -> Option<usize> {
    results
        .iter()
        .position(|r| grade_of(&r.url, relevance) > 0)
        .map(|i| i + 1)
}

fn relevant_in_top(results: &[SearchResult], relevance: &HashMap<&str, u8>, k: usize) -> usize {
    let considered = k.min(results.len());
    results[..considered]
        .iter()
        .filter(|r| grade_of(&r.url, relevance) > 0)
        .count()
}

const EN_RUST_LANG: &str = "https://www.rust-lang.org/";
const EN_DOC_BOOK: &str = "https://doc.rust-lang.org/book/";
const EN_WIKIPEDIA_RUST: &str = "https://en.wikipedia.org/wiki/Rust_(programming_language)";
const EN_CRATES: &str = "https://crates.io/";

#[tokio::test]
async fn scenario_english_rust_official_result_ranks_first() {
    let query = "rust programming";
    let relevance: HashMap<&str, u8> = HashMap::from([
        (EN_RUST_LANG, 2),
        (EN_DOC_BOOK, 2),
        (EN_WIKIPEDIA_RUST, 1),
        (EN_CRATES, 1),
    ]);

    let ddg_calls = Arc::new(AtomicUsize::new(0));
    let bing_calls = Arc::new(AtomicUsize::new(0));
    let mojeek_calls = Arc::new(AtomicUsize::new(0));

    let ddg = Arc::new(FakeEngine::new(
        "fake-ddg",
        vec![SearchCategory::Web],
        vec![
            res(
                "fake-ddg",
                1,
                "Rust official website — learn the language, downloads and community",
                EN_RUST_LANG,
                "The official home of the Rust programming language with downloads, documentation and community resources for systems software.",
            ),
            res(
                "fake-ddg",
                2,
                "The official Rust book — learning ownership and lifetimes",
                EN_DOC_BOOK,
                "Learn Rust with the official book covering ownership, borrowing, lifetimes and building reliable software step by step.",
            ),
            res(
                "fake-ddg",
                3,
                "Crates.io — dependency registry for Rust projects",
                EN_CRATES,
                "Discover and publish Rust packages, search crate documentation and manage dependencies for cargo projects of every size.",
            ),
            res(
                "fake-ddg",
                4,
                "Video tutorial series — systems programming basics",
                "https://video-tutorials.example.net/rust-basics",
                "A video series introducing systems programming concepts with exercises, examples and commented walkthroughs for beginners.",
            ),
        ],
        Arc::clone(&ddg_calls),
    ));
    let bing = Arc::new(FakeEngine::new(
        "fake-bing",
        vec![SearchCategory::Web],
        vec![
            res(
                "fake-bing",
                1,
                "Rust official website — learn the language, downloads and community",
                EN_RUST_LANG,
                "The official home of the Rust programming language with downloads, documentation and community resources for systems software.",
            ),
            res(
                "fake-bing",
                2,
                "The official Rust book — learning ownership and lifetimes",
                EN_DOC_BOOK,
                "Learn Rust with the official book covering ownership, borrowing, lifetimes and building reliable software step by step.",
            ),
            res(
                "fake-bing",
                3,
                "Rust (programming language) — encyclopedia article",
                EN_WIKIPEDIA_RUST,
                "An encyclopedia article describing the design, history and features of the Rust programming language and its ecosystem.",
            ),
            res(
                "fake-bing",
                4,
                "Hiring board — systems engineering job listings",
                "https://jobs.example.net/systems-roles",
                "Job listings for systems engineering roles, including requirements, salary ranges and application instructions for candidates.",
            ),
        ],
        Arc::clone(&bing_calls),
    ));
    let mojeek = Arc::new(FakeEngine::new(
        "fake-mojeek",
        vec![SearchCategory::Web],
        vec![
            res(
                "fake-mojeek",
                1,
                "Rust (programming language) — encyclopedia article",
                EN_WIKIPEDIA_RUST,
                "An encyclopedia article describing the design, history and features of the Rust programming language and its ecosystem.",
            ),
            res(
                "fake-mojeek",
                2,
                "Rust official website — learn the language, downloads and community",
                EN_RUST_LANG,
                "The official home of the Rust programming language with downloads, documentation and community resources for systems software.",
            ),
            res(
                "fake-mojeek",
                3,
                "The official Rust book — learning ownership and lifetimes",
                EN_DOC_BOOK,
                "Learn Rust with the official book covering ownership, borrowing, lifetimes and building reliable software step by step.",
            ),
            res(
                "fake-mojeek",
                4,
                "Online course platform — weekend project classes",
                "https://courses.example.net/weekend-projects",
                "Weekend project classes with recorded lessons, downloadable materials and certificates for self-paced learners everywhere.",
            ),
        ],
        Arc::clone(&mojeek_calls),
    ));

    let agg = aggregator(vec![ddg, bing, mojeek]);
    let results = agg
        .search_with_options(query, &options(10))
        .await
        .expect("synthetic search succeeds");
    let metrics = print_scenario("english-rust", query, &results, &relevance);

    assert_eq!(ddg_calls.load(Ordering::SeqCst), 1);
    assert_eq!(bing_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mojeek_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        position_of(&results, EN_RUST_LANG),
        Some(1),
        "rust-lang.org returned by several engines must fuse to rank 1: {:?}",
        results.iter().map(|r| r.url.as_str()).collect::<Vec<_>>()
    );
    assert!(metrics.reciprocal_rank >= 0.99, "MRR {metrics:?}");
    assert!(metrics.precision_at_5 >= 0.6, "precision@5 {metrics:?}");
    assert!(metrics.recall_at_5 >= 0.75, "recall@5 {metrics:?}");
    assert!(metrics.ndcg_at_5 >= 0.8, "ndcg@5 {metrics:?}");
}

const TH_GOV: &str = "https://www.mdes.go.th/news/digital-economy-policy";
const TH_NEWS: &str = "https://www.bangkokbiznews.com/business/digital-economy";
const TH_TELECOM: &str = "https://www.nbtc.go.th/news/telecom-digital-policy";
const TH_WIKIPEDIA: &str = "https://th.wikipedia.org/wiki/Digital_economy_of_Thailand";

#[tokio::test]
async fn scenario_thai_digital_economy_relevant_results_in_top_five() {
    let query = "เศรษฐกิจดิจิทัลประเทศไทย";
    let relevance: HashMap<&str, u8> = HashMap::from([
        (TH_GOV, 2),
        (TH_NEWS, 2),
        (TH_TELECOM, 1),
        (TH_WIKIPEDIA, 1),
    ]);

    let ddg_calls = Arc::new(AtomicUsize::new(0));
    let bing_calls = Arc::new(AtomicUsize::new(0));
    let mojeek_calls = Arc::new(AtomicUsize::new(0));

    let ddg = Arc::new(FakeEngine::new(
        "fake-ddg-th",
        vec![SearchCategory::Web],
        vec![
            res(
                "fake-ddg-th",
                1,
                "นโยบายรัฐบาลด้านเศรษฐกิจดิจิทัล — แผนพัฒนาประเทศระยะยาว",
                TH_GOV,
                "กระทรวงดิจิทัลเพื่อเศรษฐกิจและสังคมประกาศนโยบายส่งเสริมเศรษฐกิจดิจิทัลของประเทศไทย พร้อมมาตรการสนับสนุนผู้ประกอบการและโครงสร้างพื้นฐานดิจิทัลทั่วประเทศ",
            ),
            res(
                "fake-ddg-th",
                2,
                "ข่าวเศรษฐกิจดิจิทัลไทยเติบโตต่อเนื่อง — ภาคธุรกิจปรับตัวสู่ระบบออนไลน์",
                TH_NEWS,
                "รายงานข่าวธุรกิจชี้ว่าเศรษฐกิจดิจิทัลของประเทศไทยขยายตัวต่อเนื่อง ผู้ประกอบการไทยเร่งปรับธุรกิจเข้าสู่ช่องทางออนไลน์และการชำระเงินดิจิทัลมากขึ้น",
            ),
            res(
                "fake-ddg-th",
                3,
                "แนวทางกำกับดูแลโทรคมนาคมเพื่อเศรษฐกิจดิจิทัล — สำนักงาน กสทช.",
                TH_TELECOM,
                "สำนักงานคณะกรรมการกิจการกระจายเสียง กิจการโทรทัศน์ และกิจการโทรคมนาคมแห่งชาติ อธิบายแนวทางการกำกับดูแลที่สนับสนุนการเติบโตของเศรษฐกิจดิจิทัลในประเทศไทย",
            ),
            res(
                "fake-ddg-th",
                4,
                "Travel guide — island hopping routes for the dry season",
                "https://travel.example.net/island-routes",
                "A travel guide to island hopping routes during the dry season, with ferry schedules, packing advice and sample itineraries for short trips.",
            ),
        ],
        Arc::clone(&ddg_calls),
    ));
    let bing = Arc::new(FakeEngine::new(
        "fake-bing-th",
        vec![SearchCategory::Web],
        vec![
            res(
                "fake-bing-th",
                1,
                "ข่าวเศรษฐกิจดิจิทัลไทยเติบโตต่อเนื่อง — ภาคธุรกิจปรับตัวสู่ระบบออนไลน์",
                TH_NEWS,
                "รายงานข่าวธุรกิจชี้ว่าเศรษฐกิจดิจิทัลของประเทศไทยขยายตัวต่อเนื่อง ผู้ประกอบการไทยเร่งปรับธุรกิจเข้าสู่ช่องทางออนไลน์และการชำระเงินดิจิทัลมากขึ้น",
            ),
            res(
                "fake-bing-th",
                2,
                "นโยบายรัฐบาลด้านเศรษฐกิจดิจิทัล — แผนพัฒนาประเทศระยะยาว",
                TH_GOV,
                "กระทรวงดิจิทัลเพื่อเศรษฐกิจและสังคมประกาศนโยบายส่งเสริมเศรษฐกิจดิจิทัลของประเทศไทย พร้อมมาตรการสนับสนุนผู้ประกอบการและโครงสร้างพื้นฐานดิจิทัลทั่วประเทศ",
            ),
            res(
                "fake-bing-th",
                3,
                "เศรษฐกิจดิจิทัลของประเทศไทย — สารานุกรมวิกิพีเดียภาษาไทย",
                TH_WIKIPEDIA,
                "บทความสารานุกรมภาษาไทยอธิบายนิยาม ขนาดตลาด และพัฒนาการของเศรษฐกิจดิจิทัลในประเทศไทย รวมถึงนโยบายที่เกี่ยวข้องในแต่ละช่วงเวลา",
            ),
            res(
                "fake-bing-th",
                4,
                "Weather report — monsoon rainfall outlook for coastal provinces",
                "https://weather.example.net/monsoon-outlook",
                "A weather report describing monsoon rainfall expectations for coastal provinces, with storm warnings and seasonal temperature trends.",
            ),
        ],
        Arc::clone(&bing_calls),
    ));
    let mojeek = Arc::new(FakeEngine::new(
        "fake-mojeek-th",
        vec![SearchCategory::Web],
        vec![
            res(
                "fake-mojeek-th",
                1,
                "Cooking channel — street food recipes from night markets",
                "https://cooking.example.net/street-food",
                "Street food recipes collected from night markets, with ingredient lists, cooking times and serving suggestions for home kitchens.",
            ),
            res(
                "fake-mojeek-th",
                2,
                "นโยบายรัฐบาลด้านเศรษฐกิจดิจิทัล — แผนพัฒนาประเทศระยะยาว",
                TH_GOV,
                "กระทรวงดิจิทัลเพื่อเศรษฐกิจและสังคมประกาศนโยบายส่งเสริมเศรษฐกิจดิจิทัลของประเทศไทย พร้อมมาตรการสนับสนุนผู้ประกอบการและโครงสร้างพื้นฐานดิจิทัลทั่วประเทศ",
            ),
            res(
                "fake-mojeek-th",
                3,
                "แนวทางกำกับดูแลโทรคมนาคมเพื่อเศรษฐกิจดิจิทัล — สำนักงาน กสทช.",
                TH_TELECOM,
                "สำนักงานคณะกรรมการกิจการกระจายเสียง กิจการโทรทัศน์ และกิจการโทรคมนาคมแห่งชาติ อธิบายแนวทางการกำกับดูแลที่สนับสนุนการเติบโตของเศรษฐกิจดิจิทัลในประเทศไทย",
            ),
            res(
                "fake-mojeek-th",
                4,
                "Football results — weekend league standings and scorers",
                "https://sports.example.net/league-weekend",
                "Weekend league football results with current standings, leading scorers and notes on upcoming fixtures for supporters to follow.",
            ),
        ],
        Arc::clone(&mojeek_calls),
    ));

    let agg = aggregator(vec![ddg, bing, mojeek]);
    let results = agg
        .search_with_options(query, &options(10))
        .await
        .expect("synthetic Thai search succeeds");
    let metrics = print_scenario("thai-digital-economy", query, &results, &relevance);

    assert_eq!(ddg_calls.load(Ordering::SeqCst), 1);
    assert_eq!(bing_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mojeek_calls.load(Ordering::SeqCst), 1);
    assert!(
        relevant_in_top(&results, &relevance, 5) >= 2,
        "at least 2 relevant Thai results must be in top-5: {:?}",
        results.iter().map(|r| r.url.as_str()).collect::<Vec<_>>()
    );
    assert!(
        first_relevant_position(&results, &relevance).is_some_and(|pos| pos <= 3),
        "first relevant Thai result must be in top-3"
    );
    assert!(metrics.precision_at_5 >= 0.4, "precision@5 {metrics:?}");
    assert!(metrics.recall_at_5 >= 0.5, "recall@5 {metrics:?}");
    assert!(metrics.reciprocal_rank >= 1.0 / 3.0, "MRR {metrics:?}");
    assert!(metrics.ndcg_at_5 >= 0.6, "ndcg@5 {metrics:?}");
}

const DECOY_OFFICIAL: &str = "https://www.rust-lang.org/";
const DECOY_BLOG: &str = "https://blog.example.org/rust-ownership-field-guide";

#[tokio::test]
async fn scenario_decoy_official_page_is_demoted_not_dropped() {
    let query = "Rust";
    let relevance: HashMap<&str, u8> = HashMap::from([(DECOY_OFFICIAL, 2), (DECOY_BLOG, 1)]);

    let calls_a = Arc::new(AtomicUsize::new(0));
    let calls_b = Arc::new(AtomicUsize::new(0));

    let engine_a = Arc::new(FakeEngine::new(
        "fake-decoy-a",
        vec![SearchCategory::Web],
        vec![
            res("fake-decoy-a", 1, "Rust", DECOY_OFFICIAL, ""),
            res(
                "fake-decoy-a",
                2,
                "Rust Rust Rust Rust Rust — cheap Rust courses, Rust boots, Rust everything here",
                "https://stuffing-a.example.net/rust-rust-rust-courses",
                "Rust rust rust learn rust now rust rust programming rust tutorial rust exercises rust projects rust bootcamp rust certification rust free rust tools and much more keyword text",
            ),
            res(
                "fake-decoy-a",
                3,
                "Ownership and borrowing in Rust — a practical field guide with examples",
                DECOY_BLOG,
                "A practical field guide to ownership and borrowing in Rust, with annotated examples, common compiler errors and exercises for each chapter.",
            ),
        ],
        Arc::clone(&calls_a),
    ));
    let engine_b = Arc::new(FakeEngine::new(
        "fake-decoy-b",
        vec![SearchCategory::Web],
        vec![
            res("fake-decoy-b", 1, "Rust", DECOY_OFFICIAL, ""),
            res(
                "fake-decoy-b",
                2,
                "Rust Rust Rust Rust Rust — discounted Rust lessons and Rust project bundles daily",
                "https://stuffing-b.example.net/rust-lesson-bundles",
                "Rust rust rust discount rust lessons rust bundles rust projects rust tutorials rust exercises rust downloads rust guides rust checklists and extra keyword filler text here",
            ),
            res(
                "fake-decoy-b",
                3,
                "Rust Rust Rust Rust Rust — ultimate Rust collection with hundreds of Rust resources listed",
                "https://stuffing-c.example.net/rust-resource-collection",
                "Rust rust rust collection rust resources rust articles rust videos rust books rust courses rust tools rust examples rust exercises rust newsletters and more filler text",
            ),
        ],
        Arc::clone(&calls_b),
    ));

    let agg = aggregator(vec![engine_a, engine_b]);
    let results = agg
        .search_with_options(query, &options(10))
        .await
        .expect("synthetic decoy search succeeds");
    let metrics = print_scenario("decoy-official", query, &results, &relevance);

    assert_eq!(calls_a.load(Ordering::SeqCst), 1);
    assert_eq!(calls_b.load(Ordering::SeqCst), 1);
    let official_position =
        position_of(&results, DECOY_OFFICIAL).expect("official page must survive decoy demotion");
    assert!(
        official_position <= 5,
        "official page with exact-match title and empty snippet must stay in top-5, got rank {official_position}: {:?}",
        results.iter().map(|r| r.url.as_str()).collect::<Vec<_>>()
    );
    // The demotion is observable: every non-decoy result (longer snippets,
    // including the keyword-stuffing pages) ranks ahead of the official page.
    assert_eq!(
        official_position,
        results.len(),
        "official page is demoted to last"
    );
    assert!(metrics.precision_at_5 >= 0.2, "precision@5 {metrics:?}");
    assert!(metrics.recall_at_5 >= 0.5, "recall@5 {metrics:?}");
    assert!(metrics.ndcg_at_5 >= 0.3, "ndcg@5 {metrics:?}");
}

const VERSION_180: &str = "https://blog-a.example.net/rust-1-80-release-notes";
const VERSION_181: &str = "https://blog-b.example.net/rust-1-81-release-notes";

#[tokio::test]
async fn scenario_rust_versions_on_different_domains_both_survive() {
    let query = "Rust release notes";
    let relevance: HashMap<&str, u8> = HashMap::from([(VERSION_180, 2), (VERSION_181, 2)]);

    let calls_a = Arc::new(AtomicUsize::new(0));
    let calls_b = Arc::new(AtomicUsize::new(0));

    let engine_a = Arc::new(FakeEngine::new(
        "fake-versions-a",
        vec![SearchCategory::Web],
        vec![
            res(
                "fake-versions-a",
                1,
                "Rust 1.80 release notes — stable channel announcement and highlights",
                VERSION_180,
                "Release notes for Rust 1.80 covering the stable channel changes, new language features, library updates and migration guidance for users.",
            ),
            res(
                "fake-versions-a",
                2,
                "Rust 1.81 release notes — stable channel announcement and highlights",
                VERSION_181,
                "Release notes for Rust 1.81 covering the stable channel changes, new language features, library updates and migration guidance for users.",
            ),
            res(
                "fake-versions-a",
                3,
                "Community roundup — monthly links about compilers and tooling",
                "https://roundup.example.net/monthly-links",
                "A monthly community roundup of links about compilers, build tooling, conference talks and blog posts gathered by volunteer editors.",
            ),
        ],
        Arc::clone(&calls_a),
    ));
    let engine_b = Arc::new(FakeEngine::new(
        "fake-versions-b",
        vec![SearchCategory::Web],
        vec![
            res(
                "fake-versions-b",
                1,
                "Rust 1.81 release notes — stable channel announcement and highlights",
                VERSION_181,
                "Release notes for Rust 1.81 covering the stable channel changes, new language features, library updates and migration guidance for users.",
            ),
            res(
                "fake-versions-b",
                2,
                "Rust 1.80 release notes — stable channel announcement and highlights",
                VERSION_180,
                "Release notes for Rust 1.80 covering the stable channel changes, new language features, library updates and migration guidance for users.",
            ),
            res(
                "fake-versions-b",
                3,
                "Podcast episode — interview about embedded systems programming",
                "https://podcast.example.net/embedded-interview",
                "A podcast interview about embedded systems programming, covering debugging workflows, hardware constraints and team practices.",
            ),
        ],
        Arc::clone(&calls_b),
    ));

    let agg = aggregator(vec![engine_a, engine_b]);
    let results = agg
        .search_with_options(query, &options(10))
        .await
        .expect("synthetic version search succeeds");
    let metrics = print_scenario("rust-versions-separate", query, &results, &relevance);

    assert_eq!(calls_a.load(Ordering::SeqCst), 1);
    assert_eq!(calls_b.load(Ordering::SeqCst), 1);
    for url in [VERSION_180, VERSION_181] {
        let position =
            position_of(&results, url).unwrap_or_else(|| panic!("{url} must survive dedup"));
        assert!(position <= 5, "{url} must be in top-5, got rank {position}");
    }
    assert!(metrics.precision_at_5 >= 0.4, "precision@5 {metrics:?}");
    assert!(metrics.recall_at_5 >= 0.99, "recall@5 {metrics:?}");
    assert!(metrics.ndcg_at_5 >= 0.8, "ndcg@5 {metrics:?}");
}

const ACADEMIC_PAPER_1: &str = "https://arxiv.example.net/abs/memory-safety-survey";
const ACADEMIC_PAPER_2: &str = "https://papers.example.net/borrow-checking-study";

#[tokio::test]
async fn scenario_category_pushdown_skips_web_engines_and_errors_clearly() {
    let query = "memory safety research paper";
    let relevance: HashMap<&str, u8> =
        HashMap::from([(ACADEMIC_PAPER_1, 2), (ACADEMIC_PAPER_2, 1)]);

    let web_calls = Arc::new(AtomicUsize::new(0));
    let academic_calls = Arc::new(AtomicUsize::new(0));

    let web_engine = Arc::new(FakeEngine::new(
        "fake-web",
        vec![SearchCategory::Web],
        vec![res(
            "fake-web",
            1,
            "Memory safety explained for general readers — magazine feature",
            "https://magazine.example.net/memory-safety-feature",
            "A magazine feature explaining memory safety concepts for general readers, with interviews and everyday examples of software bugs.",
        )],
        Arc::clone(&web_calls),
    ));
    let academic_engine = Arc::new(FakeEngine::new(
        "fake-academic",
        vec![SearchCategory::Academic],
        vec![
            res_categorized(
                "fake-academic",
                1,
                "A survey of memory-safe systems research and verification techniques",
                ACADEMIC_PAPER_1,
                "This survey reviews memory-safe systems research, verification techniques and the empirical evidence behind modern language designs.",
                SearchCategory::Academic,
            ),
            res_categorized(
                "fake-academic",
                2,
                "Borrow checking in practice — an empirical study of compiler diagnostics",
                ACADEMIC_PAPER_2,
                "An empirical study of borrow checking in practice, analysing compiler diagnostics and developer responses across many open source projects.",
                SearchCategory::Academic,
            ),
        ],
        Arc::clone(&academic_calls),
    ));

    let agg = aggregator(vec![web_engine, academic_engine]);
    let academic_options = AggregatorOptions {
        max_results: 10,
        filters: Some(SearchFilters {
            categories: Some(vec![SearchCategory::Academic]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let results = agg
        .search_with_options(query, &academic_options)
        .await
        .expect("academic-only synthetic search succeeds");
    let metrics = print_scenario("category-pushdown-academic", query, &results, &relevance);

    assert_eq!(
        web_calls.load(Ordering::SeqCst),
        0,
        "Web engine must not be called when categories=[Academic]"
    );
    assert_eq!(academic_calls.load(Ordering::SeqCst), 1);
    assert!(!results.is_empty(), "academic results must be returned");
    assert!(
        results
            .iter()
            .all(|r| r.category == Some(SearchCategory::Academic)),
        "every returned result must be academic: {:?}",
        results.iter().map(|r| r.url.as_str()).collect::<Vec<_>>()
    );
    assert!(metrics.precision_at_5 >= 0.4, "precision@5 {metrics:?}");
    assert!(metrics.recall_at_5 >= 0.99, "recall@5 {metrics:?}");

    let impossible_options = AggregatorOptions {
        max_results: 10,
        filters: Some(SearchFilters {
            categories: Some(vec![SearchCategory::Image]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let err = agg
        .search_with_options(query, &impossible_options)
        .await
        .expect_err("category with no registered engine must be an error");
    eprintln!("category-with-no-engine error: {err}");
    match &err {
        AppError::EngineError { engine, message } => {
            assert_eq!(engine, "all engines");
            assert!(
                message.contains("no search engines available for requested categories"),
                "error must name the cause: {message}"
            );
            assert!(
                message.contains("image"),
                "error must name the category: {message}"
            );
        }
        other => panic!("expected EngineError for unsupported category, got {other:?}"),
    }
    assert_eq!(
        web_calls.load(Ordering::SeqCst),
        0,
        "error path must not call Web engine"
    );
    assert_eq!(
        academic_calls.load(Ordering::SeqCst),
        1,
        "error path must fail before fan-out"
    );
}

fn test_fetcher() -> Arc<HttpFetcher> {
    Arc::new(
        HttpFetcher::from_config(&AppConfig::default())
            .expect("fetcher builds from default config"),
    )
}

fn first_result<'a>(results: &'a [SearchResult], fixture_name: &str) -> &'a SearchResult {
    results
        .first()
        .unwrap_or_else(|| panic!("{fixture_name} must parse to at least one result"))
}

#[test]
fn parser_fixtures_first_result_matches_expectations() {
    let fetcher = test_fetcher();
    let ddg = DuckDuckGoEngine::new(Arc::clone(&fetcher));
    let bing = BingEngine::new(Arc::clone(&fetcher));
    let mojeek = MojeekEngine::new(Arc::clone(&fetcher));
    let wikipedia = WikipediaEngine::new(Arc::clone(&fetcher));
    let keystore_dir = tempfile::tempdir().expect("temp dir for keystore");
    let github = GitHubEngine::new(
        Arc::clone(&fetcher),
        Arc::new(Keystore::new(
            keystore_dir.path().join("ranking-benchmark-keystore.json"),
        )),
    );

    let cases: Vec<(&str, Vec<SearchResult>, &str, &str)> = vec![
        (
            "duckduckgo/results_page_1.html",
            ddg.parse(include_str!("fixtures/duckduckgo/results_page_1.html"))
                .expect("DDG page 1 fixture parses"),
            "Rust Programming Language",
            "https://www.rust-lang.org/",
        ),
        (
            "duckduckgo/results_page_2.html",
            ddg.parse(include_str!("fixtures/duckduckgo/results_page_2.html"))
                .expect("DDG page 2 fixture parses"),
            "Are we web yet? - Rust Web Development",
            "https://www.arewewebyet.org/",
        ),
        (
            "bing/results_page_1.html",
            bing.parse(include_str!("fixtures/bing/results_page_1.html"))
                .expect("Bing page 1 fixture parses"),
            "Rust Programming Language",
            "https://www.rust-lang.org/",
        ),
        (
            "bing/results_page_2.html",
            bing.parse(include_str!("fixtures/bing/results_page_2.html"))
                .expect("Bing page 2 fixture parses"),
            "Are we web yet? - Rust Web Development",
            "https://www.arewewebyet.org/",
        ),
        (
            "mojeek/results_page_1.html",
            mojeek
                .parse(include_str!("fixtures/mojeek/results_page_1.html"))
                .expect("Mojeek page 1 fixture parses"),
            "Rust Programming Language",
            "https://www.rust-lang.org/",
        ),
        (
            "mojeek/results_page_2.html",
            mojeek
                .parse(include_str!("fixtures/mojeek/results_page_2.html"))
                .expect("Mojeek page 2 fixture parses"),
            "Are we web yet? - Rust Web Development",
            "https://www.arewewebyet.org/",
        ),
        (
            "wikipedia/search.json",
            wikipedia
                .parse(include_str!("fixtures/wikipedia/search.json"))
                .expect("Wikipedia fixture parses"),
            "Rust (programming language)",
            "https://en.wikipedia.org/wiki/Rust_%28programming_language%29",
        ),
        (
            "github/repositories.json",
            github
                .parse(include_str!("fixtures/github/repositories.json"))
                .expect("GitHub fixture parses"),
            "example/rust-search",
            "https://github.com/example/rust-search",
        ),
    ];

    eprintln!("\n=== parser fixture benchmark ===");
    for (fixture_name, results, expected_title, expected_url) in &cases {
        let first = first_result(results, fixture_name);
        eprintln!(
            "fixture={fixture_name} rank1_title={} rank1_url={} results={}",
            first.title,
            first.url,
            results.len()
        );
        assert_eq!(first.rank, 1, "{fixture_name} first result rank");
        assert_eq!(&first.title, expected_title, "{fixture_name} first title");
        assert_eq!(&first.url, expected_url, "{fixture_name} first url");
    }
}

#[test]
fn build_url_locale_follows_query_language() {
    let fetcher = test_fetcher();
    let ddg = DuckDuckGoEngine::new(Arc::clone(&fetcher));
    let bing = BingEngine::new(Arc::clone(&fetcher));
    let wikipedia = WikipediaEngine::new(fetcher);

    let english = "rust programming";
    let thai = "เศรษฐกิจดิจิทัลประเทศไทย";

    eprintln!("\n=== build_url locale benchmark ===");

    let ddg_en = ddg.build_url(english, 10, None);
    eprintln!("duckduckgo en: {ddg_en}");
    assert!(ddg_en.contains("html.duckduckgo.com/html/"), "{ddg_en}");
    assert!(ddg_en.contains("kl=us-en"), "{ddg_en}");
    let ddg_th = ddg.build_url(thai, 10, None);
    eprintln!("duckduckgo th: {ddg_th}");
    assert!(ddg_th.contains("html.duckduckgo.com/html/"), "{ddg_th}");
    assert!(ddg_th.contains("kl=th-th"), "{ddg_th}");

    let bing_en = bing.build_url(english, 10, None);
    eprintln!("bing en: {bing_en}");
    assert!(bing_en.contains("www.bing.com/search"), "{bing_en}");
    assert!(bing_en.contains("cc=us"), "{bing_en}");
    assert!(bing_en.contains("setlang=en"), "{bing_en}");
    let bing_th = bing.build_url(thai, 10, None);
    eprintln!("bing th: {bing_th}");
    assert!(bing_th.contains("www.bing.com/search"), "{bing_th}");
    assert!(bing_th.contains("cc=th"), "{bing_th}");
    assert!(bing_th.contains("setlang=th"), "{bing_th}");

    let wiki_en = wikipedia.build_url(english, 10, None);
    eprintln!("wikipedia en: {wiki_en}");
    assert!(wiki_en.contains("en.wikipedia.org/w/api.php"), "{wiki_en}");
    assert!(!wiki_en.contains("th.wikipedia.org"), "{wiki_en}");
    let wiki_th = wikipedia.build_url(thai, 10, None);
    eprintln!("wikipedia th: {wiki_th}");
    assert!(wiki_th.contains("th.wikipedia.org/w/api.php"), "{wiki_th}");
    assert!(!wiki_th.contains("en.wikipedia.org"), "{wiki_th}");
}
