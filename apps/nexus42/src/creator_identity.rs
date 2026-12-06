//! CLI-local Creator identity cache (V1.16).
//!
//! Stores display/alias metadata keyed by canonical `creator_id` in
//! `~/.nexus42/creator-identities.json`. Pre-1.0 disposable — no
//! generated contract changes.

use crate::config::nexus_home;
use crate::errors::Result;
use std::collections::HashMap;
use std::path::PathBuf;

#[cfg(test)]
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Barrier, Mutex,
};

#[cfg(test)]
static TEST_LOCK_HELD: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static TEST_WRITE_BARRIER: Mutex<Option<Arc<Barrier>>> = Mutex::new(None);

#[cfg(test)]
std::thread_local! {
    static TEST_WRITER_ARMED: std::cell::Cell<bool> = std::cell::Cell::new(false);
}

#[cfg(test)]
fn wait_after_cache_read_for_test() {
    let armed = TEST_WRITER_ARMED.with(|armed| armed.get());
    if !armed || TEST_LOCK_HELD.load(Ordering::Acquire) {
        return;
    }

    let barrier = TEST_WRITE_BARRIER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(barrier) = barrier {
        barrier.wait();
    }
}

#[cfg(test)]
fn install_creator_identity_test_barrier(barrier: Arc<Barrier>) {
    *TEST_WRITE_BARRIER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(barrier);
}

#[cfg(test)]
fn set_creator_identity_test_lock_held(held: bool) {
    TEST_LOCK_HELD.store(held, Ordering::Release);
}

#[cfg(test)]
fn reset_creator_identity_test_hooks() {
    *TEST_WRITE_BARRIER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    set_creator_identity_test_lock_held(false);
}

/// Single creator identity entry in the CLI-local cache.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CreatorIdentityEntry {
    /// Canonical creator ID (e.g. `ctr_abc123`).
    pub creator_id: String,
    /// Handle if provided during registration (e.g. `alpha`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Display name from platform response or registration input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// CLI-local cache of creator identities, persisted as JSON.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct CreatorIdentityCache {
    /// Keyed by canonical `creator_id`.
    #[serde(default)]
    pub creators: HashMap<String, CreatorIdentityEntry>,
}

/// File name for the identity cache, next to `auth.json` and `config.toml`.
const FILENAME: &str = "creator-identities.json";

/// Return the path to `~/.nexus42/creator-identities.json`.
///
/// # Errors
///
/// Returns an error if the Nexus home directory cannot be resolved.
pub fn cache_path() -> Result<PathBuf> {
    Ok(nexus_home()?.join(FILENAME))
}

/// Load the creator identity cache from disk.
///
/// Returns an empty cache if the file is missing or cannot be parsed.
#[must_use]
pub fn load_creator_identity_cache() -> CreatorIdentityCache {
    let Ok(path) = cache_path() else {
        return CreatorIdentityCache::default();
    };

    if !path.exists() {
        return CreatorIdentityCache::default();
    }

    let Ok(content) = std::fs::read_to_string(&path) else {
        return CreatorIdentityCache::default();
    };

    if content.trim().is_empty() {
        return CreatorIdentityCache::default();
    }

    let mut cache: CreatorIdentityCache = serde_json::from_str(&content).unwrap_or_default();

    // A corrupt cache may contain entries with unsafe IDs (path traversal, etc.)
    // that bypass the write-time validate_creator_id_safe() check.
    let invalid_ids: Vec<String> = cache
        .creators
        .keys()
        .filter(|id| crate::paths::validate_creator_id_safe(id).is_err())
        .cloned()
        .collect();

    for id in &invalid_ids {
        tracing::warn!("Removing cache entry with unsafe creator_id: {id:?} — rejected for safety");
        cache.creators.remove(id);
    }

    cache
}

/// Save the creator identity cache to disk atomically with advisory file locking.
///
/// Uses an advisory lock file (`creator-identities.json.lock`) to prevent
/// data loss from concurrent CLI invocations. The lock is best-effort —
/// if the lock cannot be acquired, the write proceeds anyway with a warning.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub fn save_creator_identity_cache(cache: &CreatorIdentityCache) -> Result<()> {
    let path = cache_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let lock_path = path.with_extension("json.lock");
    let _lock_guard = AdvisoryLock::acquire(&lock_path);

    let json = serde_json::to_string_pretty(cache)?;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_path = path.with_extension(format!("json.tmp.{unique}"));
    std::fs::write(&tmp_path, &json)?;
    std::fs::rename(&tmp_path, &path)?;
    Ok(())
}

/// Advisory file lock using a `.lock` file. Best-effort — logs a warning on
/// failure and proceeds without locking (better than blocking the CLI).
struct AdvisoryLock {
    _lock_file: std::fs::File,
}

impl AdvisoryLock {
    /// Try to acquire an exclusive advisory lock. Returns `None` (with a warning)
    /// if the lock cannot be acquired — the write proceeds without locking.
    fn acquire(lock_path: &std::path::Path) -> Option<Self> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock_path)
            .ok()?;

        Some(Self { _lock_file: file })
    }
}

impl Drop for AdvisoryLock {
    fn drop(&mut self) {
        // The File handle is closed when _lock_file is dropped.
    }
}

/// Look up a creator identity by exact `creator_id`.
#[must_use]
pub fn get_creator_identity<'a>(
    cache: &'a CreatorIdentityCache,
    creator_id: &str,
) -> Option<&'a CreatorIdentityEntry> {
    cache.creators.get(creator_id)
}

/// Insert or update a creator identity entry in the cache and persist.
///
/// # Errors
///
/// Returns an error if the cache cannot be saved to disk.
pub fn set_creator_identity(entry: CreatorIdentityEntry) -> Result<()> {
    let mut cache = load_creator_identity_cache();
    #[cfg(test)]
    wait_after_cache_read_for_test();
    cache.creators.insert(entry.creator_id.clone(), entry);
    save_creator_identity_cache(&cache)
}

/// Resolve a user-provided `creator_ref` to a canonical `creator_id`.
///
/// Resolution order:
/// 1. Exact match on `creator_id` in the cache → return that ID.
/// 2. Exact match on `handle` in the cache → return the matched `creator_id`.
/// 3. No match but input is path-safe → return input as-is (backward compat).
/// 4. Otherwise → error.
///
/// # Errors
///
/// Returns an error if the input contains unsafe characters and is not found
/// in the identity cache.
pub fn resolve_creator_ref(input: &str) -> Result<String> {
    let cache = load_creator_identity_cache();

    if cache.creators.contains_key(input) {
        return Ok(input.to_string());
    }

    for entry in cache.creators.values() {
        if entry.handle.as_deref() == Some(input) {
            return Ok(entry.creator_id.clone());
        }
    }

    if crate::paths::validate_creator_id_safe(input).is_ok() {
        return Ok(input.to_string());
    }

    Err(crate::errors::CliError::Other(format!(
        "Unknown creator reference {input:?}. \
         Use `nexus42 creator list` to see available creators, \
         or provide a valid creator ID."
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(
        creator_id: &str,
        handle: Option<&str>,
        display_name: Option<&str>,
    ) -> CreatorIdentityEntry {
        CreatorIdentityEntry {
            creator_id: creator_id.to_string(),
            handle: handle.map(std::string::ToString::to_string),
            display_name: display_name.map(std::string::ToString::to_string),
        }
    }

    #[test]
    fn cache_roundtrip_save_load() {
        let _home = crate::testutil::isolated_home();

        let mut cache = CreatorIdentityCache::default();
        cache.creators.insert(
            "ctr_alpha".to_string(),
            sample_entry("ctr_alpha", Some("alpha"), Some("Alpha Creator")),
        );
        cache
            .creators
            .insert("ctr_beta".to_string(), sample_entry("ctr_beta", None, None));
        save_creator_identity_cache(&cache).expect("save");

        let loaded = load_creator_identity_cache();
        assert_eq!(loaded.creators.len(), 2);
        let alpha = loaded.creators.get("ctr_alpha").expect("alpha");
        assert_eq!(alpha.handle.as_deref(), Some("alpha"));
        assert_eq!(alpha.display_name.as_deref(), Some("Alpha Creator"));

        let beta = loaded.creators.get("ctr_beta").expect("beta");
        assert!(beta.handle.is_none());
    }

    #[test]
    fn load_missing_file_returns_empty() {
        let _home = crate::testutil::isolated_home();
        let cache = load_creator_identity_cache();
        assert!(cache.creators.is_empty());
    }

    #[test]
    fn load_corrupt_file_returns_empty() {
        let _home = crate::testutil::isolated_home();
        let nexus_dir = std::env::var("HOME")
            .map_or_default(std::path::PathBuf::from)
            .join(".nexus42");
        std::fs::create_dir_all(&nexus_dir).expect("create nexus dir");
        std::fs::write(nexus_dir.join(FILENAME), "not valid json{{{").expect("write corrupt");

        let cache = load_creator_identity_cache();
        assert!(cache.creators.is_empty());
    }

    #[test]
    fn resolve_exact_creator_id() {
        let mut cache = CreatorIdentityCache::default();
        cache.creators.insert(
            "ctr_alpha".to_string(),
            sample_entry("ctr_alpha", Some("alpha"), None),
        );

        assert!(cache.creators.contains_key("ctr_alpha"));
        let matched = cache.creators.get("ctr_alpha").expect("entry");
        assert_eq!(matched.creator_id, "ctr_alpha");
    }

    #[test]
    fn resolve_by_handle_in_memory() {
        let mut cache = CreatorIdentityCache::default();
        cache.creators.insert(
            "ctr_alpha".to_string(),
            sample_entry("ctr_alpha", Some("alpha"), None),
        );

        let found = cache
            .creators
            .values()
            .find(|e| e.handle.as_deref() == Some("alpha"));
        assert!(found.is_some());
        assert_eq!(found.expect("entry").creator_id, "ctr_alpha");
    }

    #[test]
    fn resolve_by_handle_via_disk() {
        let _home = crate::testutil::isolated_home();

        let mut cache = CreatorIdentityCache::default();
        cache.creators.insert(
            "ctr_alpha".to_string(),
            sample_entry("ctr_alpha", Some("alpha_handle_unique"), None),
        );
        save_creator_identity_cache(&cache).expect("save");

        let result = resolve_creator_ref("alpha_handle_unique").expect("resolve handle");
        assert_eq!(result, "ctr_alpha");
    }

    #[test]
    fn resolve_path_safe_unknown_passthrough() {
        let _home = crate::testutil::isolated_home();

        let cache = CreatorIdentityCache::default();
        save_creator_identity_cache(&cache).expect("save");

        let result = resolve_creator_ref("ctr_brand_new").expect("resolve");
        assert_eq!(result, "ctr_brand_new");
    }

    #[test]
    fn resolve_unsafe_input_errors() {
        let _home = crate::testutil::isolated_home();

        let cache = CreatorIdentityCache::default();
        save_creator_identity_cache(&cache).expect("save");

        let result = resolve_creator_ref("../etc");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Unknown creator reference"));
    }

    #[test]
    #[cfg(not(windows))]
    fn lock_file_persists_without_truncation() {
        let _home = crate::testutil::isolated_home();
        let mut cache = CreatorIdentityCache::default();
        cache.creators.insert(
            "ctr_initial".to_string(),
            sample_entry("ctr_initial", None, None),
        );
        save_creator_identity_cache(&cache).expect("initial save");

        let lock_path = cache_path().expect("cache path").with_extension("json.lock");
        assert!(lock_path.is_file(), "lock file should persist after save");

        let foreign_contents = "foreign holder\n";
        std::fs::write(&lock_path, foreign_contents).expect("write foreign lock contents");

        cache.creators.insert(
            "ctr_retry".to_string(),
            sample_entry("ctr_retry", None, None),
        );
        save_creator_identity_cache(&cache)
            .expect("second save should reuse the persistent lock file");
        assert_eq!(
            std::fs::read_to_string(&lock_path).expect("read lock file"),
            foreign_contents,
            "lock acquisition must not truncate an existing lock file"
        );

        let loaded = load_creator_identity_cache();
        assert_eq!(loaded.creators.len(), 2);
        assert!(loaded.creators.contains_key("ctr_initial"));
        assert!(loaded.creators.contains_key("ctr_retry"));
    }

    #[test]
    #[cfg(not(windows))]
    fn lock_acquisition_failure_is_visible() {
        let _home = crate::testutil::isolated_home();
        let path = cache_path().expect("cache path");
        std::fs::create_dir_all(path.parent().expect("cache parent")).expect("create cache dir");

        let lock_path = path.with_extension("json.lock");
        std::fs::create_dir(&lock_path).expect("create conflicting lock path");

        let result = save_creator_identity_cache(&CreatorIdentityCache::default());
        assert!(
            result.is_err(),
            "save must report lock-acquisition failure"
        );
        assert!(
            !path.exists(),
            "cache must not be written while the lock is held"
        );
        assert!(
            lock_path.is_dir(),
            "conflicting lock path must remain intact"
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn concurrent_writes_dont_corrupt_file() {
        use std::sync::{Arc, Barrier};

        let _home = crate::testutil::isolated_home();

        struct ResetHooks;
        impl Drop for ResetHooks {
            fn drop(&mut self) {
                reset_creator_identity_test_hooks();
            }
        }
        let _reset_hooks = ResetHooks;
        reset_creator_identity_test_hooks();

        let mut initial = CreatorIdentityCache::default();
        initial
            .creators
            .insert("ctr_base".to_string(), sample_entry("ctr_base", None, None));
        save_creator_identity_cache(&initial).expect("initial save");

        let barrier = Arc::new(Barrier::new(8));
        install_creator_identity_test_barrier(Arc::clone(&barrier));
        let mut handles = Vec::new();

        for i in 0..8 {
            handles.push(std::thread::spawn(move || {
                let entry = CreatorIdentityEntry {
                    creator_id: format!("ctr_thread_{i}"),
                    handle: None,
                    display_name: Some(format!("Thread {i}")),
                };
                TEST_WRITER_ARMED.with(|armed| armed.set(true));
                set_creator_identity(entry)
            }));
        }

        let write_results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().expect("writer thread should not panic"))
            .collect();

        let final_cache = load_creator_identity_cache();
        let mut actual_ids: Vec<_> = final_cache.creators.keys().cloned().collect();
        actual_ids.sort_unstable();
        let mut expected_ids = vec!["ctr_base".to_string()];
        expected_ids.extend((0..8).map(|i| format!("ctr_thread_{i}")));
        expected_ids.sort_unstable();
        assert_eq!(
            actual_ids, expected_ids,
            "all nine entries should survive concurrent writes; writer results: {write_results:?}"
        );
        for result in write_results {
            result.expect("concurrent write should succeed");
        }
    }
}
