//! `rush-search doctor` — local health checks for configuration and runtime.
//!
//! The checks are strictly local: they load configuration, open the cache,
//! inspect the keystore file, list the engine registry, probe for a browser
//! executable, and validate admin/agent/directory settings. No network
//! access is performed and no check panics; every failure is reported as a
//! [`CheckResult`] line instead.
//!
//! Only the `config` and `cache` checks are critical: a failure there makes
//! the process exit with code 1. Warnings and non-critical failures are
//! reported but never change the exit code.

use crate::admin::parse_admin_bind;
use crate::agent::{Backend, parse_backend};
use crate::browser::BrowserRenderer;
use crate::cache::Cache;
use crate::config::AppConfig;
use crate::engines::EngineRegistry;
use crate::error::AppError;
use crate::keystore::Keystore;
use std::path::Path;

/// Outcome of a single doctor check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

impl CheckStatus {
    /// Upper-case label used in the report (`PASS` / `WARN` / `FAIL`).
    pub fn label(self) -> &'static str {
        match self {
            CheckStatus::Pass => "PASS",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
        }
    }
}

/// One line of the doctor report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    /// Stable check identifier (for example `config`, `cache`, `engines`).
    pub name: &'static str,
    /// Outcome of the check.
    pub status: CheckStatus,
    /// Whether a failure of this check makes doctor exit with code 1.
    pub critical: bool,
    /// Human-readable detail. Never contains secret values.
    pub message: String,
}

impl CheckResult {
    fn new(name: &'static str, status: CheckStatus, critical: bool, message: String) -> Self {
        Self {
            name,
            status,
            critical,
            message,
        }
    }

    fn pass(name: &'static str, message: String) -> Self {
        Self::new(name, CheckStatus::Pass, false, message)
    }

    fn pass_critical(name: &'static str, message: String) -> Self {
        Self::new(name, CheckStatus::Pass, true, message)
    }

    fn warn(name: &'static str, message: String) -> Self {
        Self::new(name, CheckStatus::Warn, false, message)
    }

    fn fail(name: &'static str, message: String) -> Self {
        Self::new(name, CheckStatus::Fail, false, message)
    }

    fn fail_critical(name: &'static str, message: String) -> Self {
        Self::new(name, CheckStatus::Fail, true, message)
    }

    /// Format this check as a single report line: `[PASS] name: message`.
    pub fn line(&self) -> String {
        format!("[{}] {}: {}", self.status.label(), self.name, self.message)
    }
}

/// Full doctor report: an ordered list of checks plus summary helpers.
#[derive(Debug, Clone, Default)]
pub struct DoctorReport {
    /// Individual check results, in report order.
    pub checks: Vec<CheckResult>,
}

impl DoctorReport {
    /// True when any critical check failed (config or cache).
    pub fn has_critical_failure(&self) -> bool {
        self.checks
            .iter()
            .any(|c| c.critical && c.status == CheckStatus::Fail)
    }

    /// Process exit code: 1 only when a critical check failed, else 0.
    pub fn exit_code(&self) -> i32 {
        if self.has_critical_failure() { 1 } else { 0 }
    }

    /// Counts of `(passed, warnings, failed)` checks.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut passed = 0;
        let mut warnings = 0;
        let mut failed = 0;
        for check in &self.checks {
            match check.status {
                CheckStatus::Pass => passed += 1,
                CheckStatus::Warn => warnings += 1,
                CheckStatus::Fail => failed += 1,
            }
        }
        (passed, warnings, failed)
    }

    /// Render the full text report (one line per check plus a summary).
    pub fn format(&self) -> String {
        let mut out = String::from("rush-search doctor\n");
        for check in &self.checks {
            out.push_str(&check.line());
            out.push('\n');
        }
        let (passed, warnings, failed) = self.counts();
        out.push_str(&format!(
            "Summary: {passed} passed, {warnings} warning(s), {failed} failed\n"
        ));
        if self.has_critical_failure() {
            out.push_str("Result: FAILED (critical check failed)\n");
        } else {
            out.push_str("Result: OK\n");
        }
        out
    }
}

/// Load configuration and run every check.
pub fn run_doctor() -> DoctorReport {
    run_doctor_from(AppConfig::load())
}

/// Run every check against an already-loaded (or failed) configuration.
///
/// Split out from [`run_doctor`] so tests can exercise the full report
/// without depending on the process environment or a `.env` file.
pub fn run_doctor_from(config_result: Result<AppConfig, AppError>) -> DoctorReport {
    let mut checks = Vec::new();

    let config = match config_result {
        Ok(config) => config,
        Err(e) => {
            checks.push(CheckResult::fail_critical(
                "config",
                format!("failed to load configuration: {e}"),
            ));
            return DoctorReport { checks };
        }
    };

    checks.push(check_config(&config));
    checks.push(check_cache(&config));

    let (keystore_check, keystore) = check_keystore_loaded(&config);
    checks.push(keystore_check);

    checks.push(check_engines(&EngineRegistry::pool_with_config(&config)));
    checks.push(check_browser(&config));
    checks.push(check_admin(&config));

    let has_api_key = agent_api_key_available(&config, keystore.as_ref());
    checks.push(check_agent(&config, has_api_key));

    checks.push(check_doc_sandbox(&config));
    checks.push(check_download_dir(&config));

    DoctorReport { checks }
}

/// Check 1: configuration loaded (critical).
pub fn check_config(config: &AppConfig) -> CheckResult {
    CheckResult::pass_critical(
        "config",
        format!(
            "loaded (log_level={}, cache_dir={})",
            config.log_level,
            config.cache.cache_dir.display()
        ),
    )
}

/// Check 2: cache opens with the real configuration (critical).
pub fn check_cache(config: &AppConfig) -> CheckResult {
    match Cache::new(config) {
        Ok(cache) => match cache.stats() {
            Ok(stats) => CheckResult::pass_critical(
                "cache",
                format!(
                    "opened {} (pages={}, searches={}, size_bytes={})",
                    config.cache.cache_dir.display(),
                    stats.page_count,
                    stats.search_count,
                    stats.total_size_bytes
                ),
            ),
            Err(e) => {
                CheckResult::fail_critical("cache", format!("cache opened but stats failed: {e}"))
            }
        },
        Err(e) => CheckResult::fail_critical(
            "cache",
            format!(
                "failed to open cache at {}: {e}",
                config.cache.cache_dir.display()
            ),
        ),
    }
}

/// Check 3: keystore file presence, loadability and key count.
///
/// Only the number of keys is reported; key values are never shown.
pub fn check_keystore(config: &AppConfig) -> CheckResult {
    check_keystore_loaded(config).0
}

fn check_keystore_loaded(config: &AppConfig) -> (CheckResult, Option<Keystore>) {
    let path = &config.keystore.path;
    match Keystore::load(path.clone()) {
        Ok(keystore) => {
            let key_count = keystore.keys().len();
            if path.exists() {
                let check = CheckResult::pass(
                    "keystore",
                    format!("{} loaded ({key_count} key(s))", path.display()),
                );
                (check, Some(keystore))
            } else {
                let check = CheckResult::warn(
                    "keystore",
                    format!("no keystore file at {} (0 keys; optional)", path.display()),
                );
                (check, Some(keystore))
            }
        }
        Err(e) => {
            let check = CheckResult::fail(
                "keystore",
                format!("failed to load keystore at {}: {e}", path.display()),
            );
            (check, None)
        }
    }
}

/// Whether an agent API key is available from config or the keystore file.
///
/// Checks presence only; the key value itself is never included in a report.
fn agent_api_key_available(config: &AppConfig, keystore: Option<&Keystore>) -> bool {
    if config
        .agent
        .api_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty())
    {
        return true;
    }
    keystore
        .and_then(|ks| ks.get("agent_api_key"))
        .is_some_and(|key| !key.trim().is_empty())
}

/// Check 4: engine registry contents (names and count, no network).
pub fn check_engines(registry: &EngineRegistry) -> CheckResult {
    let names = registry.list();
    if names.is_empty() {
        CheckResult::fail("engines", "no engines registered".to_string())
    } else {
        CheckResult::pass(
            "engines",
            format!("{} engine(s): {}", names.len(), names.join(", ")),
        )
    }
}

/// Check 5: browser backend enabled state and executable availability.
pub fn check_browser(config: &AppConfig) -> CheckResult {
    let renderer = BrowserRenderer::new(config);
    browser_check(renderer.is_enabled(), renderer.is_available())
}

fn browser_check(enabled: bool, available: bool) -> CheckResult {
    if !enabled {
        CheckResult::pass("browser", "disabled (optional)".to_string())
    } else if available {
        CheckResult::pass(
            "browser",
            "enabled and Chromium executable found".to_string(),
        )
    } else {
        CheckResult::warn(
            "browser",
            "enabled but no Chromium executable found".to_string(),
        )
    }
}

/// Check 6: admin enabled state and bind address validity.
pub fn check_admin(config: &AppConfig) -> CheckResult {
    let bind = &config.admin.bind;
    match parse_admin_bind(bind) {
        Ok(addr) => {
            if config.admin.enabled {
                CheckResult::pass(
                    "admin",
                    format!("enabled, bind={addr} is a valid loopback address"),
                )
            } else {
                CheckResult::pass("admin", format!("disabled (bind={bind} would be valid)"))
            }
        }
        Err(e) => {
            if config.admin.enabled {
                CheckResult::fail(
                    "admin",
                    format!("enabled but bind '{bind}' is invalid: {e}"),
                )
            } else {
                CheckResult::warn(
                    "admin",
                    format!("disabled; configured bind '{bind}' is invalid: {e}"),
                )
            }
        }
    }
}

/// Check 7: agent backend parses and an API key is available (yes/no only).
///
/// `has_api_key` is computed by the caller from config/keystore presence;
/// the key value itself is never part of the report.
pub fn check_agent(config: &AppConfig, has_api_key: bool) -> CheckResult {
    let key_availability = if has_api_key { "yes" } else { "no" };
    match parse_backend(&config.agent.agent_backend) {
        Err(e) => CheckResult::fail("agent", format!("invalid agent backend: {e}")),
        Ok(backend) => match backend {
            Backend::Off => CheckResult::pass(
                "agent",
                format!("backend=off (agent disabled), api key available: {key_availability}"),
            ),
            Backend::Api if has_api_key => CheckResult::pass(
                "agent",
                format!("backend=api, api key available: {key_availability}"),
            ),
            Backend::Api => CheckResult::warn(
                "agent",
                "backend=api but no api key available \
                 (set RUSH_SEARCH_AGENT_API_KEY or store agent_api_key in the keystore)"
                    .to_string(),
            ),
            Backend::ClaudeCode => CheckResult::pass(
                "agent",
                format!("backend=claude-code, api key available: {key_availability}"),
            ),
            Backend::Codex => CheckResult::pass(
                "agent",
                format!("backend=codex, api key available: {key_availability}"),
            ),
        },
    }
}

/// Check 8: optional doc sandbox directory.
pub fn check_doc_sandbox(config: &AppConfig) -> CheckResult {
    match &config.safety.doc_sandbox_dir {
        None => CheckResult::pass("doc_sandbox", "not configured (optional)".to_string()),
        Some(path) => directory_check("doc_sandbox", path),
    }
}

/// Check 9: download directory.
pub fn check_download_dir(config: &AppConfig) -> CheckResult {
    directory_check("download_dir", &config.safety.download_dir)
}

fn directory_check(name: &'static str, path: &Path) -> CheckResult {
    if path.is_dir() {
        CheckResult::pass(name, format!("{} (exists)", path.display()))
    } else if path.exists() {
        CheckResult::fail(
            name,
            format!("{} exists but is not a directory", path.display()),
        )
    } else {
        CheckResult::warn(name, format!("{} does not exist yet", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Config rooted entirely inside a temp dir (no process env, no repo files).
    fn test_config(dir: &TempDir) -> AppConfig {
        let mut config = AppConfig::default();
        config.cache.cache_dir = dir.path().join("cache");
        config.keystore.path = dir.path().join("keystore.json");
        config.safety.download_dir = dir.path().join("downloads");
        config
    }

    fn check_by_name<'a>(report: &'a DoctorReport, name: &str) -> &'a CheckResult {
        report
            .checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("report should contain a '{name}' check"))
    }

    #[test]
    fn test_run_doctor_from_ok_config_reports_all_checks_and_exits_zero() {
        let dir = TempDir::new().unwrap();
        let mut config = test_config(&dir);
        fs::create_dir_all(&config.safety.download_dir).unwrap();
        let sandbox = dir.path().join("docs");
        fs::create_dir_all(&sandbox).unwrap();
        config.safety.doc_sandbox_dir = Some(sandbox);
        fs::write(
            &config.keystore.path,
            r#"{"github_token":"gh-secret-value","other":"other-secret-value"}"#,
        )
        .unwrap();

        let report = run_doctor_from(Ok(config));

        assert!(!report.has_critical_failure());
        assert_eq!(report.exit_code(), 0);
        for name in [
            "config",
            "cache",
            "keystore",
            "engines",
            "browser",
            "admin",
            "agent",
            "doc_sandbox",
            "download_dir",
        ] {
            check_by_name(&report, name);
        }

        let config_check = check_by_name(&report, "config");
        assert_eq!(config_check.status, CheckStatus::Pass);
        assert!(config_check.message.contains("log_level=info"));
        assert!(config_check.message.contains("cache_dir="));

        let cache_check = check_by_name(&report, "cache");
        assert_eq!(cache_check.status, CheckStatus::Pass);
        assert!(cache_check.message.contains("pages="));
        assert!(cache_check.message.contains("searches="));
        assert!(cache_check.message.contains("size_bytes="));

        let keystore_check = check_by_name(&report, "keystore");
        assert_eq!(keystore_check.status, CheckStatus::Pass);
        assert!(keystore_check.message.contains("2 key(s)"));

        let engines_check = check_by_name(&report, "engines");
        assert_eq!(engines_check.status, CheckStatus::Pass);
        assert!(engines_check.message.contains("11 engine(s)"));
        assert!(engines_check.message.contains("duckduckgo"));

        assert_eq!(check_by_name(&report, "browser").status, CheckStatus::Pass);
        assert_eq!(check_by_name(&report, "admin").status, CheckStatus::Pass);
        assert_eq!(check_by_name(&report, "agent").status, CheckStatus::Pass);
        assert_eq!(
            check_by_name(&report, "doc_sandbox").status,
            CheckStatus::Pass
        );
        assert_eq!(
            check_by_name(&report, "download_dir").status,
            CheckStatus::Pass
        );

        let text = report.format();
        assert!(text.contains("[PASS] config:"));
        assert!(text.contains("Summary:"));
        assert!(text.contains("Result: OK"));
        assert!(!text.contains("gh-secret-value"));
        assert!(!text.contains("other-secret-value"));
    }

    #[test]
    fn test_run_doctor_from_config_error_is_critical_failure() {
        let report = run_doctor_from(Err(AppError::ConfigError("bad value".to_string())));
        assert_eq!(report.checks.len(), 1);
        let check = &report.checks[0];
        assert_eq!(check.name, "config");
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(check.critical);
        assert!(report.has_critical_failure());
        assert_eq!(report.exit_code(), 1);
        let text = report.format();
        assert!(text.contains("[FAIL] config:"));
        assert!(text.contains("Result: FAILED"));
    }

    #[test]
    fn test_check_cache_failure_is_critical_and_exits_one() {
        let dir = TempDir::new().unwrap();
        let mut config = test_config(&dir);
        // A regular file where the cache directory must be: opening must fail.
        let cache_file = dir.path().join("cache");
        fs::write(&cache_file, "not a directory").unwrap();
        config.cache.cache_dir = cache_file;

        let check = check_cache(&config);
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(check.critical);
        assert!(check.message.contains("failed to open cache"));

        let report = run_doctor_from(Ok(config));
        assert_eq!(report.exit_code(), 1);
        assert_eq!(check_by_name(&report, "cache").status, CheckStatus::Fail);
    }

    #[test]
    fn test_check_keystore_missing_file_warns_without_exit_failure() {
        let dir = TempDir::new().unwrap();
        let config = test_config(&dir);
        let check = check_keystore(&config);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(!check.critical);
        assert!(check.message.contains("no keystore file"));
        assert!(check.message.contains("0 keys"));
    }

    #[test]
    fn test_check_keystore_invalid_json_fails_without_leaking_values() {
        let dir = TempDir::new().unwrap();
        let config = test_config(&dir);
        fs::write(
            &config.keystore.path,
            "{ this is not json \"topsecret-value\" }",
        )
        .unwrap();
        let check = check_keystore(&config);
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(!check.critical);
        assert!(!check.line().contains("topsecret-value"));
    }

    #[test]
    fn test_browser_check_statuses() {
        assert_eq!(browser_check(false, false).status, CheckStatus::Pass);
        assert_eq!(browser_check(true, true).status, CheckStatus::Pass);
        let unavailable = browser_check(true, false);
        assert_eq!(unavailable.status, CheckStatus::Warn);
        assert!(!unavailable.critical);
    }

    #[test]
    fn test_check_browser_disabled_config_passes() {
        let dir = TempDir::new().unwrap();
        let config = test_config(&dir);
        let check = check_browser(&config);
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.message.contains("disabled"));
    }

    #[test]
    fn test_check_admin_enabled_and_disabled_states() {
        let dir = TempDir::new().unwrap();

        // Disabled with the default (valid) bind.
        let mut config = test_config(&dir);
        let check = check_admin(&config);
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.message.contains("disabled"));

        // Enabled with a valid loopback bind.
        config.admin.enabled = true;
        config.admin.bind = "127.0.0.1:7878".to_string();
        let check = check_admin(&config);
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.message.contains("enabled"));

        // Enabled with a non-loopback bind.
        config.admin.bind = "0.0.0.0:8080".to_string();
        let check = check_admin(&config);
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(!check.critical);

        // Disabled with an invalid bind warns (the bind is ignored while disabled).
        config.admin.enabled = false;
        let check = check_admin(&config);
        assert_eq!(check.status, CheckStatus::Warn);
    }

    #[test]
    fn test_check_agent_statuses_and_no_key_leak() {
        let dir = TempDir::new().unwrap();
        let mut config = test_config(&dir);

        // Default backend is off.
        let check = check_agent(&config, false);
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.message.contains("backend=off"));
        assert!(check.message.contains("api key available: no"));

        // API backend without a key warns.
        config.agent.agent_backend = "api".to_string();
        let check = check_agent(&config, false);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(!check.critical);

        // API backend with a key passes and never prints the key value.
        config.agent.api_key = Some("sk-do-not-print-me".to_string());
        let check = check_agent(&config, true);
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.message.contains("api key available: yes"));
        assert!(!check.line().contains("sk-do-not-print-me"));

        // CLI backends pass regardless of key presence.
        config.agent.agent_backend = "claude-code".to_string();
        let check = check_agent(&config, false);
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.message.contains("backend=claude-code"));

        // Unknown backend fails (non-critical).
        config.agent.agent_backend = "bogus".to_string();
        let check = check_agent(&config, false);
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(!check.critical);
    }

    #[test]
    fn test_check_engines_empty_registry_fails_and_default_pool_passes() {
        let empty = check_engines(&EngineRegistry::new());
        assert_eq!(empty.status, CheckStatus::Fail);

        let check = check_engines(&EngineRegistry::default_pool());
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.message.contains("11 engine(s)"));
        assert!(check.message.contains("duckduckgo"));
        assert!(check.message.contains("github"));
    }

    #[test]
    fn test_directory_checks() {
        let dir = TempDir::new().unwrap();
        let mut config = test_config(&dir);

        // Doc sandbox unset is fine (optional).
        let check = check_doc_sandbox(&config);
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.message.contains("not configured"));

        // Doc sandbox configured but missing warns.
        config.safety.doc_sandbox_dir = Some(dir.path().join("missing-docs"));
        let check = check_doc_sandbox(&config);
        assert_eq!(check.status, CheckStatus::Warn);

        // Download dir missing warns; existing dir passes; a file fails.
        let check = check_download_dir(&config);
        assert_eq!(check.status, CheckStatus::Warn);
        fs::create_dir_all(&config.safety.download_dir).unwrap();
        let check = check_download_dir(&config);
        assert_eq!(check.status, CheckStatus::Pass);
        let file_path = dir.path().join("not-a-dir");
        fs::write(&file_path, "x").unwrap();
        config.safety.download_dir = file_path;
        let check = check_download_dir(&config);
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(!check.critical);
    }

    #[test]
    fn test_exit_code_only_critical_failures_matter() {
        let warn_only = DoctorReport {
            checks: vec![CheckResult::warn(
                "keystore",
                "no keystore file".to_string(),
            )],
        };
        assert_eq!(warn_only.exit_code(), 0);

        let non_critical_fail = DoctorReport {
            checks: vec![CheckResult::fail("admin", "bad bind".to_string())],
        };
        assert_eq!(non_critical_fail.exit_code(), 0);

        let critical_fail = DoctorReport {
            checks: vec![CheckResult::fail_critical(
                "cache",
                "cannot open".to_string(),
            )],
        };
        assert_eq!(critical_fail.exit_code(), 1);
        assert!(critical_fail.has_critical_failure());
    }

    #[test]
    fn test_report_format_counts_and_lines() {
        let report = DoctorReport {
            checks: vec![
                CheckResult::pass("config", "loaded".to_string()),
                CheckResult::warn("keystore", "missing".to_string()),
                CheckResult::fail("admin", "bad bind".to_string()),
            ],
        };
        assert_eq!(report.counts(), (1, 1, 1));
        let text = report.format();
        assert!(text.contains("[PASS] config: loaded"));
        assert!(text.contains("[WARN] keystore: missing"));
        assert!(text.contains("[FAIL] admin: bad bind"));
        assert!(text.contains("Summary: 1 passed, 1 warning(s), 1 failed"));
        assert!(text.contains("Result: OK"));
    }
}
