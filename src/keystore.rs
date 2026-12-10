//! Credential store for rush-search.
//!
//! Keys are resolved in priority order: environment variable first, then the
//! JSON keystore file. The file is hot-reloaded when its mtime changes.

use crate::error::AppError;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tracing::warn;

/// Key → environment variable mapping.
fn env_var_for_key(key: &str) -> Option<&'static str> {
    match key {
        "github_token" => Some("RUSH_SEARCH_GITHUB_TOKEN"),
        "agent_api_key" => Some("RUSH_SEARCH_AGENT_API_KEY"),
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
struct KeystoreInner {
    path: PathBuf,
    values: HashMap<String, String>,
    mtime: Option<SystemTime>,
}

/// Persistent credential store backed by a JSON file (`{key: value}`) plus
/// environment-variable overrides.
#[derive(Debug, Clone)]
pub struct Keystore {
    inner: Arc<Mutex<KeystoreInner>>,
}

impl Keystore {
    /// Create a new keystore for `path`. Never fails: if the file does not
    /// exist yet the store starts empty; if it exists it is loaded so that
    /// [`set`] can merge with current values.
    pub fn new(path: PathBuf) -> Self {
        match Self::load(path.clone()) {
            Ok(ks) => ks,
            Err(_) => Self {
                inner: Arc::new(Mutex::new(KeystoreInner {
                    path,
                    values: HashMap::new(),
                    mtime: None,
                })),
            },
        }
    }

    /// Load the keystore from `path` immediately. Returns an error if the file
    /// exists but contains invalid JSON.
    pub fn load(path: PathBuf) -> Result<Self, AppError> {
        let values = if path.exists() {
            let text = fs::read_to_string(&path).map_err(AppError::IoError)?;
            if text.trim().is_empty() {
                HashMap::new()
            } else {
                serde_json::from_str::<HashMap<String, String>>(&text)
                    .map_err(AppError::SerializeError)?
            }
        } else {
            HashMap::new()
        };
        let mtime = fs::metadata(&path).ok().and_then(|m| m.modified().ok());
        Ok(Self {
            inner: Arc::new(Mutex::new(KeystoreInner {
                path,
                values,
                mtime,
            })),
        })
    }

    /// Resolve a key: environment variable first, then the keystore file.
    /// Hot-reloads the file when its mtime changes.
    pub fn get(&self, key: &str) -> Option<String> {
        // Environment variable always wins.
        if let Some(env_var) = env_var_for_key(key) {
            if let Ok(value) = std::env::var(env_var) {
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if self.should_reload(&inner) {
            if let Err(e) = self.reload_locked(&mut inner) {
                warn!(key, error = %e, "keystore reload failed, keeping previous values");
            }
        }
        inner.values.get(key).cloned()
    }

    /// Set a key/value pair, merging into the current file contents and
    /// writing atomically (temp file + rename).
    pub fn set(&self, key: &str, value: &str) -> Result<(), AppError> {
        // Merge with current file values: reload if changed, then insert.
        let _ = self.reload_if_changed();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.values.insert(key.to_string(), value.to_string());
        self.persist_locked(&mut inner)?;
        Ok(())
    }

    /// Reload the file from disk if its mtime has changed.
    pub fn reload_if_changed(&self) -> Result<bool, AppError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let changed = self.should_reload(&inner);
        if changed {
            self.reload_locked(&mut inner)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Return all known keys without exposing their values.
    pub fn keys(&self) -> Vec<String> {
        let _ = self.reload_if_changed();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.values.keys().cloned().collect()
    }

    fn should_reload(&self, inner: &KeystoreInner) -> bool {
        match fs::metadata(&inner.path).and_then(|m| m.modified()) {
            Ok(mtime) => inner.mtime != Some(mtime),
            Err(_) => inner.mtime.is_some(), // file was deleted
        }
    }

    fn reload_locked(&self, inner: &mut KeystoreInner) -> Result<(), AppError> {
        match fs::metadata(&inner.path).and_then(|m| m.modified()) {
            Ok(mtime) => {
                let text = fs::read_to_string(&inner.path).map_err(AppError::IoError)?;
                let values: HashMap<String, String> = if text.trim().is_empty() {
                    HashMap::new()
                } else {
                    serde_json::from_str(&text).map_err(AppError::SerializeError)?
                };
                inner.values = values;
                inner.mtime = Some(mtime);
                Ok(())
            }
            Err(_) => {
                // File deleted: keep previous values, just clear mtime.
                inner.mtime = None;
                Ok(())
            }
        }
    }

    fn persist_locked(&self, inner: &mut KeystoreInner) -> Result<(), AppError> {
        if let Some(parent) = inner.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(AppError::IoError)?;
            }
        }
        let text = serde_json::to_string_pretty(&inner.values).map_err(AppError::SerializeError)?;
        let temp = inner.path.with_extension("tmp");
        fs::write(&temp, text).map_err(AppError::IoError)?;
        // Atomic replace: on Windows rename over an existing file fails, so
        // remove the destination first.
        if inner.path.exists() {
            fs::remove_file(&inner.path).map_err(AppError::IoError)?;
        }
        fs::rename(&temp, &inner.path).map_err(AppError::IoError)?;
        inner.mtime = fs::metadata(&inner.path)
            .ok()
            .and_then(|m| m.modified().ok());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;
    use tempfile::TempDir;

    static ENV_VAR_MUTEX: Mutex<()> = Mutex::new(());

    fn write_keystore(dir: &TempDir, name: &str, content: &str) -> PathBuf {
        let path = dir.path().join(name);
        fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn test_env_overrides_file() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"github_token":"file-token"}"#);
        let ks = Keystore::new(path.clone());
        let _env_guard = ENV_VAR_MUTEX.lock().unwrap();
        unsafe {
            std::env::set_var("RUSH_SEARCH_GITHUB_TOKEN", "env-token");
        }
        assert_eq!(ks.get("github_token"), Some("env-token".to_string()));
        unsafe {
            std::env::remove_var("RUSH_SEARCH_GITHUB_TOKEN");
        }
        drop(_env_guard);
        drop(ks);
        drop(path);
        let _ = dir;
    }

    #[test]
    fn test_file_value_loaded() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"github_token":"file-token"}"#);
        let ks = Keystore::new(path);
        let _env_guard = ENV_VAR_MUTEX.lock().unwrap();
        unsafe {
            std::env::remove_var("RUSH_SEARCH_GITHUB_TOKEN");
        }
        assert_eq!(ks.get("github_token"), Some("file-token".to_string()));
        drop(_env_guard);
    }

    #[test]
    fn test_hot_reload_on_mtime_change() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"k":"v1"}"#);
        let ks = Keystore::new(path.clone());
        assert_eq!(ks.get("k"), Some("v1".to_string()));
        thread::sleep(Duration::from_millis(10));
        fs::write(&path, r#"{"k":"v2"}"#).unwrap();
        assert_eq!(ks.get("k"), Some("v2".to_string()));
    }

    #[test]
    fn test_invalid_json_keeps_previous_values() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"k":"v1"}"#);
        let ks = Keystore::new(path.clone());
        assert_eq!(ks.get("k"), Some("v1".to_string()));
        fs::write(&path, "{not valid json").unwrap();
        // Should keep previous values and log a warning (not panic).
        assert_eq!(ks.get("k"), Some("v1".to_string()));
    }

    #[test]
    fn test_set_persists_and_atomic() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"a":"1"}"#);
        let ks = Keystore::new(path.clone());
        ks.set("b", "2").unwrap();
        // No temp file left behind.
        assert!(!path.with_extension("tmp").exists());
        assert_eq!(ks.get("a"), Some("1".to_string()));
        assert_eq!(ks.get("b"), Some("2".to_string()));
        // File on disk contains both entries.
        let on_disk = Keystore::load(path).unwrap();
        assert_eq!(on_disk.get("a"), Some("1".to_string()));
        assert_eq!(on_disk.get("b"), Some("2".to_string()));
    }

    #[test]
    fn test_keys_does_not_expose_values() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"github_token":"secret"}"#);
        let ks = Keystore::new(path);
        let keys = ks.keys();
        assert!(keys.contains(&"github_token".to_string()));
        assert_eq!(ks.get("github_token"), Some("secret".to_string()));
        // keys() only returns names, values are not part of the list.
        assert!(!keys.iter().any(|k| k == "secret"));
    }

    #[test]
    fn test_load_missing_file_is_empty() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("missing.json");
        let ks = Keystore::load(path).unwrap();
        assert!(ks.keys().is_empty());
    }

    #[test]
    fn test_load_empty_file_is_empty() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "empty.json", "");
        let ks = Keystore::load(path).unwrap();
        assert!(ks.keys().is_empty());
    }

    #[test]
    fn test_agent_api_key_env_overrides_file() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"agent_api_key":"file-key"}"#);
        let ks = Keystore::new(path.clone());
        let _env_guard = ENV_VAR_MUTEX.lock().unwrap();
        unsafe {
            std::env::set_var("RUSH_SEARCH_AGENT_API_KEY", "env-key");
        }
        assert_eq!(ks.get("agent_api_key"), Some("env-key".to_string()));
        unsafe {
            std::env::remove_var("RUSH_SEARCH_AGENT_API_KEY");
        }
        drop(_env_guard);
        drop(ks);
        drop(path);
        let _ = dir;
    }

    #[test]
    fn test_agent_api_key_file_value_loaded() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"agent_api_key":"file-key"}"#);
        let ks = Keystore::new(path);
        let _env_guard = ENV_VAR_MUTEX.lock().unwrap();
        unsafe {
            std::env::remove_var("RUSH_SEARCH_AGENT_API_KEY");
        }
        assert_eq!(ks.get("agent_api_key"), Some("file-key".to_string()));
        drop(_env_guard);
    }
}
