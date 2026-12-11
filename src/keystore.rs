//! Credential store for rush-search.
//!
//! Keys are resolved in priority order: environment variable first, then the
//! JSON keystore file. The file is hot-reloaded when its mtime changes.

use crate::error::AppError;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tracing::warn;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

static TEMP_FILE_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn parse_values(text: &str) -> Result<HashMap<String, String>, AppError> {
    if text.trim().is_empty() {
        Ok(HashMap::new())
    } else {
        serde_json::from_str::<HashMap<String, String>>(text).map_err(AppError::SerializeError)
    }
}

struct DiskSnapshot {
    values: HashMap<String, String>,
    mtime: Option<SystemTime>,
}

fn read_disk_values(path: &Path) -> Result<Option<DiskSnapshot>, AppError> {
    let mtime = fs::metadata(path).ok().and_then(|m| m.modified().ok());
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(DiskSnapshot {
            values: parse_values(&text)?,
            mtime,
        })),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(AppError::IoError(e)),
    }
}

#[cfg(unix)]
fn ensure_parent_dir(parent: &Path) -> Result<(), AppError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(AppError::IoError)
}

#[cfg(not(unix))]
fn ensure_parent_dir(parent: &Path) -> Result<(), AppError> {
    fs::create_dir_all(parent).map_err(AppError::IoError)
}

fn temp_path_for(dest: &Path) -> PathBuf {
    let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = dest
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "keystore.json".to_string());
    dest.with_file_name(format!(".{file_name}.tmp-{}-{counter}", std::process::id()))
}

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
        let (values, mtime) = match read_disk_values(&path)? {
            Some(snapshot) => (snapshot.values, snapshot.mtime),
            None => (HashMap::new(), None),
        };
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
    ///
    /// Fail-closed on write: the file is re-read and parsed from disk before
    /// merging (not just checked by mtime). If it exists but is unreadable or
    /// is not a JSON object of strings, this returns `Err` immediately and
    /// leaves the file byte-for-byte untouched. If it does not exist, merging
    /// starts from the values currently held in memory.
    pub fn set(&self, key: &str, value: &str) -> Result<(), AppError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let base = match read_disk_values(&inner.path)? {
            Some(snapshot) => snapshot.values,
            None => inner.values.clone(),
        };
        let previous_values = inner.values.clone();
        let previous_mtime = inner.mtime;
        inner.values = base;
        inner.values.insert(key.to_string(), value.to_string());
        if let Err(e) = self.persist_locked(&mut inner) {
            inner.values = previous_values;
            inner.mtime = previous_mtime;
            return Err(e);
        }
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
        match read_disk_values(&inner.path)? {
            Some(snapshot) => {
                inner.values = snapshot.values;
                inner.mtime = snapshot.mtime;
                Ok(())
            }
            None => {
                // File deleted: keep previous values, just clear mtime.
                inner.mtime = None;
                Ok(())
            }
        }
    }

    fn persist_locked(&self, inner: &mut KeystoreInner) -> Result<(), AppError> {
        if let Some(parent) = inner.path.parent() {
            if !parent.as_os_str().is_empty() {
                ensure_parent_dir(parent)?;
            }
        }
        let text = serde_json::to_string_pretty(&inner.values).map_err(AppError::SerializeError)?;
        let (mut temp_file, temp_path) = {
            let mut created = None;
            for _ in 0..16 {
                let candidate = temp_path_for(&inner.path);
                let mut options = OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                options.mode(0o600);
                match options.open(&candidate) {
                    Ok(file) => {
                        created = Some((file, candidate));
                        break;
                    }
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(AppError::IoError(e)),
                }
            }
            match created {
                Some(pair) => pair,
                None => {
                    return Err(AppError::IoError(std::io::Error::new(
                        ErrorKind::AlreadyExists,
                        "could not create a unique keystore temp file",
                    )));
                }
            }
        };
        let write_result: Result<(), AppError> = (|| {
            temp_file.write_all(text.as_bytes())?;
            temp_file.sync_all()?;
            #[cfg(unix)]
            fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600))?;
            Ok(())
        })();
        if let Err(e) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(e);
        }
        drop(temp_file);
        // Rename directly over the destination (never removed first), so the
        // destination is never missing and stays intact if the rename fails.
        if let Err(e) = fs::rename(&temp_path, &inner.path) {
            let _ = fs::remove_file(&temp_path);
            return Err(AppError::IoError(e));
        }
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

    fn sorted_entry_names(dir: &TempDir) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn test_set_fails_and_preserves_file_corrupt_from_start() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", "{not valid json");
        let original = fs::read(&path).unwrap();
        let ks = Keystore::new(path.clone());
        assert!(ks.set("b", "2").is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(ks.get("b"), None);
        assert_eq!(sorted_entry_names(&dir), vec!["keystore.json".to_string()]);
    }

    #[test]
    fn test_set_fails_and_preserves_file_corrupted_after_load() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"a":"1"}"#);
        let ks = Keystore::new(path.clone());
        assert_eq!(ks.get("a"), Some("1".to_string()));
        fs::write(&path, "{corrupted externally").unwrap();
        let corrupted = fs::read(&path).unwrap();
        assert!(ks.set("b", "2").is_err());
        assert_eq!(fs::read(&path).unwrap(), corrupted);
        assert_eq!(ks.get("a"), Some("1".to_string()));
        assert_eq!(ks.get("b"), None);
        assert_eq!(sorted_entry_names(&dir), vec!["keystore.json".to_string()]);
    }

    #[test]
    fn test_set_fails_when_file_is_not_object_of_strings() {
        for content in [r#"["a"]"#, r#"{"a":123}"#, r#""just a string""#] {
            let dir = TempDir::new().unwrap();
            let path = write_keystore(&dir, "keystore.json", content);
            let original = fs::read(&path).unwrap();
            let ks = Keystore::new(path.clone());
            assert!(ks.set("b", "2").is_err(), "set must fail for {content}");
            assert_eq!(fs::read(&path).unwrap(), original);
        }
    }

    #[test]
    fn test_set_creates_missing_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("keystore.json");
        let ks = Keystore::new(path.clone());
        ks.set("a", "1").unwrap();
        ks.set("b", "2").unwrap();
        let on_disk = Keystore::load(path).unwrap();
        assert_eq!(on_disk.get("a"), Some("1".to_string()));
        assert_eq!(on_disk.get("b"), Some("2".to_string()));
        assert_eq!(sorted_entry_names(&dir), vec!["keystore.json".to_string()]);
    }

    #[test]
    fn test_set_merges_existing_file_twice() {
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"a":"1"}"#);
        let ks = Keystore::new(path.clone());
        ks.set("b", "2").unwrap();
        ks.set("c", "3").unwrap();
        assert_eq!(ks.get("a"), Some("1".to_string()));
        assert_eq!(ks.get("b"), Some("2".to_string()));
        let on_disk = Keystore::load(path).unwrap();
        assert_eq!(on_disk.get("a"), Some("1".to_string()));
        assert_eq!(on_disk.get("b"), Some("2".to_string()));
        assert_eq!(on_disk.get("c"), Some("3".to_string()));
        assert_eq!(sorted_entry_names(&dir), vec!["keystore.json".to_string()]);
    }

    #[test]
    fn test_persist_failure_when_parent_is_file_leaves_no_temp() {
        let dir = TempDir::new().unwrap();
        let blocker = dir.path().join("blocker");
        fs::write(&blocker, "keep-me").unwrap();
        let path = blocker.join("keystore.json");
        let ks = Keystore::new(path);
        assert!(ks.set("b", "2").is_err());
        assert_eq!(fs::read_to_string(&blocker).unwrap(), "keep-me");
        assert_eq!(sorted_entry_names(&dir), vec!["blocker".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn test_unix_set_replaces_0644_file_with_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let path = write_keystore(&dir, "keystore.json", r#"{"a":"1"}"#);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let ks = Keystore::new(path.clone());
        ks.set("b", "2").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn test_unix_set_creates_parent_dir_0700_and_file_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let parent = dir.path().join("new-parent");
        let path = parent.join("keystore.json");
        let ks = Keystore::new(path.clone());
        ks.set("a", "1").unwrap();
        let parent_mode = fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
        assert_eq!(parent_mode, 0o700);
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
    }
}
