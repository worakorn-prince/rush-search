//! Browser-based render fallback using an external Chromium/Chrome/Edge binary.
//!
//! The browser backend is **disabled by default** (`enabled = false`) and must be
//! opted into with `RUSH_SEARCH_BROWSER_ENABLED=true`. It is intended only for
//! pages that require JavaScript rendering.
//!
//! # Security
//!
//! The external browser follows redirects itself, so the SSRF guard can only
//! inspect the *initial* URL. Enable this backend only when you trust the URL
//! sources. When `allow_private_hosts` is `false`, loopback/private URLs are
//! rejected up front (same as the HTTP fetcher).

use crate::config::AppConfig;
use crate::error::AppError;
use crate::url_safety::is_safe_url;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::process::Command as TokioCommand;
use tokio::sync::Semaphore;

/// List of browser executable names tried (in order) when `chromium_path` is
/// unset, searching the system `PATH`. Windows standard install paths are also
/// checked for Chrome and Edge.
const BROWSER_NAMES: [&str; 5] = [
    "chromium",
    "chromium-browser",
    "google-chrome",
    "chrome",
    "msedge",
];

const WINDOWS_BROWSER_PATHS: [&str; 3] = [
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
];

/// Standard macOS app-bundle locations for Chromium-compatible browsers
/// (these are not on `PATH`, unlike on Linux/Windows).
const MACOS_BROWSER_PATHS: [&str; 4] = [
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
];

/// Renders a page via an external Chromium-compatible browser and returns the
/// dumped DOM as a UTF-8 string.
///
/// The renderer keeps the full [`AppConfig`] it was built from so every
/// setting (browser, safety and beyond) matches the server's real
/// configuration instead of a reconstruction from defaults.
#[derive(Debug, Clone)]
pub struct BrowserRenderer {
    app_config: AppConfig,
    semaphore: Arc<Semaphore>,
}

impl BrowserRenderer {
    /// Create a renderer from application configuration.
    ///
    /// Concurrent renders are bounded by a semaphore sized to
    /// `browser.pool_size` clamped to `1..=8`, so a misconfigured pool size
    /// can neither deadlock every render (0) nor spawn unbounded browsers.
    pub fn new(config: &AppConfig) -> Self {
        let permits = usize::try_from(config.browser.pool_size)
            .unwrap_or(usize::MAX)
            .clamp(1, 8);
        Self {
            app_config: config.clone(),
            semaphore: Arc::new(Semaphore::new(permits)),
        }
    }

    /// Whether the browser backend is enabled.
    pub fn is_enabled(&self) -> bool {
        self.app_config.browser.enabled
    }

    /// Whether the browser is enabled **and** an executable can be resolved.
    ///
    /// Returns `false` (never panics) when no binary is found.
    pub fn is_available(&self) -> bool {
        if !self.app_config.browser.enabled {
            return false;
        }
        self.resolve_executable().is_some()
    }

    /// Build the command line to render `url`, returning the executable path
    /// and its arguments. Returns `None` when no executable can be resolved.
    pub fn build_command(&self, url: &str) -> Option<(PathBuf, Vec<String>)> {
        let executable = self.resolve_executable()?;
        let budget_ms = self.app_config.browser.timeout_seconds.saturating_mul(1000) / 2;
        let args = vec![
            "--headless=new".to_string(),
            "--disable-gpu".to_string(),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
            "--disable-extensions".to_string(),
            "--disable-background-networking".to_string(),
            format!("--virtual-time-budget={budget_ms}"),
            "--dump-dom".to_string(),
            url.to_string(),
        ];
        Some((executable, args))
    }

    /// Render `url` to a DOM string.
    ///
    /// Rejects unsafe URLs (SSRF guard) up front, spawns the browser with a
    /// timeout, captures stdout (lossy UTF-8), caps output at
    /// `max_content_chars * 4` bytes, and returns `AppError::FetchError` on
    /// non-successful exit (including truncated stderr).
    pub async fn render(&self, url: &str) -> Result<String, AppError> {
        is_safe_url(url, &self.config_for_safety())?;

        let Some((executable, args)) = self.build_command(url) else {
            return Err(AppError::FetchError(
                "no Chromium-compatible browser executable found".to_string(),
            ));
        };

        let max_bytes = self.app_config.safety.max_content_chars.saturating_mul(4);
        let timeout = std::time::Duration::from_secs(self.app_config.browser.timeout_seconds);

        // Bound concurrent browsers: wait for a permit before spawning and
        // hold it until this render finishes on every path (success, error
        // and timeout all drop the permit when the function returns).
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| AppError::FetchError("browser semaphore closed".to_string()))?;

        // Batch wrappers (.cmd/.bat) cannot be spawned directly on Windows;
        // route them through cmd.exe. Real browsers are .exe files and take
        // the direct path unchanged.
        let ext = executable
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut command = if ext == "cmd" || ext == "bat" {
            let mut c = TokioCommand::new("cmd.exe");
            c.arg("/c").arg(&executable).args(&args);
            c
        } else {
            let mut c = TokioCommand::new(&executable);
            c.args(&args);
            c
        };
        let mut child = command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| AppError::FetchError(format!("failed to spawn browser: {e}")))?;

        // Drain stderr concurrently so a chatty browser cannot block on a
        // full stderr pipe while nobody reads stdout (and vice versa).
        let mut stderr_handle = child.stderr.take();
        let stderr_task = tokio::spawn(async move {
            if let Some(mut handle) = stderr_handle.take() {
                let mut text = String::new();
                let _ = handle.read_to_string(&mut text).await;
                text
            } else {
                String::new()
            }
        });

        let timeout_result = tokio::time::timeout(timeout, async {
            let mut stdout = child
                .stdout
                .take()
                .ok_or_else(|| AppError::FetchError("failed to capture stdout".to_string()))?;
            let mut bytes = Vec::new();
            stdout
                .read_to_end(&mut bytes)
                .await
                .map_err(|e| AppError::FetchError(format!("failed to read browser stdout: {e}")))?;
            let status = child
                .wait()
                .await
                .map_err(|e| AppError::FetchError(format!("browser wait error: {e}")))?;
            Ok::<(std::process::ExitStatus, Vec<u8>), AppError>((status, bytes))
        })
        .await;

        let (status, bytes) = match timeout_result {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => {
                let _ = child.kill().await;
                let _ = stderr_task.await;
                return Err(e);
            }
            Err(_elapsed) => {
                let _ = child.kill().await;
                let _ = stderr_task.await;
                return Err(AppError::FetchError(format!(
                    "browser render timed out after {timeout:?}"
                )));
            }
        };
        let stderr = stderr_task.await.unwrap_or_default();

        if !status.success() {
            let detail = if stderr.is_empty() {
                String::new()
            } else {
                let truncated: String = stderr.chars().take(500).collect();
                format!(" (stderr: {truncated})")
            };
            return Err(AppError::FetchError(format!(
                "browser exited with code {:?}{detail}",
                status.code()
            )));
        }

        let body = String::from_utf8_lossy(&bytes);
        if body.len() > max_bytes {
            return Ok(body.chars().take(max_bytes).collect::<String>());
        }
        Ok(body.to_string())
    }

    /// Resolve the browser executable path.
    ///
    /// Prefers `chromium_path` when set and existing, then searches `PATH` for
    /// known names, then falls back to standard Windows install paths.
    fn resolve_executable(&self) -> Option<PathBuf> {
        if let Some(path) = &self.app_config.browser.chromium_path {
            if path.exists() {
                return Some(path.clone());
            }
        }

        for name in BROWSER_NAMES {
            if let Some(found) = which_in_path(name) {
                return Some(found);
            }
        }

        for p in WINDOWS_BROWSER_PATHS {
            if Path::new(p).exists() {
                return Some(PathBuf::from(p));
            }
        }

        for p in MACOS_BROWSER_PATHS {
            if Path::new(p).exists() {
                return Some(PathBuf::from(p));
            }
        }

        None
    }

    /// The full [`AppConfig`] this renderer was built from, for the SSRF
    /// guard (`is_safe_url` takes `&AppConfig`).
    fn config_for_safety(&self) -> AppConfig {
        self.app_config.clone()
    }
}

/// Search `PATH` for an executable name without the `which` crate (no new
/// dependency). Mirrors `std::process::Command` resolution manually.
fn which_in_path(name: &str) -> Option<PathBuf> {
    let path_env = std::env::var("PATH").ok()?;
    for dir in std::env::split_paths(&path_env) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        // Windows executable extensions
        for ext in ["exe", "cmd", "bat"] {
            let with_ext = candidate.with_extension(ext);
            if with_ext.is_file() {
                return Some(with_ext);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use tempfile::TempDir;

    fn app_config(enabled: bool) -> AppConfig {
        let mut config = AppConfig::default();
        config.browser.enabled = enabled;
        config.safety.allow_private_hosts = true; // tests run on localhost
        config
    }

    #[test]
    fn test_build_command_contains_headless_and_dump_dom() {
        // Point chromium_path at this test binary (guaranteed to exist on
        // every platform) so the test does not depend on a browser being
        // installed on the machine running it.
        let mut config = app_config(true);
        config.browser.chromium_path = Some(std::env::current_exe().unwrap());
        let renderer = BrowserRenderer::new(&config);
        let Some((_exe, args)) = renderer.build_command("https://example.com") else {
            panic!("expected a command to be built");
        };
        assert!(args.iter().any(|a| a == "--headless=new"));
        assert!(args.iter().any(|a| a == "--dump-dom"));
        assert!(args.iter().any(|a| a == "https://example.com"));
        assert!(args.iter().any(|a| a.starts_with("--virtual-time-budget=")));
    }

    #[test]
    fn test_is_available_false_when_disabled() {
        let renderer = BrowserRenderer::new(&app_config(false));
        assert!(!renderer.is_enabled());
        assert!(!renderer.is_available());
    }

    #[test]
    fn test_render_rejects_private_url_when_not_allowed() {
        let mut config = app_config(true);
        config.safety.allow_private_hosts = false;
        let renderer = BrowserRenderer::new(&config);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(renderer.render("http://127.0.0.1/"));
        assert!(result.is_err());
        match result.err().unwrap() {
            AppError::UnsafeURLError(_) => {}
            other => panic!("expected UnsafeURLError, got {other:?}"),
        }
    }

    #[test]
    fn test_semaphore_clamps_pool_size() {
        for (pool_size, expected) in [(0u32, 1usize), (1, 1), (3, 3), (8, 8), (100, 8)] {
            let mut config = app_config(true);
            config.browser.pool_size = pool_size;
            let renderer = BrowserRenderer::new(&config);
            assert_eq!(
                renderer.semaphore.available_permits(),
                expected,
                "pool_size={pool_size}"
            );
        }
    }

    #[tokio::test]
    async fn test_render_releases_permit_after_failure() {
        // pool_size 1: a failed render (unsafe URL rejected before spawn)
        // must not leak the only permit.
        let mut config = app_config(true);
        config.browser.pool_size = 1;
        config.safety.allow_private_hosts = false;
        let renderer = BrowserRenderer::new(&config);
        let result = renderer.render("http://127.0.0.1/").await;
        assert!(result.is_err());
        assert_eq!(renderer.semaphore.available_permits(), 1);
    }

    #[test]
    fn test_config_for_safety_returns_full_config() {
        let mut config = app_config(true);
        config.network.user_agent = "task047-browser-agent".to_string();
        config.safety.allow_private_hosts = false;
        config.safety.max_content_chars = 777;
        let renderer = BrowserRenderer::new(&config);
        let safety = renderer.config_for_safety();
        assert_eq!(safety.network.user_agent, "task047-browser-agent");
        assert!(!safety.safety.allow_private_hosts);
        assert_eq!(safety.safety.max_content_chars, 777);
        assert!(safety.browser.enabled);
    }

    #[test]
    fn test_build_command_uses_configured_path() {
        let temp_dir = TempDir::new().unwrap();
        let fake_exe = temp_dir.path().join("fake_chrome.exe");
        File::create(&fake_exe).unwrap();

        let mut config = app_config(true);
        config.browser.chromium_path = Some(fake_exe.clone());
        let renderer = BrowserRenderer::new(&config);
        let Some((exe, _args)) = renderer.build_command("https://example.com") else {
            panic!("expected a command");
        };
        assert_eq!(exe, fake_exe);
    }
}
