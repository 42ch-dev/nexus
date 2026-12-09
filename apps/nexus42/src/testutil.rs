//! Test utilities for nexus42 CLI tests.
//!
//! Provides helpers for test isolation, including temporary HOME directory
//! management to prevent race conditions under parallel test execution.

use std::ffi::{OsStr, OsString};
use std::marker::PhantomData;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::{self, ThreadId};

/// State of the one process-wide serialization domain for test environment
/// mutations.
///
/// Environment variables are shared by all test threads, so only one test may
/// mutate them at a time. The domain is re-entrant per thread: nested guards
/// from the same thread share one acquisition, so a test can combine
/// [`isolated_home`] with per-variable guards without deadlocking on itself.
struct EnvDomainState {
    owner: Option<ThreadId>,
    depth: usize,
}

static ENV_DOMAIN: Mutex<EnvDomainState> = Mutex::new(EnvDomainState {
    owner: None,
    depth: 0,
});
static ENV_DOMAIN_RELEASED: Condvar = Condvar::new();

/// Take the shared environment domain, blocking while another thread holds it.
///
/// Guards must be created and dropped on the same thread.
fn acquire_env_domain() -> EnvDomainGuard {
    let me = thread::current().id();
    let mut state = ENV_DOMAIN.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        match state.owner {
            Some(owner) if owner != me => {
                state = ENV_DOMAIN_RELEASED
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            _ => break,
        }
    }
    state.owner = Some(me);
    state.depth += 1;
    drop(state);
    EnvDomainGuard(PhantomData)
}

/// One acquisition of the shared environment domain, released once the last
/// nested guard drops.
///
/// Not `Send`: the domain is re-entrant per thread, so a guard must be dropped
/// on the thread that took it — the same constraint the `MutexGuard` it
/// replaced carried.
struct EnvDomainGuard(PhantomData<Rc<()>>);

impl Drop for EnvDomainGuard {
    fn drop(&mut self) {
        let mut state = ENV_DOMAIN.lock().unwrap_or_else(PoisonError::into_inner);
        state.depth -= 1;
        let released = state.depth == 0;
        if released {
            state.owner = None;
        }
        drop(state);
        if released {
            ENV_DOMAIN_RELEASED.notify_all();
        }
    }
}

/// RAII guard for one environment variable inside the shared environment
/// domain.
///
/// Restores the exact prior state on drop: the previous value, or absence.
/// Nested guards for the same key must be dropped in reverse acquisition order.
pub struct EnvVar {
    key: &'static str,
    previous: Option<OsString>,
    /// Kept last so the variable is restored before the domain is released.
    _domain: EnvDomainGuard,
}

impl EnvVar {
    /// Set `key` for as long as the returned guard lives.
    #[must_use]
    pub fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
        let guard = Self::capture(key);
        std::env::set_var(key, value);
        guard
    }

    /// Remove `key` for as long as the returned guard lives.
    #[must_use]
    pub fn remove(key: &'static str) -> Self {
        let guard = Self::capture(key);
        std::env::remove_var(key);
        guard
    }

    fn capture(key: &'static str) -> Self {
        let domain = acquire_env_domain();
        Self {
            key,
            previous: std::env::var_os(key),
            _domain: domain,
        }
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// Prepend `dir` to `PATH` for as long as the returned guard lives.
///
/// The snapshot that drop restores and the write both happen inside one domain
/// acquisition, so no sibling test can swap `PATH` in between.
#[cfg(unix)]
#[must_use]
pub fn prepend_path(dir: &Path) -> EnvVar {
    let guard = EnvVar::capture("PATH");
    let mut value = dir.as_os_str().to_os_string();
    if let Some(previous) = &guard.previous {
        value.push(":");
        value.push(previous);
    }
    std::env::set_var("PATH", value);
    guard
}

/// RAII guard that sets `HOME` to a temp directory for the duration of the test.
///
/// On macOS, `dirs::home_dir()` does NOT respect `$HOME` in all configurations,
/// so this helper uses `std::env::set_var("HOME", ...)` which works for our
/// internal `user_home_dir()` / `nexus_home_dir()` functions.
///
/// Windows is intentionally NOT isolated here: `dirs` 7 resolves `home_dir()`
/// through the Known Folder API (`FOLDERID_Profile`), not `USERPROFILE`, so no
/// environment variable can redirect it. Tests that need an isolated home on
/// Windows must gate themselves out or use an explicit path instead.
///
/// Uses the shared environment domain — only one test mutates variables
/// at a time, preventing race conditions under `--test-threads>1`.
///
/// # Panics
///
/// Panics if a temporary directory cannot be created.
///
/// # Example
///
/// ```ignore
/// let _home = isolated_home();
/// // HOME is now set to a temp dir; will be restored on drop
/// ```
#[must_use]
pub fn isolated_home() -> IsolatedHome {
    let domain = acquire_env_domain();
    let tmp = tempfile::TempDir::new().expect("tempdir for test");
    let original_home = std::env::var_os("HOME");
    std::env::set_var("HOME", tmp.path());
    IsolatedHome {
        tmp,
        original_home,
        _domain: domain,
    }
}

/// RAII guard that restores `HOME` when dropped.
/// Nested HOME guards must be dropped in reverse acquisition order.
pub struct IsolatedHome {
    tmp: tempfile::TempDir,
    original_home: Option<OsString>,
    /// Kept last so `HOME` is restored before the domain is released.
    _domain: EnvDomainGuard,
}

impl IsolatedHome {
    /// Temporary home directory currently installed as `HOME`.
    ///
    /// Use it to assert that a resolved path stays inside the isolated home.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.tmp.path()
    }
}

impl Drop for IsolatedHome {
    fn drop(&mut self) {
        match &self.original_home {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_home_sets_home_to_temp_dir() {
        let guard = isolated_home();
        let home = std::env::var("HOME").expect("HOME should be set");
        let home_path = std::path::PathBuf::from(&home);
        assert!(
            home_path.exists(),
            "HOME should point to an existing directory"
        );
        assert!(
            home_path != dirs::home_dir().unwrap_or_default()
                || home_path.starts_with("/tmp")
                || home_path.starts_with("/var/folders"),
            "HOME should be a temp directory, not the real home"
        );
        assert!(home_path.is_dir());
        assert_eq!(
            home_path,
            guard.path(),
            "path() should return the installed temp home"
        );
    }

    #[test]
    fn isolated_home_restores_original_home_on_drop() {
        let _domain = acquire_env_domain();
        let original = std::env::var_os("HOME");
        {
            let guard = isolated_home();
            let during = std::env::var_os("HOME").expect("HOME should be set");
            assert_eq!(Path::new(&during), guard.path());
        }
        assert_eq!(
            std::env::var_os("HOME"),
            original,
            "HOME should be restored to its original value"
        );
    }

    /// Restoration must handle both directions: a variable that was absent goes
    /// back to absent, and a present value comes back verbatim. Every baseline
    /// is an RAII guard too, so a panicking assertion still restores the
    /// caller's value. The nesting also proves the domain is re-entrant (a
    /// non-re-entrant domain would hang here).
    #[test]
    fn env_var_restores_absent_and_present_values() {
        const KEY: &str = "NEXUS42_TEST_ENV_GUARD_PROBE";
        let _domain = acquire_env_domain();

        let _absent = EnvVar::remove(KEY);
        {
            let _present = EnvVar::set(KEY, "present");
            assert_eq!(
                std::env::var_os(KEY).as_deref(),
                Some(OsStr::new("present"))
            );
        }
        assert_eq!(
            std::env::var_os(KEY),
            None,
            "an absent variable must be restored to absent"
        );

        let _before = EnvVar::set(KEY, "before");
        {
            let _removed = EnvVar::remove(KEY);
            assert_eq!(std::env::var_os(KEY), None);
        }
        assert_eq!(
            std::env::var_os(KEY).as_deref(),
            Some(OsStr::new("before")),
            "a present value must be restored verbatim"
        );
    }
}
