//! CLI-local Creator identity cache (V1.16).
//!
//! Stores display/alias metadata keyed by canonical `creator_id` in
//! `~/.nexus42/creator-identities.json`. Pre-1.0 disposable — no
//! generated contract changes.

use crate::config::nexus_home;
use crate::errors::Result;
use std::collections::HashMap;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(all(test, not(windows)))]
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Barrier, Mutex,
};

#[cfg(all(test, not(windows)))]
static TEST_WRITE_BARRIER: Mutex<Option<Arc<Barrier>>> = Mutex::new(None);

#[cfg(all(test, not(windows)))]
static TEST_BARRIER_REACHED: AtomicUsize = AtomicUsize::new(0);

#[cfg(all(test, not(windows)))]
std::thread_local! {
    static TEST_WRITER_ARMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_LOCK_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(test, not(windows)))]
fn wait_after_cache_read_for_test() {
    let armed = TEST_WRITER_ARMED.with(std::cell::Cell::get);
    if !armed || TEST_LOCK_HELD.with(std::cell::Cell::get) {
        return;
    }

    let barrier = TEST_WRITE_BARRIER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(barrier) = barrier {
        barrier.wait();
        TEST_BARRIER_REACHED.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(all(test, not(windows)))]
fn install_creator_identity_test_barrier(barrier: Arc<Barrier>) {
    *TEST_WRITE_BARRIER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(barrier);
}

#[cfg(all(test, not(windows)))]
fn set_creator_identity_test_lock_held(held: bool) {
    TEST_LOCK_HELD.with(|lock_held| lock_held.set(held));
}

#[cfg(all(test, not(windows)))]
fn reset_creator_identity_test_hooks() {
    *TEST_WRITE_BARRIER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    TEST_BARRIER_REACHED.store(0, Ordering::SeqCst);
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
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);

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
    cache_path()
        .and_then(|path| load_creator_identity_cache_from_path(&path, false))
        .unwrap_or_default()
}

// Mutation callers distinguish a missing cache from an existing cache that
// cannot be read. Corrupt or non-UTF-8 bytes are quarantined before reset so the
// original bytes survive without a timestamp collision overwriting an older copy.
fn load_creator_identity_cache_for_mutation(path: &Path) -> Result<CreatorIdentityCache> {
    load_creator_identity_cache_from_path(path, true)
}

fn load_creator_identity_cache_from_path(
    path: &Path,
    repair_corrupt: bool,
) -> Result<CreatorIdentityCache> {
    let mut cache: CreatorIdentityCache = match std::fs::read(path) {
        Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => CreatorIdentityCache::default(),
        Ok(bytes) => match std::str::from_utf8(&bytes) {
            Ok(content) => match serde_json::from_str(content) {
                Ok(cache) => cache,
                Err(error) if repair_corrupt => {
                    tracing::warn!(
                        "Creator identity cache at {} is corrupt: {error}; quarantining",
                        path.display()
                    );
                    quarantine_corrupt_cache(path, &bytes)?;
                    CreatorIdentityCache::default()
                }
                Err(_) => CreatorIdentityCache::default(),
            },
            Err(_) if repair_corrupt => {
                tracing::warn!(
                    "Creator identity cache at {} is not valid UTF-8; quarantining",
                    path.display()
                );
                quarantine_corrupt_cache(path, &bytes)?;
                CreatorIdentityCache::default()
            }
            Err(_) => CreatorIdentityCache::default(),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            CreatorIdentityCache::default()
        }
        Err(error) => return Err(error.into()),
    };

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

    #[cfg(all(test, not(windows)))]
    wait_after_cache_read_for_test();
    Ok(cache)
}

fn quarantine_corrupt_cache(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let quarantine_path = path.with_extension(format!("json.corrupt.{unique}.{sequence}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&quarantine_path)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes) {
                    let _ = std::fs::remove_file(&quarantine_path);
                    return Err(error.into());
                }
                drop(file);
                std::fs::remove_file(path)?;
                tracing::warn!(
                    "Quarantined corrupt creator identity cache at {}",
                    quarantine_path.display()
                );
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!(
            "could not allocate a quarantine path for {}",
            path.display()
        ),
    )
    .into())
}

/// Save the creator identity cache to disk atomically under an exclusive file lock.
///
/// Uses a persistent lock file (`creator-identities.json.lock`) to prevent
/// data loss from concurrent CLI invocations. Lock acquisition polls for up
/// to five seconds and returns an error naming the lock path on timeout.
///
/// # Errors
///
/// Returns an error if the lock cannot be acquired or the cache cannot be written.
pub fn save_creator_identity_cache(cache: &CreatorIdentityCache) -> Result<()> {
    let path = cache_path()?;
    let _lock_guard = CacheLock::acquire(&path)?;
    save_creator_identity_cache_unlocked(&path, cache)
}

// The caller must hold the cache lock for `path`.
fn save_creator_identity_cache_unlocked(path: &Path, cache: &CreatorIdentityCache) -> Result<()> {
    let json = serde_json::to_string_pretty(cache)?;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_path = path.with_extension(format!("json.tmp.{unique}"));
    std::fs::write(&tmp_path, &json)?;
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Exclusive OS file lock using a persistent sibling `.lock` file.
struct CacheLock {
    lock_file: File,
}

impl CacheLock {
    fn acquire(cache_path: &Path) -> Result<Self> {
        Self::acquire_with_timeout(cache_path, LOCK_TIMEOUT)
    }

    fn acquire_with_timeout(cache_path: &Path, timeout: Duration) -> Result<Self> {
        let lock_path = cache_path.with_extension("json.lock");
        if let Some(parent) = lock_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    let now = Instant::now();
                    if now >= deadline {
                        let error = std::io::Error::new(
                            std::io::ErrorKind::WouldBlock,
                            format!(
                                "timed out after {timeout:?} waiting for creator identity cache lock at {}",
                                lock_path.display()
                            ),
                        );
                        return Err(error.into());
                    }
                    std::thread::sleep(
                        LOCK_POLL_INTERVAL.min(deadline.saturating_duration_since(now)),
                    );
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        #[cfg(all(test, not(windows)))]
        set_creator_identity_test_lock_held(true);

        Ok(Self { lock_file: file })
    }
}

impl Drop for CacheLock {
    fn drop(&mut self) {
        // Clear the marker before another thread can acquire the lock.
        #[cfg(all(test, not(windows)))]
        set_creator_identity_test_lock_held(false);
        let _ = self.lock_file.unlock();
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
/// Returns an error if the lock cannot be acquired or the cache cannot be saved to disk.
pub fn set_creator_identity(entry: CreatorIdentityEntry) -> Result<()> {
    let path = cache_path()?;
    let _lock_guard = CacheLock::acquire(&path)?;
    let mut cache = load_creator_identity_cache_for_mutation(&path)?;
    cache.creators.insert(entry.creator_id.clone(), entry);
    save_creator_identity_cache_unlocked(&path, &cache)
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

    #[cfg(not(windows))]
    fn assert_empty_cache_self_heals(contents: &str) {
        let path = cache_path().expect("cache path");
        std::fs::create_dir_all(path.parent().expect("cache parent")).expect("create cache dir");
        std::fs::write(&path, contents).expect("write empty cache");

        set_creator_identity(sample_entry("ctr_healed", Some("healed"), None))
            .expect("empty cache should self-heal on mutation");

        let loaded = load_creator_identity_cache();
        assert!(
            loaded.creators.contains_key("ctr_healed"),
            "the healing mutation should be persisted"
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn empty_cache_file_self_heals_on_mutation() {
        let _home = crate::testutil::isolated_home();
        assert_empty_cache_self_heals("");
    }

    #[test]
    #[cfg(not(windows))]
    fn whitespace_cache_file_self_heals_on_mutation() {
        let _home = crate::testutil::isolated_home();
        assert_empty_cache_self_heals(" \n\t ");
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
    fn repeated_saves_keep_all_entries() {
        let _home = crate::testutil::isolated_home();
        let mut cache = CreatorIdentityCache::default();
        cache.creators.insert(
            "ctr_initial".to_string(),
            sample_entry("ctr_initial", None, None),
        );
        save_creator_identity_cache(&cache).expect("initial save");

        cache.creators.insert(
            "ctr_retry".to_string(),
            sample_entry("ctr_retry", None, None),
        );
        save_creator_identity_cache(&cache)
            .expect("second save should reuse the persistent lock file");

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
        assert!(result.is_err(), "save must report lock-acquisition failure");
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
    fn cache_lock_owns_os_lock_until_drop() {
        let home = tempfile::tempdir().expect("create lock-test home");
        let path = home.path().join(FILENAME);
        let lock = CacheLock::acquire(&path).expect("acquire cache lock");
        let lock_path = path.with_extension("json.lock");
        let contender = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .expect("open separate lock handle");

        assert!(
            contender.try_lock().is_err(),
            "a separate handle must not acquire an already-held cache lock"
        );
        drop(lock);
        contender
            .try_lock()
            .expect("the lock must be available after CacheLock is dropped");
    }

    #[test]
    #[cfg(unix)]
    fn cache_lock_times_out_with_lock_path() {
        use std::sync::mpsc;
        use std::thread;

        let home = tempfile::tempdir().expect("create lock-timeout home");
        let path = home.path().join(FILENAME);
        let _holder = CacheLock::acquire(&path).expect("acquire initial cache lock");
        let (sender, receiver) = mpsc::channel();
        let contender_path = path.clone();

        thread::spawn(move || {
            let started = Instant::now();
            let result =
                CacheLock::acquire_with_timeout(&contender_path, Duration::from_millis(25))
                    .map(|_| ());
            let elapsed = started.elapsed();
            let _ = sender.send((result, elapsed));
        });

        let (result, elapsed) = receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap_or_else(|error| {
                panic!("contended cache lock did not return within 1 second: {error}");
            });
        assert!(
            elapsed >= Duration::from_millis(20),
            "timeout returned before its 25ms budget: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "timeout exceeded the independent 1s deadline: {elapsed:?}"
        );

        let error = result.expect_err("contended cache lock must time out");
        let display = error.to_string();
        assert!(display.contains("timed out"), "unexpected error: {display}");
        assert!(
            display.contains(&path.with_extension("json.lock").display().to_string()),
            "timeout error must name the lock path: {display}"
        );
    }

    #[cfg(not(windows))]
    fn assert_quarantined_cache_heals(corrupt: &[u8]) {
        let _home = crate::testutil::isolated_home();
        let path = cache_path().expect("cache path");
        std::fs::create_dir_all(path.parent().expect("cache parent")).expect("create cache dir");
        std::fs::write(&path, corrupt).expect("write corrupt cache");

        set_creator_identity(sample_entry("ctr_new", None, None))
            .expect("mutating a corrupt cache must quarantine it and self-heal");
        let live: CreatorIdentityCache =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read repaired cache"))
                .expect("parse repaired cache");
        assert!(live.creators.contains_key("ctr_new"));

        let parent = path.parent().expect("cache parent");
        let quarantined: Vec<PathBuf> = std::fs::read_dir(parent)
            .expect("read cache directory")
            .map(|entry| entry.expect("cache directory entry").path())
            .filter(|entry| {
                entry
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("creator-identities.json.corrupt."))
            })
            .collect();
        assert_eq!(
            quarantined.len(),
            1,
            "corrupt bytes must be quarantined once"
        );
        assert_eq!(
            std::fs::read(&quarantined[0]).expect("read quarantined cache"),
            corrupt,
            "quarantine must preserve the exact corrupt bytes"
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn set_quarantines_corrupt_cache_and_heals() {
        assert_quarantined_cache_heals(b"not valid json{{{");
    }

    #[test]
    #[cfg(not(windows))]
    fn set_quarantines_non_utf8_cache_and_heals() {
        assert_quarantined_cache_heals(&[0xFF, 0xFE, b'{']);
    }

    #[test]
    #[cfg(not(windows))]
    fn concurrent_writes_dont_corrupt_file() {
        use std::process::Command;
        use std::thread;
        use std::time::{Duration, Instant};

        const CHILD_ENV: &str = "NEXUS42_CREATOR_IDENTITY_CONCURRENCY_CHILD";
        const SENTINEL_ENV: &str = "NEXUS42_CREATOR_IDENTITY_CONCURRENCY_SENTINEL";
        const TEST_NAME: &str = "creator_identity::tests::concurrent_writes_dont_corrupt_file";

        if std::env::var_os(CHILD_ENV).is_some() {
            run_concurrent_writes_scenario();
            let sentinel = std::env::var_os(SENTINEL_ENV).expect("child sentinel path");
            std::fs::write(sentinel, b"passed").expect("write child success sentinel");
            return;
        }

        let home = tempfile::tempdir().expect("create private concurrent-test home");
        let sentinel = home.path().join("concurrent-writes-passed");
        let mut command = Command::new(std::env::current_exe().expect("current test binary"));
        command
            .args(["--exact", TEST_NAME])
            .env("HOME", home.path())
            .env(CHILD_ENV, "1")
            .env(SENTINEL_ENV, &sentinel);
        let mut child = command.spawn().expect("spawn concurrent writer child");
        let deadline = Instant::now() + Duration::from_secs(30);

        loop {
            if let Some(status) = child.try_wait().expect("check concurrent writer child") {
                assert!(
                    status.success(),
                    "concurrent writer child failed with {status}"
                );
                assert!(
                    sentinel.is_file(),
                    "concurrent writer child exited without running the scenario"
                );
                return;
            }

            let now = Instant::now();
            if now >= deadline {
                let _ = child.kill();
                let status = child.wait().expect("reap timed out creator-cache child");
                panic!("concurrent writer child exceeded 30 seconds; killed with {status}");
            }
            thread::sleep(Duration::from_millis(10).min(deadline.saturating_duration_since(now)));
        }
    }

    #[cfg(not(windows))]
    fn collect_writer_results(receiver: &std::sync::mpsc::Receiver<Result<()>>) -> Vec<Result<()>> {
        use std::time::{Duration, Instant};

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut write_results = Vec::with_capacity(8);
        for _ in 0..8 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let result = receiver.recv_timeout(remaining).unwrap_or_else(|error| {
                panic!("concurrent writers did not complete within 10 seconds: {error}");
            });
            write_results.push(result);
        }
        write_results
    }

    #[cfg(not(windows))]
    fn assert_stale_read_barrier_detects_late_lock() {
        use std::sync::{mpsc, Arc, Barrier};

        let path = cache_path().expect("cache path");
        let mut initial = CreatorIdentityCache::default();
        initial
            .creators
            .insert("ctr_base".to_string(), sample_entry("ctr_base", None, None));
        save_creator_identity_cache(&initial).expect("seed negative-control cache");

        let barrier = Arc::new(Barrier::new(8));
        install_creator_identity_test_barrier(Arc::clone(&barrier));
        let (sender, receiver) = mpsc::channel();
        for i in 0..8 {
            let writer_sender = sender.clone();
            let writer_path = path.clone();
            std::thread::spawn(move || {
                TEST_WRITER_ARMED.with(|armed| armed.set(true));
                let result = (|| {
                    let mut cache = load_creator_identity_cache_for_mutation(&writer_path)?;
                    let _lock_guard = CacheLock::acquire(&writer_path)?;
                    let entry = CreatorIdentityEntry {
                        creator_id: format!("ctr_thread_{i}"),
                        handle: None,
                        display_name: Some(format!("Thread {i}")),
                    };
                    cache.creators.insert(entry.creator_id.clone(), entry);
                    save_creator_identity_cache_unlocked(&writer_path, &cache)
                })();
                let _ = writer_sender.send(result);
            });
        }

        for result in collect_writer_results(&receiver) {
            result.expect("late-lock negative-control write should succeed");
        }
        assert_eq!(
            TEST_BARRIER_REACHED.load(Ordering::SeqCst),
            8,
            "all eight writers must reach the stale-read barrier"
        );
        reset_creator_identity_test_hooks();
    }

    #[cfg(not(windows))]
    fn run_concurrent_writes_scenario() {
        use std::sync::{mpsc, Arc, Barrier};

        struct ResetHooks;
        impl Drop for ResetHooks {
            fn drop(&mut self) {
                reset_creator_identity_test_hooks();
            }
        }
        let _reset_hooks = ResetHooks;
        reset_creator_identity_test_hooks();
        assert_stale_read_barrier_detects_late_lock();
        reset_creator_identity_test_hooks();

        let mut initial = CreatorIdentityCache::default();
        initial
            .creators
            .insert("ctr_base".to_string(), sample_entry("ctr_base", None, None));
        save_creator_identity_cache(&initial).expect("initial save");

        let barrier = Arc::new(Barrier::new(8));
        install_creator_identity_test_barrier(Arc::clone(&barrier));
        let (sender, receiver) = mpsc::channel();

        for i in 0..8 {
            let writer_sender = sender.clone();
            let writer_barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let entry = CreatorIdentityEntry {
                    creator_id: format!("ctr_thread_{i}"),
                    handle: None,
                    display_name: Some(format!("Thread {i}")),
                };
                TEST_WRITER_ARMED.with(|armed| armed.set(true));
                writer_barrier.wait();
                let result = set_creator_identity(entry);
                let _ = writer_sender.send(result);
            });
        }

        let write_results = collect_writer_results(&receiver);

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
