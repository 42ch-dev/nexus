//! Work chapter content (manuscript body, per-chapter outline prose and
//! chapter metadata) over the guarded core workspace.
//! HTTP envelopes stay in adapters; these projections are owned domain values.

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use nexus_capability::WorkArtifactBatchProgress;
use nexus_contracts::{
    ChapterBody, ChapterContentQuery, ChapterDetail, ChapterOutline, ChapterProtection,
    ChapterStatus, ChapterSummary, ListChaptersQuery, ListChaptersResponse, PaginationInfo,
    PatchChapterRequest,
};
use nexus_local_db::work_chapters::{self, PatchChapterParams, WorkChapterRecord};

use crate::works::{release_runtime_lock_logged, spawn_release_runtime_lock};
use crate::{CoreError, CoreResult, CoreService, Principal};

/// Core-owned chapter content query (path arguments stay explicit method
/// parameters). Wire parity with `nexus_contracts::ChapterContentQuery`:
/// a present `volume` must be non-zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoreChapterContentQuery {
    pub volume: Option<NonZeroU64>,
}

impl From<ChapterContentQuery> for CoreChapterContentQuery {
    fn from(query: ChapterContentQuery) -> Self {
        Self {
            volume: query.volume,
        }
    }
}

/// Content-family fault carrying the legacy classification until the adapter
/// boundary (same carrier scheme as the Work family).
#[derive(Debug, thiserror::Error)]
enum ContentFault {
    #[error("{message}")]
    BadRequest { code: String, message: String },
    #[error("{message}")]
    Internal { code: String, message: String },
    #[error("{0}")]
    NotFound(String),
    #[error(transparent)]
    Core(#[from] CoreError),
}

impl From<ContentFault> for CoreError {
    fn from(error: ContentFault) -> Self {
        match error {
            ContentFault::BadRequest { code, message } => Self::InvalidInput {
                field: code,
                reason: message,
            },
            ContentFault::Internal { code, message } => Self::Internal {
                category: format!("{code}: {message}"),
            },
            ContentFault::NotFound(resource) => Self::NotFound { resource },
            ContentFault::Core(error) => error,
        }
    }
}

/// Wire-equivalent typify copy conversion (see `works::wire_cast`); the legacy
/// `CONTRACT_ERROR` code rides the shared internal category verbatim.
pub fn wire_cast<T: serde::de::DeserializeOwned, S: serde::Serialize>(
    value: S,
) -> Result<T, CoreError> {
    serde_json::to_value(value)
        .and_then(serde_json::from_value)
        .map_err(|error| CoreError::Internal {
            category: format!("CONTRACT_ERROR: {error}"),
        })
}

/// Machine-readable `io::ErrorKind` suffix appended to the legacy
/// `chapter_path_unresolvable` field code. Only the `must_exist` arm of
/// [`resolve_guarded_path`] emits the suffixed form; the write branch never
/// produces it. `fs/read_text_file` (`execute_read_file`) consumes the suffix
/// directly, while [`strip_chapter_path_kind`] normalizes it back to the
/// exact legacy field at `read_guarded_file` and the manuscript guard, so no
/// other surface can export it. Kinds meaning a malformed request get their
/// own code (`not_a_directory`); `FilenameTooLong` has no stable
/// `io::ErrorKind` variant on this toolchain, so it stays folded into
/// `other`; the MSRV cannot expose a variant std does not define.
///
/// [`ROOT_UNRESOLVABLE_CODE`] is not an `io::ErrorKind`: it marks the
/// workspace root itself failing to resolve, emitted in the `must_exist` arm
/// before the ancestor probe, in the same suffix position as the io kinds —
/// a distinct class the read boundary maps to a root-level `Internal`, never
/// a file-level NotFound/Forbidden.
pub const ROOT_UNRESOLVABLE_CODE: &str = "root_unresolvable";

const fn io_kind_code(kind: std::io::ErrorKind) -> &'static str {
    match kind {
        std::io::ErrorKind::NotFound => "not_found",
        std::io::ErrorKind::PermissionDenied => "permission_denied",
        std::io::ErrorKind::NotADirectory => "not_a_directory",
        _ => "other",
    }
}

/// Strip the internal `io::ErrorKind` suffix from a
/// `chapter_path_unresolvable:<kind>` field so non-`fs/read_text_file`
/// surfaces keep exporting the exact legacy `chapter_path_unresolvable` field
/// — the suffix must never reach a wire `details.field`. Every other error
/// passes through unchanged.
pub fn strip_chapter_path_kind(error: CoreError) -> CoreError {
    match error {
        CoreError::InvalidInput {
            ref field,
            ref reason,
        } if field.starts_with("chapter_path_unresolvable:") => CoreError::InvalidInput {
            field: "chapter_path_unresolvable".to_string(),
            reason: reason.clone(),
        },
        other => other,
    }
}

/// # Errors
///
/// Returns `CoreError` when the principal is rejected, the work/chapter is
/// unknown, or the guarded file read fails.
/// Resolve a relative path under the workspace root and enforce the
/// W-002-style path guard: the resolved absolute path must remain inside
/// the canonical workspace root.
///
/// `must_exist` controls whether the target itself must exist (read paths) or
/// whether a missing-but-creatable target is allowed (write paths). For write
/// paths, the helper walks up to the nearest existing parent so that missing
/// intermediate directories are accepted as long as they would be created
/// inside the root.
///
/// # TOCTOU note
///
/// There is a small race window between canonicalizing the workspace root and
/// canonicalizing the requested path: a local attacker with filesystem access
/// could replace either path during that window. Per the V1.86 trust-boundary
/// spec, this is "racy-correct" rather than "racy-incorrect" for the
/// single-user local context: the practical risk is bounded by that threat
/// model, while adversarial multi-user FS access is out of scope
/// (`R-V166-QC2-TOCTOU`).
///
/// Returns [`CoreError::InvalidInput`] whose `field` carries the legacy
/// `CHAPTER_PATH_*` code (`chapter_path_empty`, `chapter_path_unresolvable`,
/// `chapter_path_forbidden`) when the path is empty, cannot be resolved, or
/// escapes the workspace root. For a `must_exist` canonicalize failure the
/// unresolvable code carries a machine-readable suffix —
/// `chapter_path_unresolvable:not_found` / `:permission_denied` /
/// `:not_a_directory` / `:other` for `io::ErrorKind`-derived target
/// failures, or the non-io `chapter_path_unresolvable:root_unresolvable`
/// ([`ROOT_UNRESOLVABLE_CODE`]) when the workspace root itself fails to
/// canonicalize, emitted before the ancestor probe and never rendered as a
/// file-level verdict — so the read boundary can tell a real absence from a
/// permission refusal, a malformed request, or a root-unavailable failure;
/// `execute_read_file` additionally tolerates the exact legacy (unsuffixed)
/// field. Callers may substitute domain-specific codes.
///
/// This is the single W-002 authority: the daemon `api/path_guard.rs` and the
/// host-tool write paths delegate here and map the error at their own
/// boundary, so a security fix cannot diverge between surfaces.
pub fn resolve_guarded_path(
    workspace_root: &Path,
    rel_path: &str,
    must_exist: bool,
) -> Result<PathBuf, CoreError> {
    let forbidden = |rel_path: &str| CoreError::InvalidInput {
        field: "chapter_path_forbidden".to_string(),
        reason: format!("chapter path '{rel_path}' escapes workspace root"),
    };
    if rel_path.is_empty() {
        return Err(CoreError::InvalidInput {
            field: "chapter_path_empty".to_string(),
            reason: "chapter path is empty".to_string(),
        });
    }

    // A workspace root that cannot be canonicalized makes every containment
    // verdict meaningless: the must_exist arm reports it as a root-resolution
    // failure (a truthful unresolvable shape), never as a path escape. The
    // write branch keeps its historical fallback to the spelled root.
    let canonical_root_result = workspace_root.canonicalize();
    if must_exist {
        if let Err(e) = &canonical_root_result {
            return Err(CoreError::InvalidInput {
                field: format!("chapter_path_unresolvable:{ROOT_UNRESOLVABLE_CODE}"),
                reason: format!("cannot resolve workspace root: {e}"),
            });
        }
    }
    let canonical_root = canonical_root_result.unwrap_or_else(|_| workspace_root.to_path_buf());

    let joined = canonical_root.join(rel_path);

    if must_exist {
        let canonical_target = match joined.canonicalize() {
            Ok(canonical) => canonical,
            Err(e) => {
                // Containment before classification: when the target cannot be
                // resolved, a symlinked ancestor may point outside the root.
                // Decide containment from the nearest existing ancestor and,
                // if it escapes, report the non-revealing forbidden shape for
                // every kind so absence and permission stay indistinguishable
                // outside the workspace.
                let mut probe = joined.as_path();
                loop {
                    if let Ok(ancestor) = probe.canonicalize() {
                        if !ancestor.starts_with(&canonical_root) {
                            return Err(forbidden(rel_path));
                        }
                        break;
                    }
                    match probe.parent() {
                        Some(parent) => probe = parent,
                        None => return Err(forbidden(rel_path)),
                    }
                }
                return Err(CoreError::InvalidInput {
                    field: format!("chapter_path_unresolvable:{}", io_kind_code(e.kind())),
                    reason: format!("cannot resolve chapter path '{rel_path}': {e}"),
                });
            }
        };
        if !canonical_target.starts_with(&canonical_root) {
            return Err(forbidden(rel_path));
        }
        Ok(canonical_target)
    } else {
        let mut probe = joined.as_path();
        loop {
            if let Ok(canonical) = probe.canonicalize() {
                if !canonical.starts_with(&canonical_root) {
                    return Err(forbidden(rel_path));
                }
                return Ok(joined);
            }
            match probe.parent() {
                Some(parent) => probe = parent,
                None => {
                    return Err(CoreError::InvalidInput {
                        field: "chapter_path_forbidden".to_string(),
                        reason: format!(
                            "chapter path '{rel_path}' has no parent inside workspace root"
                        ),
                    });
                }
            }
        }
    }
}

/// # Errors
///
/// Returns `CoreError` when the principal is rejected, the work/chapter is
/// unknown, or the guarded file read fails.
/// Async wrapper around [`resolve_guarded_path`] that runs the blocking
/// `std::fs::canonicalize` syscalls on the tokio blocking pool. Shared by the
/// core content/outline services and the daemon surface (single W-002
/// authority); a spawn failure carries the legacy `PATH_GUARD_PANIC` code.
pub async fn resolve_guarded_path_async(
    workspace_root: PathBuf,
    rel_path: String,
    must_exist: bool,
) -> Result<PathBuf, CoreError> {
    tokio::task::spawn_blocking(move || {
        resolve_guarded_path(&workspace_root, &rel_path, must_exist)
    })
    .await
    .map_err(|e| CoreError::Internal {
        category: format!("PATH_GUARD_PANIC: path guard task panicked: {e}"),
    })?
}

/// Create the parent directories of a guarded target. Callers map the
/// I/O failure to their legacy `DIRECTORY_CREATE_ERROR` message.
pub async fn create_parent_dirs(parent: &Path) -> std::io::Result<()> {
    tokio::fs::create_dir_all(parent).await
}

/// Short, destination-independent prefix for a staged sibling.
///
/// A staging name derived from the destination stem can outgrow the
/// filesystem's per-component limit even when the destination itself is
/// legal (a 223-byte `*.md` name is valid; its old `*.md.tmp.<uuid>` sibling
/// was 264 bytes). This fixed prefix plus the UUID stays far below the limit
/// and keeps the sibling in the same directory for the rename.
const ATOMIC_TEMP_PREFIX: &str = ".nexus-atomic-";

/// Test-only fault injection at the write boundary: the next atomic write whose
/// target matches reports a post-rename failure even though the rename landed.
///
/// A real `DirSync` failure is not portable to induce, so this seam proves the
/// batch and the scaffold count (and roll back) a failure that happens after
/// publication. Keyed by the exact absolute target, so parallel tests that write
/// elsewhere are unaffected.
#[cfg(test)]
static POST_RENAME_FAILURE: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

/// Arm the post-rename failure for `target`; consumed by the next write to it.
///
/// A list, not a single slot: tests in one process run in parallel and each may
/// arm its own target.
#[cfg(test)]
pub fn inject_post_rename_failure(target: &Path) {
    POST_RENAME_FAILURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(target.to_path_buf());
}

/// Whether this write must report the armed post-rename failure.
#[cfg(test)]
fn take_post_rename_failure(target: &Path) -> bool {
    let mut armed = POST_RENAME_FAILURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(index) = armed.iter().position(|path| path == target) else {
        return false;
    };
    armed.remove(index);
    true
}

/// A fresh sibling temp path for one staged write.
///
/// The kernel creates this path exclusively, so a per-call name is required:
/// two concurrent writers must never share a staged file, and a staged file
/// left by a crashed writer must never make later writes fail.
fn staged_temp_path(target: &Path) -> PathBuf {
    target.with_file_name(format!("{ATOMIC_TEMP_PREFIX}{}.tmp", uuid::Uuid::new_v4()))
}

/// Durability mechanics shared by every chapter/outline markdown write:
/// temp file + fsync + atomic rename + final-file fsync + parent-dir fsync.
/// The caller owns path-guard resolution, parent-directory creation and the
/// legacy error-code mapping; the temp file is cleaned up on failure.
/// The blocking temp-file write runs through the private
/// [`crate::atomic_write`] kernel on Tokio's blocking pool.
///
/// `content` is taken owned so the blocking task receives the caller's
/// buffer instead of a copy made here.
///
/// The target is only replaced after the prepare await returns: dropping
/// this future while the temp write is still queued or in flight leaves the
/// previous content intact and unlinks the staged temp (see
/// [`TempFileGuard`]). The commit itself — rename, final-file fsync,
/// parent-dir fsync — runs on a second blocking task only after the
/// prepare await returns; once entered it is not interruptible, exactly
/// like the old `tokio::fs::rename`. A panic mid-commit would surface as a
/// join error with the rename potentially already applied, not a rollback.
pub async fn fsync_write_atomic(target: PathBuf, content: String) -> std::io::Result<()> {
    fsync_write_atomic_reported(target, content, false)
        .await
        .map_err(|failure| failure.error)
}

/// [`fsync_write_atomic`] that also reports whether a failure left the new
/// bytes in place.
///
/// The rename is the commit point: a `FinalSync`, `DirOpen` or `DirSync`
/// failure happens after it, so the target holds the new content even though
/// the write reports an error. A caller that tracks which writes changed the
/// tree must count such a write as landed instead of assuming it did not.
///
/// `no_replace` publishes only when the target does not exist yet; every
/// receipt-less caller that commits an `OverwritePolicy::NoReplace` entry
/// passes it here, exactly like the guarded form.
pub async fn fsync_write_atomic_reported(
    target: PathBuf,
    content: String,
    no_replace: bool,
) -> Result<(), AtomicWriteFailure> {
    let temp_path = staged_temp_path(&target);
    fsync_write_atomic_reported_at(target, temp_path, content, None, no_replace).await
}

/// [`fsync_write_atomic_reported`] under a batch's publication gate.
///
/// The rename (or hard-link) and the batch's landed record happen while the
/// receipt's gate is held, so a cancellation racing this write either refuses
/// the publication outright or observes it as landed. `no_replace` publishes
/// only when the target does not exist yet.
///
/// # Errors
/// The atomic-write failure, or a refusal because the batch was cancelled
/// before this write could publish.
pub async fn fsync_write_atomic_reported_guarded(
    target: PathBuf,
    content: String,
    progress: &WorkArtifactBatchProgress,
    no_replace: bool,
) -> Result<(), AtomicWriteFailure> {
    let temp_path = staged_temp_path(&target);
    fsync_write_atomic_reported_at(target, temp_path, content, Some(progress), no_replace).await
}

/// [`fsync_write_atomic_reported`] with an explicit temp path: the seam that
/// lets a test occupy the selected sibling. Folds the landed detail away for
/// callers that only report an error.
#[cfg(test)]
async fn fsync_write_atomic_at(
    target: PathBuf,
    temp_path: PathBuf,
    content: String,
) -> std::io::Result<()> {
    fsync_write_atomic_reported_at(target, temp_path, content, None, false)
        .await
        .map_err(|failure| failure.error)
}

/// A failed atomic write and whether its bytes are already in place.
///
/// `landed` is true only when the failure happened after the rename. A join
/// error is not classified as landed: no stage was observed.
#[derive(Debug)]
pub struct AtomicWriteFailure {
    /// The target already holds the new bytes.
    pub landed: bool,
    /// The I/O failure to report.
    pub error: std::io::Error,
    /// The failure came from the no-replace hard link itself, so the port can
    /// tell "the target already exists" and "this filesystem cannot hard-link"
    /// apart from a plain write failure.
    pub link_refused: bool,
}

impl AtomicWriteFailure {
    /// A failure from a stage that never reached the publication.
    const fn before_rename(error: std::io::Error) -> Self {
        Self {
            landed: false,
            error,
            link_refused: false,
        }
    }
}

/// The publication step itself: rename over the target, or hard-link it when
/// the write must not replace an existing file.
fn commit_stage(
    target: &Path,
    temp: &Path,
    no_replace: bool,
    gate: Option<&WorkArtifactBatchProgress>,
) -> Result<(), crate::atomic_write::AtomicWriteError> {
    let outcome = if no_replace {
        crate::atomic_write::commit_no_replace(target, temp, true)
    } else {
        crate::atomic_write::commit(target, temp, true)
    };
    #[cfg(test)]
    if outcome.is_ok() {
        if let Some(progress) = gate {
            maybe_suspend_after_rename(target, progress);
        }
    }
    #[cfg(not(test))]
    let _ = gate;
    outcome
}

/// A post-rename suspension armed by a cancellation regression: the blocking
/// publication reports entering, then waits until the batch observes
/// cancellation, so the gate's synchronization is exercised without a poll.
#[cfg(test)]
struct RenameSuspension {
    target: std::path::PathBuf,
    entered: std::sync::mpsc::Sender<()>,
}

#[cfg(test)]
static RENAME_SUSPENSION: std::sync::Mutex<Vec<RenameSuspension>> =
    std::sync::Mutex::new(Vec::new());

/// Suspend the next publication of `target` right after it renames, until the
/// batch's progress observes cancellation (bounded to 5s). Returns the receiver
/// that reports the suspension was entered.
#[cfg(test)]
pub fn suspend_after_rename(target: &Path) -> std::sync::mpsc::Receiver<()> {
    let (entered, receiver) = std::sync::mpsc::channel();
    RENAME_SUSPENSION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(RenameSuspension {
            target: target.to_path_buf(),
            entered,
        });
    receiver
}

#[cfg(test)]
static PUBLISH_SUSPENSION: std::sync::Mutex<Vec<RenameSuspension>> =
    std::sync::Mutex::new(Vec::new());

/// Suspend the next publication of `target` before it takes the gate, until the
/// batch observes cancellation. Returns the receiver that reports entering.
#[cfg(test)]
pub fn suspend_before_publish(target: &Path) -> std::sync::mpsc::Receiver<()> {
    let (entered, receiver) = std::sync::mpsc::channel();
    PUBLISH_SUSPENSION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(RenameSuspension {
            target: target.to_path_buf(),
            entered,
        });
    receiver
}

#[cfg(test)]
fn maybe_suspend_before_publish(target: &Path, progress: &WorkArtifactBatchProgress) {
    let entered = {
        let mut armed = PUBLISH_SUSPENSION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        armed
            .iter()
            .position(|entry| entry.target == target)
            .map(|index| armed.remove(index).entered)
    };
    if let Some(entered) = entered {
        let _ = entered.send(());
        let _ = progress.wait_until_cancelled(std::time::Duration::from_secs(5));
    }
}

#[cfg(test)]
static PREPARE_SUSPENSION: std::sync::Mutex<Vec<RenameSuspension>> =
    std::sync::Mutex::new(Vec::new());

/// Suspend the next prepare whose temp is created in `dir`, right after the temp
/// exists, until the batch observes cancellation. The temp name is random, so
/// the containing directory is the key. Returns the receiver that reports
/// entering.
#[cfg(test)]
pub fn suspend_after_temp_created_in(dir: &Path) -> std::sync::mpsc::Receiver<()> {
    let (entered, receiver) = std::sync::mpsc::channel();
    PREPARE_SUSPENSION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(RenameSuspension {
            target: dir.to_path_buf(),
            entered,
        });
    receiver
}

#[cfg(test)]
fn maybe_suspend_after_temp_created(temp: &Path, progress: &WorkArtifactBatchProgress) {
    let entered = {
        let mut armed = PREPARE_SUSPENSION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        armed
            .iter()
            .position(|entry| temp.parent() == Some(entry.target.as_path()))
            .map(|index| armed.remove(index).entered)
    };
    if let Some(entered) = entered {
        let _ = entered.send(());
        let _ = progress.wait_until_cancelled(std::time::Duration::from_secs(5));
    }
}

/// A test-controlled rendezvous at the start of the commit stage: the worker
/// reports entering and then waits for the test to release it, so a test can
/// drop the outer future exactly between the cancelled check and the commit.
#[cfg(test)]
struct CommitSuspension {
    target: std::path::PathBuf,
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
static COMMIT_SUSPENSION: std::sync::Mutex<Vec<CommitSuspension>> =
    std::sync::Mutex::new(Vec::new());

/// Arm a pre-commit suspension for `target`. Returns the entered receiver and
/// the release sender.
#[cfg(test)]
pub fn suspend_before_commit(
    target: &Path,
) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (entered, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    COMMIT_SUSPENSION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(CommitSuspension {
            target: target.to_path_buf(),
            entered,
            release: release_rx,
        });
    (entered_rx, release_tx)
}

#[cfg(test)]
fn maybe_suspend_before_commit(target: &Path) {
    let release = {
        let mut armed = COMMIT_SUSPENSION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        armed
            .iter()
            .position(|entry| entry.target == target)
            .map(|index| armed.remove(index))
    };
    if let Some(suspension) = release {
        let _ = suspension.entered.send(());
        let _ = suspension
            .release
            .recv_timeout(std::time::Duration::from_secs(10));
    }
}

#[cfg(test)]
fn maybe_suspend_after_rename(target: &Path, progress: &WorkArtifactBatchProgress) {
    let entered = {
        let mut armed = RENAME_SUSPENSION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        armed
            .iter()
            .position(|entry| entry.target == target)
            .map(|index| armed.remove(index).entered)
    };
    if let Some(entered) = entered {
        let _ = entered.send(());
        let _ = progress.wait_until_cancelled(std::time::Duration::from_secs(5));
    }
}

async fn fsync_write_atomic_reported_at(
    target: PathBuf,
    temp_path: PathBuf,
    content: String,
    gate: Option<&WorkArtifactBatchProgress>,
    no_replace: bool,
) -> Result<(), AtomicWriteFailure> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let created = Arc::new(AtomicBool::new(false));
    let publish_sync = Arc::new(std::sync::Mutex::new(()));
    let mut guard = TempFileGuard {
        path: temp_path.clone(),
        cancelled: Arc::clone(&cancelled),
        created: Arc::clone(&created),
        publish_sync: Arc::clone(&publish_sync),
        armed: true,
    };

    let write_temp = temp_path.clone();
    let prepare_cancelled = Arc::clone(&cancelled);
    let prepare_created = Arc::clone(&created);
    let prepare_gate = gate.cloned();
    // Registered before the spawn: a cancellation draining the receipt must wait
    // for a queued prepare worker, which removes only the temp it created.
    let prepare_registration = gate.map(WorkArtifactBatchProgress::register_publication);
    let prepare_result = match tokio::task::spawn_blocking(move || {
        // Held until this prepare stage settles (success or its own cleanup).
        let _prepare_registration = prepare_registration;
        if let Err(error) = crate::atomic_write::prepare_temp(&write_temp, content.as_bytes()) {
            // A refused exclusive open leaves an entry this run does not own.
            // Only a temp this run actually created may be unlinked.
            if error.temp_created {
                let _ = std::fs::remove_file(&write_temp);
            }
            return Err(error.into_io());
        }
        prepare_created.store(true, Ordering::SeqCst);
        #[cfg(test)]
        if let Some(progress) = prepare_gate.as_ref() {
            maybe_suspend_after_temp_created(&write_temp, progress);
        }
        #[cfg(not(test))]
        let _ = prepare_gate;
        if prepare_cancelled.load(Ordering::SeqCst) {
            // The write future was dropped while this prepare was queued or
            // in flight: its guard already unlinked the path, so drop the
            // staged file this run recreated.
            let _ = std::fs::remove_file(&write_temp);
            return Err(std::io::Error::other("atomic write cancelled"));
        }
        Ok(())
    })
    .await
    {
        Ok(result) => result.map_err(AtomicWriteFailure::before_rename),
        Err(join) => Err(AtomicWriteFailure::before_rename(std::io::Error::other(
            join,
        ))),
    };

    let write_result = match prepare_result {
        Ok(()) if cancelled.load(Ordering::SeqCst) => {
            let _ = std::fs::remove_file(&temp_path);
            Err(AtomicWriteFailure::before_rename(std::io::Error::other(
                "atomic write cancelled",
            )))
        }
        Ok(()) => {
            // The batch gate synchronizes cancellation for a guarded write;
            // a single write keeps this guard armed through publication so a
            // dropped future cancels the worker before the lock can release.
            if gate.is_some() {
                guard.disarm();
            }
            let result = publish_prepared(
                target.clone(),
                temp_path.clone(),
                gate.cloned(),
                no_replace,
                Arc::clone(&cancelled),
                Arc::clone(&publish_sync),
            )
            .await;
            guard.disarm();
            result
        }
        Err(failure) => Err(failure),
    };

    #[cfg(test)]
    let write_result = write_result.and_then(|()| {
        if take_post_rename_failure(&target) {
            Err(AtomicWriteFailure {
                landed: true,
                error: std::io::Error::other("injected post-rename failure"),
                link_refused: false,
            })
        } else {
            Ok(())
        }
    });

    cleanup_temp_on_failure(write_result, &temp_path, created.load(Ordering::SeqCst)).await
}

/// Spawn the publication worker for an already-prepared temp and await it.
///
/// The worker registers before it is handed to the blocking pool, so a
/// cancellation waits for a queued worker (and its temp cleanup) instead of
/// racing it. The temp removal on a cancelled publication runs inside the
/// receipt's gate, before the canceller can settle and roll back directories.
async fn publish_prepared(
    target: PathBuf,
    temp_path: PathBuf,
    gate: Option<WorkArtifactBatchProgress>,
    no_replace: bool,
    cancelled: Arc<AtomicBool>,
    publish_sync: Arc<std::sync::Mutex<()>>,
) -> Result<(), AtomicWriteFailure> {
    let commit_target = target;
    let commit_temp = temp_path;
    let registration = gate
        .as_ref()
        .map(WorkArtifactBatchProgress::register_publication);
    let result = tokio::task::spawn_blocking(move || {
        let _registration = registration;
        // The cancellation settlement waits on the receipt's lock, so the
        // critical section is one atomic commit: rename + target fsync +
        // parent-directory fsync. No retry and no other work inside it.
        let publish = || {
            let outcome = commit_stage(&commit_target, &commit_temp, no_replace, gate.as_ref());
            let landed = outcome
                .as_ref()
                .map_or_else(crate::atomic_write::AtomicWriteError::renamed, |()| true);
            (outcome, landed)
        };
        #[cfg(test)]
        if let Some(progress) = gate.as_ref() {
            maybe_suspend_before_publish(&commit_target, progress);
        }
        #[cfg(test)]
        maybe_suspend_before_commit(&commit_target);
        let outcome = match gate.as_ref() {
            Some(progress) => {
                let cancelled_cleanup = || {
                    // Cancelled under the gate: remove only the temp THIS worker
                    // created, before the canceller can settle.
                    let _ = std::fs::remove_file(&commit_temp);
                };
                if let Ok(outcome) = progress.publish(publish, cancelled_cleanup) {
                    outcome
                } else {
                    return Err(AtomicWriteFailure {
                        landed: false,
                        error: std::io::Error::other("batch cancelled before publication"),
                        link_refused: false,
                    });
                }
            }
            None => {
                // The dropping future holds this lock while it sets the
                // cancellation flag, so a cancelled single write either
                // observes the flag here or already finished publishing before
                // its WorkLock could be released.
                let _sync = publish_sync
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if cancelled.load(Ordering::SeqCst) {
                    return Err(AtomicWriteFailure {
                        landed: false,
                        error: std::io::Error::other("atomic write cancelled"),
                        link_refused: false,
                    });
                }
                publish().0
            }
        };
        outcome.map_err(|error| {
            // This worker only runs after ITS prepare created the temp, and the
            // outer future may already be dropped, so its own cleanup never
            // runs: unlink the temp here on every failure exit. A successful
            // publication has already renamed it away (or unlinked it in the
            // no-replace path), so this is a no-op there; the post-rename fsync
            // failures find it gone as well.
            let _ = std::fs::remove_file(&commit_temp);
            let link_refused = matches!(error.stage, crate::atomic_write::Stage::Link);
            AtomicWriteFailure {
                landed: error.renamed(),
                error: error.into_io(),
                link_refused,
            }
        })
    })
    .await;
    match result {
        Ok(result) => result,
        Err(join) => Err(AtomicWriteFailure::before_rename(std::io::Error::other(
            join,
        ))),
    }
}

/// Cancellation guard for `fsync_write_atomic`'s staged temp file.
///
/// Dropping the write future runs this `Drop`: it flips the shared cancel
/// flag so a prepare closure still in flight unlinks the temp it recreates,
/// then best-effort removes the path — but only once this run created it.
/// For a single write it stays armed through publication and takes
/// `publish_sync`, so the worker cannot start a commit after the guard
/// returns. A guarded batch write disarms it before publication because the
/// receipt's gate owns that synchronization.
struct TempFileGuard {
    path: PathBuf,
    cancelled: Arc<AtomicBool>,
    created: Arc<AtomicBool>,
    publish_sync: Arc<std::sync::Mutex<()>>,
    armed: bool,
}

impl TempFileGuard {
    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _sync = self
                .publish_sync
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.cancelled.store(true, Ordering::SeqCst);
            // A refused exclusive open leaves a path this run never owned.
            if self.created.load(Ordering::SeqCst) {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

/// `fsync_write_atomic`'s single failure-exit: remove the staged temp file
/// this run created and return the error, or pass `Ok` through. `created`
/// gates the unlink, so a failure before the exclusive open leaves a
/// pre-existing entry alone. A panic between create and publication (join
/// error) is not rolled back: ownership is then unknowable and the staged
/// file may survive.
async fn cleanup_temp_on_failure(
    result: Result<(), AtomicWriteFailure>,
    temp_path: &Path,
    created: bool,
) -> Result<(), AtomicWriteFailure> {
    match result {
        Ok(()) => Ok(()),
        Err(failure) => {
            if created {
                let _ = tokio::fs::remove_file(temp_path).await;
            }
            Err(failure)
        }
    }
}

/// Per-Work advisory runtime lock (single-writer authoring contract, DF-60 §4)
/// shared by the content and outline services. The low-level acquire/release
/// primitives live in `nexus_local_db::runtime_lock`; this guard only carries
/// the legacy `locked/DATABASE_ERROR` classification.
///
/// `holder_kind` on [`WorkLock::acquire`] is the caller label riding the
/// `cli:<kind>:<uuid>` holder format. The daemon content surface passes
/// `http` so the observable 423 `Locked.reason` keeps the legacy
/// `cli:http:<uuid>` holder string.
pub struct WorkLock {
    pool: sqlx::SqlitePool,
    creator_id: String,
    work_id: String,
    holder: String,
    released: bool,
}

impl WorkLock {
    pub(crate) async fn acquire(
        pool: &sqlx::SqlitePool,
        creator_id: &str,
        work_id: &str,
        holder_kind: &str,
    ) -> Result<Self, CoreError> {
        let holder = nexus_local_db::cli_holder(holder_kind);
        let acquired = nexus_local_db::acquire_runtime_lock(
            pool,
            creator_id,
            work_id,
            &holder,
            nexus_local_db::ttl_from_env(),
            true,
        )
        .await
        .map_err(|e| CoreError::Internal {
            category: format!("DATABASE_ERROR: runtime_lock acquire failed: {e}"),
        })?;
        match acquired {
            nexus_local_db::AcquireResult::Acquired { .. } => Ok(Self {
                pool: pool.clone(),
                creator_id: creator_id.into(),
                work_id: work_id.into(),
                holder,
                released: false,
            }),
            nexus_local_db::AcquireResult::Locked {
                holder: existing, ..
            } => Err(CoreError::Forbidden {
                resource: format!(
                    "work_locked:work {work_id} is locked by '{existing}'; \
                         wait for release or check 'creator works status'"
                ),
            }),
        }
    }

    /// Release the lock and mark the guard released so `Drop` does not release
    /// it a second time. A future cancelled mid-release still drops the guard
    /// unreleased, and `Drop` retries the idempotent release.
    pub(crate) async fn release(mut self) {
        release_runtime_lock_logged(&self.pool, &self.creator_id, &self.work_id, &self.holder)
            .await;
        self.released = true;
    }
}

impl Drop for WorkLock {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        spawn_release_runtime_lock(
            self.pool.clone(),
            std::mem::take(&mut self.creator_id),
            std::mem::take(&mut self.work_id),
            std::mem::take(&mut self.holder),
        );
    }
}

fn parse_chapter(n: &str) -> Result<i32, ContentFault> {
    n.parse::<i32>()
        .map_err(|_| ContentFault::BadRequest {
            code: "invalid_chapter_number".to_string(),
            message: format!("chapter number must be a positive integer, got '{n}'"),
        })
        .and_then(|v| {
            if v < 1 {
                Err(ContentFault::BadRequest {
                    code: "invalid_chapter_number".to_string(),
                    message: format!("chapter number must be >= 1, got {v}"),
                })
            } else {
                Ok(v)
            }
        })
}

/// Prefix for chapter keyset cursors.
const CHAPTER_CURSOR_PREFIX: &str = "v2:";

/// Decode an opaque chapter-list cursor into the `(volume, chapter)` tuple
/// that the next page must start after.
///
/// `None` decodes to `(1, 0)` so the first page includes all chapters.
fn decode_chapter_cursor(cursor: Option<&String>) -> Result<(i32, i32), ContentFault> {
    let invalid = |message: &str| ContentFault::BadRequest {
        code: "invalid_input".to_string(),
        message: message.to_string(),
    };
    match cursor {
        None => Ok((1, 0)),
        Some(raw) => {
            let stripped = raw.strip_prefix(CHAPTER_CURSOR_PREFIX).ok_or_else(|| {
                invalid("invalid chapter_cursor; pass the next_cursor value unchanged")
            })?;
            let mut parts = stripped.splitn(2, ':');
            let volume = parts
                .next()
                .and_then(|s| s.parse::<i32>().ok())
                .filter(|v| *v >= 1)
                .ok_or_else(|| invalid("invalid chapter_cursor volume"))?;
            let chapter = parts
                .next()
                .and_then(|s| s.parse::<i32>().ok())
                .filter(|v| *v >= 1)
                .ok_or_else(|| invalid("invalid chapter_cursor chapter"))?;
            Ok((volume, chapter))
        }
    }
}

/// Encode a `(volume, chapter)` tuple into an opaque cursor token.
fn encode_chapter_cursor(volume: i32, chapter: i32) -> String {
    format!("{CHAPTER_CURSOR_PREFIX}{volume}:{chapter}")
}

/// Compute `(next_cursor, has_more)` for a keyset-paginated chapter page.
fn chapter_page_meta(records: &[WorkChapterRecord], limit: u32) -> (Option<String>, bool) {
    let limit_us = usize::try_from(limit).unwrap_or(usize::MAX);
    if records.len() > limit_us {
        let last = records.get(limit_us - 1).expect("limit > 0");
        let next_volume = last.volume.unwrap_or(1);
        let next_cursor = encode_chapter_cursor(next_volume, last.chapter);
        (Some(next_cursor), true)
    } else {
        (None, false)
    }
}

/// Compute protection metadata for a chapter based on its status.
fn chapter_protection(status: &str) -> Result<ChapterProtection, ContentFault> {
    let (level, reason) = match status {
        "finalized" => (
            "confirm_structure_edit",
            "Chapter is finalized; structural edits require confirmation.",
        ),
        "published" => (
            "hard_block_delete",
            "Chapter is published; structural edits are blocked.",
        ),
        _ => ("none", "No protection."),
    };
    Ok(ChapterProtection {
        level: wire_cast(level.to_string())?,
        reason: reason.to_string(),
    })
}

/// Map a DB record to a `ChapterSummary` contract DTO.
fn to_summary(r: &WorkChapterRecord) -> Result<ChapterSummary, ContentFault> {
    Ok(ChapterSummary {
        work_id: r.work_id.clone(),
        chapter: nz(i64::from(r.chapter)),
        volume: nz(i64::from(r.volume.unwrap_or(1))),
        title: None,
        slug: r.slug.clone(),
        planned_word_count: u64::try_from(r.planned_word_count).unwrap_or(0),
        actual_word_count: r.actual_word_count.map(|v| u64::try_from(v).unwrap_or(0)),
        status: wire_cast(r.status.parse().ok().unwrap_or(ChapterStatus::NotStarted))?,
        outline_path: r.outline_path.clone(),
        body_path: r.body_path.clone(),
        created_at: r.created_at.clone(),
        updated_at: r.updated_at.clone(),
    })
}

/// Map a DB record to a `ChapterDetail` contract DTO.
///
/// `workspace_root` is used to probe whether the stored `outline_path` is still
/// inside the active workspace; if the root is unavailable, the outline is
/// reported as non-editable rather than failing the whole detail request.
fn to_detail(
    r: &WorkChapterRecord,
    workspace_root: Option<&Path>,
) -> Result<ChapterDetail, ContentFault> {
    let can_edit_outline = r
        .outline_path
        .as_deref()
        .filter(|s| !s.is_empty())
        .and_then(|path| workspace_root.map(|root| resolve_guarded_path(root, path, false).is_ok()))
        .unwrap_or(false);

    Ok(ChapterDetail {
        work_id: r.work_id.clone(),
        chapter: nz(i64::from(r.chapter)),
        volume: nz(i64::from(r.volume.unwrap_or(1))),
        title: None,
        slug: r.slug.clone(),
        planned_word_count: u64::try_from(r.planned_word_count).unwrap_or(0),
        actual_word_count: r.actual_word_count.map(|v| u64::try_from(v).unwrap_or(0)),
        status: wire_cast(r.status.parse().ok().unwrap_or(ChapterStatus::NotStarted))?,
        outline_path: r.outline_path.clone(),
        body_path: r.body_path.clone(),
        created_at: r.created_at.clone(),
        updated_at: r.updated_at.clone(),
        can_edit_outline,
        can_edit_structure: true,
        body_read_only: true,
        protection: wire_cast(chapter_protection(&r.status)?)?,
    })
}

/// `i64 → NonZeroU64` with the legacy clamp-to-1 fallback for degenerate rows.
fn nz(value: i64) -> NonZeroU64 {
    NonZeroU64::new(u64::try_from(value).unwrap_or(1)).unwrap_or(NonZeroU64::MIN)
}

/// Read a text file after path-guard verification.
///
/// Enforces a 10 MiB size cap to prevent unbounded memory reads on
async fn read_guarded_file(
    workspace_root: &Path,
    rel_path: &str,
    forbidden_code: &str,
    not_found_code: &str,
) -> Result<String, ContentFault> {
    const CHAPTER_BODY_MAX_BYTES: usize = 10 * 1024 * 1024;

    // The `:kind` suffix is internal to the fs/read_text_file boundary;
    // normalize before matching so this surface keeps exporting the exact
    // legacy field and the wire shape (`details.field`) stays unchanged.
    let path = resolve_guarded_path_async(workspace_root.to_path_buf(), rel_path.to_string(), true)
        .await
        .map_err(strip_chapter_path_kind)
        .map_err(|e| match e {
            CoreError::InvalidInput { ref field, .. } if field == "chapter_path_forbidden" => {
                ContentFault::BadRequest {
                    code: forbidden_code.to_string(),
                    message: format!("chapter path '{rel_path}' escapes workspace root"),
                }
            }
            other => ContentFault::Core(other),
        })?;

    let metadata = tokio::fs::metadata(&path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ContentFault::NotFound(format!("{not_found_code}: file not found at '{rel_path}'"))
        } else {
            ContentFault::Internal {
                code: "FILE_READ_ERROR".to_string(),
                message: format!("failed to read metadata for '{rel_path}': {e}"),
            }
        }
    })?;

    let max_bytes = u64::try_from(CHAPTER_BODY_MAX_BYTES).unwrap_or(u64::MAX);
    if metadata.len() > max_bytes {
        return Err(ContentFault::BadRequest {
            code: "chapter_body_too_large".to_string(),
            message: format!(
                "chapter body at '{rel_path}' is {size} bytes, exceeding the maximum of {max} bytes",
                size = metadata.len(),
                max = CHAPTER_BODY_MAX_BYTES
            ),
        });
    }

    match tokio::fs::read_to_string(&path).await {
        Ok(content) => Ok(content),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ContentFault::NotFound(format!(
            "{not_found_code}: file not found at '{rel_path}'"
        ))),
        Err(e) => Err(ContentFault::Internal {
            code: "FILE_READ_ERROR".to_string(),
            message: format!("failed to read '{rel_path}': {e}"),
        }),
    }
}

/// Atomically write plain `content` to `rel_path` under `workspace_root`,
/// creating parent directories as needed (temp+rename+file fsync+dir fsync).
///
/// Persist per-chapter outline prose to the `outline_path` markdown file with
/// the same durability pattern as every chapter-file write path.
pub async fn atomic_write_text(
    workspace_root: &Path,
    rel_path: &str,
    content: String,
) -> Result<(), CoreError> {
    let target =
        resolve_guarded_path_async(workspace_root.to_path_buf(), rel_path.to_string(), false)
            .await?;

    if let Some(parent) = target.parent() {
        create_parent_dirs(parent)
            .await
            .map_err(|e| CoreError::Internal {
                category: format!(
                "DIRECTORY_CREATE_ERROR: failed to create parent directories for '{rel_path}': {e}"
            ),
            })?;
    }

    fsync_write_atomic(target, content)
        .await
        .map_err(|e| CoreError::Internal {
            category: format!("OUTLINE_WRITE_ERROR: failed to write outline to '{rel_path}': {e}"),
        })
}

/// Validate that a requested chapter status transition is allowed.
///
/// The table lives in [`crate::chapter_status`] so the outline endpoint
/// answers identically.
fn validate_status_transition(from: &str, to: &str, confirmed: bool) -> Result<(), ContentFault> {
    // A published chapter is not a confirmable transition source: no status
    // patch may mutate it, with or without the flag. Say so instead of
    // advertising a confirmation that the structural guard would still refuse.
    if from == "published" {
        let refusal = crate::chapter_status::StatusRefusal::PublishedChapter;
        return Err(ContentFault::BadRequest {
            code: refusal.code().to_string(),
            message: refusal.message(),
        });
    }
    if crate::chapter_status::transition_allowed(from, to, confirmed) {
        return Ok(());
    }
    let refusal = crate::chapter_status::StatusRefusal::Transition {
        from: from.to_string(),
        to: to.to_string(),
    };
    Err(ContentFault::BadRequest {
        code: refusal.code().to_string(),
        message: refusal.message(),
    })
}

impl CoreService {
    /// Best-effort workspace root for editability probes (`None` when unset).
    pub(crate) fn optional_workspace_root(
        &self,
        principal: &Principal,
    ) -> Result<Option<PathBuf>, CoreError> {
        Ok(self
            .work_workspace_path(principal)?
            .filter(|s| !s.is_empty())
            .map(PathBuf::from))
    }

    /// Required workspace root; `Uninitialized` mirrors the pre-extraction
    /// handler behavior when no active workspace root is configured.
    pub(crate) fn workspace_root(&self, principal: &Principal) -> Result<PathBuf, CoreError> {
        self.optional_workspace_root(principal)?
            .ok_or(CoreError::Uninitialized)
    }

    /// Cursor-paginated chapter summaries for a Work.
    ///
    /// # Errors
    /// Returns [`CoreError::AuthRequired`] when the principal fails
    /// verification, [`CoreError::NotFound`] for an unknown or foreign Work,
    /// [`CoreError::InvalidInput`] for a malformed cursor, and
    /// [`CoreError::Internal`] (legacy `DATABASE_ERROR`/`CONTRACT_ERROR`
    /// carriers) for storage or contract faults.
    pub async fn list_chapters(
        &self,
        principal: &Principal,
        work_id: String,
        query: ListChaptersQuery,
    ) -> CoreResult<ListChaptersResponse> {
        self.verify_principal(principal)?;
        self.resolve_owned_work(principal, &work_id).await?;
        let response = list_chapters(self, &work_id, query)
            .await
            .map_err(CoreError::from)?;
        self.verify_principal(principal)?;
        Ok(response)
    }

    /// Chapter detail (metadata + protection + editability probe).
    ///
    /// # Errors
    /// As [`CoreService::list_chapters`]; additionally
    /// [`CoreError::InvalidInput`] for a non-positive chapter number.
    pub async fn chapter_detail(
        &self,
        principal: &Principal,
        work_id: String,
        chapter_id: String,
        query: CoreChapterContentQuery,
    ) -> CoreResult<ChapterDetail> {
        self.verify_principal(principal)?;
        self.resolve_owned_work(principal, &work_id).await?;
        let root = self.optional_workspace_root(principal)?;
        let detail = chapter_detail(self, &work_id, &chapter_id, query, root.as_deref())
            .await
            .map_err(CoreError::from)?;
        self.verify_principal(principal)?;
        Ok(detail)
    }

    /// Read the per-chapter outline markdown.
    ///
    /// # Errors
    /// As [`CoreService::chapter_detail`]; additionally [`CoreError::NotFound`]
    /// when the chapter has no `outline_path` or the file is missing, and
    /// [`CoreError::InvalidInput`] with `chapter_outline_path_forbidden` when
    /// the stored path escapes the workspace root.
    pub async fn chapter_outline(
        &self,
        principal: &Principal,
        work_id: String,
        chapter_id: String,
        query: CoreChapterContentQuery,
    ) -> CoreResult<ChapterOutline> {
        self.verify_principal(principal)?;
        self.resolve_owned_work(principal, &work_id).await?;
        let root = self.workspace_root(principal)?;
        let outline = chapter_outline(self, &work_id, &chapter_id, query, &root)
            .await
            .map_err(CoreError::from)?;
        self.verify_principal(principal)?;
        Ok(outline)
    }

    /// Read the chapter body markdown (read-only).
    ///
    /// # Errors
    /// As [`CoreService::chapter_detail`]; additionally [`CoreError::NotFound`]
    /// when the chapter has no `body_path` or the file is missing,
    /// [`CoreError::InvalidInput`] with `chapter_body_path_forbidden` when the
    /// stored path escapes the workspace root, and `chapter_body_too_large`
    /// beyond the 10 MiB cap.
    pub async fn chapter_body(
        &self,
        principal: &Principal,
        work_id: String,
        chapter_id: String,
        query: CoreChapterContentQuery,
    ) -> CoreResult<ChapterBody> {
        self.verify_principal(principal)?;
        self.resolve_owned_work(principal, &work_id).await?;
        let root = self.workspace_root(principal)?;
        let body = chapter_body(self, &work_id, &chapter_id, query, &root)
            .await
            .map_err(CoreError::from)?;
        self.verify_principal(principal)?;
        Ok(body)
    }

    /// Partial structure update of a chapter (slug/word count/volume/status).
    ///
    /// `holder` is the per-Work runtime-lock caller label (see
    /// [`WorkLock::acquire`]); the daemon content surface passes `http`.
    ///
    /// # Errors
    /// As [`CoreService::chapter_detail`]; additionally
    /// [`CoreError::Forbidden`] under read-only core access or when the Work
    /// is runtime-locked, and [`CoreError::InvalidInput`] with the legacy
    /// `chapter_title_unsupported` / `chapter_status_transition_invalid` /
    /// `chapter_structure_edit_blocked` /
    /// `chapter_structure_confirmation_required` codes.
    pub async fn patch_chapter(
        &self,
        principal: &Principal,
        holder: &str,
        work_id: String,
        chapter_id: String,
        query: CoreChapterContentQuery,
        request: PatchChapterRequest,
    ) -> CoreResult<ChapterDetail> {
        self.verify_principal(principal)?;
        self.resolve_owned_work(principal, &work_id).await?;
        self.require_work_write()?;
        let root = self.optional_workspace_root(principal)?;
        let detail = patch_chapter(
            self,
            principal,
            holder,
            &work_id,
            &chapter_id,
            query,
            request,
            root.as_deref(),
        )
        .await
        .map_err(CoreError::from)?;
        self.verify_principal(principal)?;
        Ok(detail)
    }
}

async fn list_chapters(
    service: &CoreService,
    work_id: &str,
    query: ListChaptersQuery,
) -> Result<ListChaptersResponse, ContentFault> {
    let pool = &service.inner.pool;

    let (cursor_volume, cursor_chapter) = decode_chapter_cursor(query.cursor.as_ref())?;
    let limit = u32::try_from(query.limit.map_or(50, |l| l.get().min(100))).unwrap_or(50);
    let fetch_limit = i64::from(limit.saturating_add(1));

    let status_filter = query
        .status
        .as_ref()
        .map(nexus_contracts::list_chapters_query::NexusChapterStatus::as_str);

    let records = work_chapters::list_chapters_paginated(
        pool,
        work_id,
        status_filter,
        fetch_limit,
        cursor_volume,
        cursor_chapter,
    )
    .await
    .map_err(|e| ContentFault::Internal {
        code: "DATABASE_ERROR".to_string(),
        message: e.to_string(),
    })?;

    let (next_cursor, has_more) = chapter_page_meta(&records, limit);
    let mut items = Vec::new();
    for r in records
        .iter()
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
    {
        items.push(to_summary(r)?);
    }

    Ok(ListChaptersResponse {
        items: wire_cast(items)?,
        pagination: wire_cast(PaginationInfo {
            limit: i64::from(limit),
            next_cursor,
            has_more,
        })?,
    })
}

async fn load_chapter(
    service: &CoreService,
    work_id: &str,
    chapter: i32,
    volume: i32,
) -> Result<WorkChapterRecord, ContentFault> {
    work_chapters::get_chapter(&service.inner.pool, work_id, chapter, volume)
        .await
        .map_err(|e| ContentFault::Internal {
            code: "DATABASE_ERROR".to_string(),
            message: e.to_string(),
        })?
        .ok_or_else(|| ContentFault::NotFound(format!("chapter {chapter} volume {volume}")))
}

fn chapter_volume(query: CoreChapterContentQuery) -> i32 {
    query
        .volume
        .and_then(|v| i32::try_from(u64::from(v)).ok())
        .unwrap_or(1)
}

async fn chapter_detail(
    service: &CoreService,
    work_id: &str,
    chapter_id: &str,
    query: CoreChapterContentQuery,
    root: Option<&Path>,
) -> Result<ChapterDetail, ContentFault> {
    let chapter = parse_chapter(chapter_id)?;
    let volume = chapter_volume(query);
    let record = load_chapter(service, work_id, chapter, volume).await?;
    to_detail(&record, root)
}

async fn chapter_outline(
    service: &CoreService,
    work_id: &str,
    chapter_id: &str,
    query: CoreChapterContentQuery,
    workspace_root: &Path,
) -> Result<ChapterOutline, ContentFault> {
    let chapter = parse_chapter(chapter_id)?;
    let volume = chapter_volume(query);
    let record = load_chapter(service, work_id, chapter, volume).await?;

    let outline_path = record
        .outline_path
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ContentFault::NotFound(format!(
                "chapter {chapter} volume {volume} has no outline_path"
            ))
        })?;

    let content = read_guarded_file(
        workspace_root,
        outline_path,
        "chapter_outline_path_forbidden",
        "chapter_outline_not_found",
    )
    .await?;

    Ok(ChapterOutline {
        work_id: record.work_id,
        chapter: nz(i64::from(record.chapter)),
        volume: nz(i64::from(record.volume.unwrap_or(1))),
        outline_path: outline_path.to_string(),
        content,
        updated_at: record.updated_at,
    })
}

async fn chapter_body(
    service: &CoreService,
    work_id: &str,
    chapter_id: &str,
    query: CoreChapterContentQuery,
    workspace_root: &Path,
) -> Result<ChapterBody, ContentFault> {
    let chapter = parse_chapter(chapter_id)?;
    let volume = chapter_volume(query);
    let record = load_chapter(service, work_id, chapter, volume).await?;

    let body_path = record
        .body_path
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ContentFault::NotFound(format!(
                "chapter {chapter} volume {volume} has no body_path"
            ))
        })?;

    let content = read_guarded_file(
        workspace_root,
        body_path,
        "chapter_body_path_forbidden",
        "chapter_body_not_found",
    )
    .await?;

    Ok(ChapterBody {
        work_id: record.work_id,
        chapter: nz(i64::from(record.chapter)),
        volume: nz(i64::from(record.volume.unwrap_or(1))),
        body_path: body_path.to_string(),
        content,
        frontmatter: serde_json::Map::new(),
        read_only: true,
        updated_at: record.updated_at,
    })
}

#[allow(clippy::too_many_arguments)] // mirrors the generated request DTO field set
#[allow(clippy::too_many_lines)]
async fn patch_chapter(
    service: &CoreService,
    principal: &Principal,
    holder: &str,
    work_id: &str,
    chapter_id: &str,
    query: CoreChapterContentQuery,
    req: PatchChapterRequest,
    root: Option<&Path>,
) -> Result<ChapterDetail, ContentFault> {
    let pool = &service.inner.pool;
    let creator_id = principal.creator_id();
    let chapter = parse_chapter(chapter_id)?;
    let volume = chapter_volume(query);

    if req.title.is_some() {
        return Err(ContentFault::BadRequest {
            code: "chapter_title_unsupported".to_string(),
            message: "title is display-only in V1.65; use outline frontmatter or slug instead"
                .to_string(),
        });
    }

    let lock = WorkLock::acquire(pool, creator_id, work_id, holder).await?;

    // Finalize does not bump `outline_revision`; guarding a record read before
    // the lock would let a concurrent finalize slip between the read and the
    // write. Re-read under the lock and guard that status.
    let record = match load_chapter(service, work_id, chapter, volume).await {
        Ok(record) => record,
        Err(err) => {
            lock.release().await;
            return Err(err);
        }
    };

    if let Some(target_status) = &req.status {
        let target = target_status.as_str();
        if let Err(err) = validate_status_transition(
            &record.status,
            target,
            req.confirm_structural_edit.unwrap_or(false),
        ) {
            lock.release().await;
            return Err(err);
        }
    }

    let has_structural_edit = req.slug.is_some()
        || req.planned_word_count.is_some()
        || req.volume.is_some()
        || req.status.is_some();

    // This route has no prose field: every accepted field is structural.
    if let Some(refusal) = crate::chapter_status::structural_edit_refusal(
        &record.status,
        has_structural_edit,
        has_structural_edit,
        req.confirm_structural_edit.unwrap_or(false),
    ) {
        lock.release().await;
        return Err(ContentFault::BadRequest {
            code: refusal.code().to_string(),
            message: refusal.message(),
        });
    }

    let updated: Result<WorkChapterRecord, ContentFault> = async {
        let patch = PatchChapterParams {
            slug: req.slug.map(|s| s.to_string()),
            planned_word_count: req
                .planned_word_count
                .map(|v| i32::try_from(v).unwrap_or(i32::MAX)),
            volume: req.volume.map(|v| i32::try_from(u64::from(v)).unwrap_or(1)),
            status: req.status.as_ref().map(ToString::to_string),
        };

        let now = chrono::Utc::now().to_rfc3339();
        work_chapters::patch_chapter(pool, work_id, chapter, volume, &patch, &now)
            .await
            .map_err(|e| ContentFault::Internal {
                code: "DATABASE_ERROR".to_string(),
                message: e.to_string(),
            })?
            .then_some(())
            .ok_or_else(|| ContentFault::NotFound(format!("chapter {chapter} volume {volume}")))?;

        let fetch_volume = patch.volume.unwrap_or(volume);
        work_chapters::get_chapter(pool, work_id, chapter, fetch_volume)
            .await
            .map_err(|e| ContentFault::Internal {
                code: "DATABASE_ERROR".to_string(),
                message: e.to_string(),
            })?
            .ok_or_else(|| {
                ContentFault::NotFound(format!("chapter {chapter} volume {fetch_volume}"))
            })
    }
    .await;

    lock.release().await;
    let record = updated?;
    to_detail(&record, root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cleanup_temp_on_failure_removes_only_a_temp_this_write_created() {
        let dir = tempfile::tempdir().expect("temp dir");
        let temp_path = dir.path().join("chapter.md.tmp.1.1");
        std::fs::write(&temp_path, "staged bytes").expect("seed temp file");

        let err = cleanup_temp_on_failure(
            Err(AtomicWriteFailure::before_rename(std::io::Error::other(
                "join failure",
            ))),
            &temp_path,
            true,
        )
        .await
        .expect_err("error propagates");
        assert_eq!(err.error.kind(), std::io::ErrorKind::Other);
        assert!(!temp_path.exists(), "an owned temp file is removed");

        std::fs::write(&temp_path, "someone else's bytes").expect("reseed temp file");
        cleanup_temp_on_failure(
            Err(AtomicWriteFailure::before_rename(std::io::Error::other(
                "open refused",
            ))),
            &temp_path,
            false,
        )
        .await
        .expect_err("error propagates");
        assert_eq!(
            std::fs::read(&temp_path).expect("read temp"),
            b"someone else's bytes",
            "an entry this run never created is left alone"
        );

        cleanup_temp_on_failure(Ok(()), &temp_path, true)
            .await
            .expect("ok passes through");
        assert!(temp_path.exists(), "successful write keeps the temp path");
    }

    /// The reported variant separates a pre-rename refusal from a write whose
    /// bytes are already in place, so a batch counts only writes that changed
    /// the tree. A rename over an existing directory is a portable, deterministic
    /// pre-rename refusal.
    #[tokio::test]
    async fn reported_atomic_write_marks_a_rename_refusal_as_not_landed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("occupied");
        std::fs::create_dir_all(&target).expect("target directory");
        let temp_path = dir.path().join("staged.tmp.1.1");

        let failure = fsync_write_atomic_reported_at(
            target.clone(),
            temp_path.clone(),
            "new bytes".to_string(),
            None,
            false,
        )
        .await
        .expect_err("renaming a file over a directory fails");

        assert!(!failure.landed, "a rename refusal publishes nothing");
        assert!(target.is_dir(), "the refusing target is untouched");
        assert!(!temp_path.exists(), "the owned temp is cleaned up");
    }

    /// The cancellation settlement is bounded: a deliberately unsettled worker
    /// cannot hold it forever, and anything the late worker tries refuses.
    /// A published gate held past the deadline cannot hang `Drop`: the final
    /// read is bounded on the same deadline and returns zero, and rollback for
    /// the in-flight artifact is best-effort.
    /// A cancellation that cannot take the gate still returns every landing
    /// already confirmed, so an earlier artifact is not dropped from rollback.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_keeps_the_confirmed_prefix_while_the_gate_is_held() {
        let progress = WorkArtifactBatchProgress::new();
        progress
            .publish(|| ((), true), || {})
            .expect("the first artifact lands");
        assert_eq!(progress.observed(), 1);

        let holder = progress.clone();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            holder.publish(
                || {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
                    ((), true)
                },
                || {},
            )
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the second publication holds the landed gate");

        let started = std::time::Instant::now();
        let observed = progress.cancel_and_observed();
        let elapsed = started.elapsed();
        assert_eq!(observed, 1, "the confirmed prefix survives a held gate");
        assert!(
            elapsed < nexus_capability::PUBLICATION_SETTLEMENT_TIMEOUT * 3,
            "the settlement is bounded: {elapsed:?}"
        );

        release_tx.send(()).expect("release the held publisher");
        assert!(handle.join().expect("join the held publisher").is_ok());
        assert_eq!(progress.observed(), 2, "both landings are recorded");

        let late = progress.publish(|| ((), true), || {});
        assert!(
            late.is_err(),
            "the cancelled receipt refuses a late publication"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_returns_within_the_bound_while_the_landed_gate_is_held() {
        let progress = WorkArtifactBatchProgress::new();
        let holder = progress.clone();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            holder.publish(
                || {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
                    ((), true)
                },
                || {},
            )
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the publisher holds the landed gate");

        let started = std::time::Instant::now();
        let observed = progress.cancel_and_observed();
        let elapsed = started.elapsed();
        assert_eq!(
            observed, 0,
            "a gate still held at the deadline is not observable"
        );
        assert!(
            elapsed < nexus_capability::PUBLICATION_SETTLEMENT_TIMEOUT * 3,
            "the final read is bounded: {elapsed:?}"
        );

        release_tx.send(()).expect("release the held publisher");
        let published = handle.join().expect("join the held publisher");
        assert!(published.is_ok(), "the in-flight publication finishes");

        let late = progress.publish(|| ((), true), || {});
        assert!(
            late.is_err(),
            "the cancelled receipt refuses a late publication"
        );
        assert_eq!(
            progress.observed(),
            1,
            "the held artifact's landing is best-effort"
        );
    }

    #[tokio::test]
    async fn cancellation_settles_within_the_documented_bound() {
        let progress = WorkArtifactBatchProgress::new();
        let registration = progress.register_publication();

        let started = std::time::Instant::now();
        let observed = progress.cancel_and_observed();
        let elapsed = started.elapsed();

        assert_eq!(observed, 0, "nothing landed");
        assert!(
            elapsed >= nexus_capability::PUBLICATION_SETTLEMENT_TIMEOUT,
            "the settlement waits for the bound before giving up: {elapsed:?}"
        );
        assert!(
            elapsed
                < nexus_capability::PUBLICATION_SETTLEMENT_TIMEOUT
                    + std::time::Duration::from_secs(2),
            "the settlement is bounded: {elapsed:?}"
        );

        // The unsettled worker still refuses and never publishes.
        let published = std::cell::Cell::new(false);
        let result = progress.publish(
            || {
                published.set(true);
                ((), true)
            },
            || {},
        );
        assert!(result.is_err(), "a cancelled batch refuses the late write");
        assert!(!published.get(), "the late write never runs");
        assert_eq!(progress.observed(), 0);

        drop(registration);
    }

    /// A worker that passes the cancelled check, then fails the real commit (a
    /// no-replace collision), unlinks its own temp even though the outer future
    /// was dropped and never runs its cleanup.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_publication_worker_cleans_its_temp_when_the_future_is_dropped() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("occupied.md");
        std::fs::write(&target, "user bytes").expect("seed target");
        let (entered, release) = suspend_before_commit(&target);

        let progress = WorkArtifactBatchProgress::new();
        let worker_progress = progress.clone();
        let worker_target = target.clone();
        let handle = tokio::spawn(async move {
            fsync_write_atomic_reported_guarded(
                worker_target,
                "template bytes".to_string(),
                &worker_progress,
                true,
            )
            .await
        });

        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::task::spawn_blocking(move || {
                entered.recv_timeout(std::time::Duration::from_secs(10))
            }),
        )
        .await
        .expect("the worker reaches its pre-commit rendezvous")
        .expect("join the rendezvous probe")
        .expect("the worker reports entering");

        // The outer future is dropped at the publication await; the worker keeps
        // running because it was already handed to the blocking pool.
        handle.abort();
        assert!(
            handle
                .await
                .expect_err("the abort cancels the outer future")
                .is_cancelled(),
            "the outer future is cancelled"
        );
        release.send(()).expect("release the worker");

        // Settlement drains the worker, which must clean up before finishing.
        let settle = progress.clone();
        tokio::task::spawn_blocking(move || {
            settle.wait_publications_idle(nexus_capability::PUBLICATION_SETTLEMENT_TIMEOUT)
        })
        .await
        .expect("join the settlement drain");

        assert_eq!(progress.observed(), 0, "nothing landed");
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "user bytes",
            "the no-replace collision leaves the existing target untouched"
        );
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .expect("dir readable")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".nexus-atomic-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "the worker unlinks its own temp: {leftovers:?}"
        );
    }

    /// The bounded fault injection reports a failure after the rename: the
    /// target already holds the new bytes, so the batch must count it as landed
    /// and a rollback must undo it.
    #[tokio::test]
    async fn injected_post_rename_failure_reports_landed_bytes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("chapter.md");
        std::fs::write(&target, "old bytes").expect("seed target");
        inject_post_rename_failure(&target);

        let failure = fsync_write_atomic_reported(target.clone(), "new bytes".to_string(), false)
            .await
            .expect_err("the injected failure reports after the rename");

        assert!(failure.landed, "the rename already published the bytes");
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "new bytes",
            "the injected failure happens after publication"
        );

        // One-shot: the next write to the same target succeeds.
        fsync_write_atomic_reported(target.clone(), "later bytes".to_string(), false)
            .await
            .expect("the injection is consumed");
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "later bytes"
        );
    }

    /// AUDIT-005 review: an occupied selected temp path is refused, and the
    /// cleanup-owning layer must neither unlink that pre-existing entry nor
    /// touch the destination.
    #[tokio::test]
    async fn occupied_temp_path_leaves_the_existing_entry_and_target_intact() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("chapter.md");
        std::fs::write(&target, "old bytes").expect("seed target");
        let temp_path = dir.path().join("chapter.md.tmp.occupied");
        std::fs::write(&temp_path, "another writer's staged bytes").expect("occupy temp path");

        let error =
            fsync_write_atomic_at(target.clone(), temp_path.clone(), "new bytes".to_string())
                .await
                .expect_err("exclusive creation refuses the occupied path");

        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(&temp_path).expect("read occupied entry"),
            b"another writer's staged bytes",
            "the refused entry is not unlinked"
        );
        assert_eq!(
            std::fs::read(&target).expect("read target"),
            b"old bytes",
            "the destination is untouched"
        );
    }

    /// The same refusal must leave a symlink planted at the temp path alone.
    #[cfg(unix)]
    #[tokio::test]
    async fn occupied_symlink_temp_path_is_left_alone() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("chapter.md");
        std::fs::write(&target, "old bytes").expect("seed target");
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, "do not touch").expect("seed victim");
        let temp_path = dir.path().join("chapter.md.tmp.link");
        symlink(&victim, &temp_path).expect("plant symlink at the temp path");

        let error =
            fsync_write_atomic_at(target.clone(), temp_path.clone(), "new bytes".to_string())
                .await
                .expect_err("exclusive creation refuses the symlink");

        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(
            temp_path.symlink_metadata().is_ok(),
            "the refused symlink is not unlinked"
        );
        assert_eq!(
            std::fs::read(&victim).expect("read victim"),
            b"do not touch",
            "the symlink target is untouched"
        );
        assert_eq!(
            std::fs::read(&target).expect("read target"),
            b"old bytes",
            "the destination is untouched"
        );
    }

    /// Dropping `fsync_write_atomic` while its prepare stage is still queued
    /// on the blocking pool leaves the target untouched and no staged sibling
    /// file behind — proven after the cancelled task has fully exited, not
    /// just after its bytes landed.
    ///
    /// The runtime runs `max_blocking_threads(1)`, and the pool dispatches
    /// queued `spawn_blocking` tasks in submission order. The first slot is
    /// parked on a channel while the write is cancelled; once released, the
    /// cancelled task's prepare runs to completion and exits the pool, and
    /// only then does the second (sentinel) blocking task resolve. The
    /// sentinel's resolution is therefore the ordering proof that the
    /// cancelled task has left the pool and any tail work it might have
    /// performed is done — including a hypothetical rename or a temp file
    /// resurrected after the guard's cleanup.
    #[test]
    fn cancelled_prepare_leaves_target_content_intact() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("chapter.md");
        std::fs::write(&target, "old bytes").expect("seed target");

        let rt = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .expect("runtime");
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        rt.block_on(async {
            let holder = tokio::task::spawn_blocking(move || {
                let _ = release_rx.blocking_recv();
            });
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;

            let write = fsync_write_atomic(target.clone(), "new bytes".to_string());
            let outcome = tokio::time::timeout(std::time::Duration::from_millis(200), write).await;
            assert!(
                outcome.is_err(),
                "prepare must still be queued when the write is cancelled"
            );
            let _ = release_tx.send(());
            tokio::task::spawn_blocking(|| ())
                .await
                .expect("sentinel resolves");
            holder.await.expect("holder finishes");

            assert_eq!(
                std::fs::read_to_string(&target).expect("read target"),
                "old bytes",
                "cancelled write leaves the previous content in place"
            );

            let residual: Vec<String> = std::fs::read_dir(dir.path())
                .expect("read temp dir")
                .map(|entry| entry.expect("dir entry").file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| name.contains(ATOMIC_TEMP_PREFIX))
                .collect();
            assert!(
                residual.is_empty(),
                "cancelled write leaves no staged temp file: {residual:?}"
            );
        });
    }

    /// Dropping a single write while its publication worker is suspended
    /// before commit cancels the worker under the publication synchronization,
    /// so releasing the WorkLock cannot let the cancelled write overwrite a
    /// newer save.
    #[test]
    fn cancelled_single_write_does_not_publish_after_the_work_lock_is_released() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .expect("runtime");
        let (dir, pool) = rt.block_on(lock_fixture());
        let target = dir.path().join("chapter.md");
        std::fs::write(&target, "old bytes").expect("seed target");
        let (entered, release) = suspend_before_commit(&target);

        rt.block_on(async {
            let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel();
            let pool_for_task = pool.clone();
            let target_for_task = target.clone();
            let handle = tokio::spawn(async move {
                let _lock = WorkLock::acquire(&pool_for_task, "ctr_test", LOCK_TEST_WORK, "http")
                    .await
                    .expect("acquire");
                let _ = acquired_tx.send(());
                fsync_write_atomic_reported(target_for_task, "new bytes".to_string(), false).await
            });

            acquired_rx.await.expect("the write future acquired its lock");
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let _ = entered_tx.send(
                    entered.recv_timeout(std::time::Duration::from_secs(10)),
                );
            });
            entered_rx
                .await
                .expect("join the suspension probe")
                .expect("the publication worker suspends before commit");

            handle.abort();
            assert!(
                handle
                    .await
                    .expect_err("aborting cancels the write")
                    .is_cancelled(),
                "the write future is cancelled"
            );
            wait_until_unlocked(&pool).await;

            release.send(()).expect("release the suspended worker");
            tokio::task::spawn_blocking(|| ())
                .await
                .expect("sentinel resolves after the cancelled worker exits");

            assert_eq!(
                std::fs::read_to_string(&target).expect("read target"),
                "old bytes",
                "the cancelled write must not overwrite after the lock is released"
            );
        });
    }

    /// The target is an existing directory, so prepare stages the temp file
    /// (disarming `TempFileGuard`) and the commit rename fails: only the
    /// `cleanup_temp_on_failure` call site can remove the staged temp.
    #[tokio::test]
    async fn failed_commit_removes_the_staged_temp_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("chapter");
        std::fs::create_dir(&target).expect("target directory");

        fsync_write_atomic(target.clone(), "new bytes".to_string())
            .await
            .expect_err("rename over a directory fails");

        assert!(target.is_dir(), "failed write leaves the target untouched");
        let residual: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read temp dir")
            .map(|entry| entry.expect("dir entry").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| name.contains(ATOMIC_TEMP_PREFIX))
            .collect();
        assert!(
            residual.is_empty(),
            "failed commit leaves no staged temp file: {residual:?}"
        );
    }

    /// AUDIT-005: overlapping writes to one destination each publish through
    /// a private staging file. Every write succeeds, the destination ends
    /// with one writer's complete bytes, and no staging sibling survives.
    #[tokio::test]
    async fn concurrent_writes_publish_and_leave_no_staging_residue() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("chapter.md");
        std::fs::write(&target, "old bytes").expect("seed target");

        let mut writes = Vec::new();
        for index in 0..8 {
            let target = target.clone();
            writes.push(tokio::spawn(async move {
                fsync_write_atomic(target, format!("writer-{index}"))
                    .await
                    .expect("each overlapping write publishes");
            }));
        }
        for write in writes {
            write.await.expect("write task joins");
        }

        let published = std::fs::read_to_string(&target).expect("read target");
        assert!(
            (0..8).any(|index| published == format!("writer-{index}")),
            "the destination holds one writer's complete bytes: {published:?}"
        );
        let entries: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read temp dir")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            entries,
            vec!["chapter.md".to_string()],
            "no staging sibling survives a successful write: {entries:?}"
        );
    }

    /// QC3-F01: a 223-byte `*.md` component is legal, so staging must not
    /// derive its name from that stem and push past the 255-byte component
    /// limit. The write publishes and cleans up like any other.
    #[tokio::test]
    async fn long_valid_destination_name_still_publishes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join(format!("ch01-{}.md", "a".repeat(215)));
        assert_eq!(
            target.file_name().expect("file name").len(),
            223,
            "the destination component stays a legal 223 bytes"
        );

        fsync_write_atomic(target.clone(), "chapter bytes".to_string())
            .await
            .expect("a valid long destination must not limit the staging name");

        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "chapter bytes"
        );
        let entries: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read temp dir")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "the long-name write leaves only its destination: {entries:?}"
        );
    }

    #[test]
    fn io_kind_code_names_the_request_shaping_kinds() {
        assert_eq!(io_kind_code(std::io::ErrorKind::NotFound), "not_found");
        assert_eq!(
            io_kind_code(std::io::ErrorKind::PermissionDenied),
            "permission_denied"
        );
        assert_eq!(
            io_kind_code(std::io::ErrorKind::NotADirectory),
            "not_a_directory"
        );
        assert_eq!(io_kind_code(std::io::ErrorKind::Other), "other");
        assert_eq!(io_kind_code(std::io::ErrorKind::InvalidInput), "other");
    }

    #[test]
    fn must_exist_reports_an_unresolvable_workspace_root_as_unresolvable_not_escape() {
        let missing_root = tempfile::tempdir().expect("temp dir").path().join("gone");

        let error = resolve_guarded_path(&missing_root, "chapter.md", true)
            .expect_err("an unresolvable workspace root refuses");

        match error {
            CoreError::InvalidInput { field, reason } => {
                assert_eq!(
                    field,
                    format!("chapter_path_unresolvable:{ROOT_UNRESOLVABLE_CODE}"),
                    "root resolution failure carries its own machine code: {field}"
                );
                assert!(
                    reason.contains("workspace root"),
                    "the reason names the root, not the chapter: {reason}"
                );
            }
            other => panic!("expected InvalidInput, got {other:?}"),
        }
    }

    const LOCK_TEST_WORK: &str = "wrk_lock_abort";

    async fn lock_fixture() -> (tempfile::TempDir, sqlx::SqlitePool) {
        let dir = tempfile::tempdir().expect("temp dir");
        let pool = nexus_local_db::init_engine_pool(&dir.path().join("state.db"))
            .await
            .expect("engine pool")
            .clone_pool();
        nexus_local_db::works::create_work(
            &pool,
            &crate::owner::fixtures::work_record(
                LOCK_TEST_WORK,
                "ctr_test",
                "demo",
                "My Novel",
                "Write a great novel",
                "A sci-fi thriller",
            ),
        )
        .await
        .expect("work row");
        (dir, pool)
    }

    async fn lock_holder(pool: &sqlx::SqlitePool) -> Option<String> {
        nexus_local_db::runtime_lock::current_holder(pool, "ctr_test", LOCK_TEST_WORK)
            .await
            .expect("holder read")
    }

    async fn wait_until_unlocked(pool: &sqlx::SqlitePool) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while lock_holder(pool).await.is_some() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the lock releases before TTL");
    }

    #[tokio::test]
    async fn cancelled_write_future_releases_the_work_lock_before_ttl() {
        let (_dir, pool) = lock_fixture().await;
        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel();
        let pool_for_task = pool.clone();
        let handle = tokio::spawn(async move {
            let _lock = WorkLock::acquire(&pool_for_task, "ctr_test", LOCK_TEST_WORK, "http")
                .await
                .expect("acquire");
            let _ = acquired_tx.send(());
            std::future::pending::<()>().await;
        });

        acquired_rx
            .await
            .expect("the write future acquired its lock");
        assert!(
            lock_holder(&pool).await.is_some(),
            "the holder is recorded while the write future is pending"
        );

        handle.abort();
        assert!(handle
            .await
            .expect_err("aborting cancels the task")
            .is_cancelled());
        wait_until_unlocked(&pool).await;
    }

    #[tokio::test]
    async fn normal_work_lock_release_releases_once_and_drop_does_not_release_again() {
        let (_dir, pool) = lock_fixture().await;

        let lock = WorkLock::acquire(&pool, "ctr_test", LOCK_TEST_WORK, "http")
            .await
            .expect("acquire");
        let holder = lock.holder.clone();
        assert!(lock_holder(&pool).await.is_some());
        lock.release().await;
        assert!(
            lock_holder(&pool).await.is_none(),
            "explicit release clears the holder"
        );

        // Put the same holder back and drop an already-released guard: a
        // stray Drop release would clear it, so the holder must stay put.
        sqlx::query(
            "UPDATE works SET runtime_lock_holder = ?, runtime_lock_acquired_at = ? \
             WHERE work_id = ?",
        )
        .bind(&holder)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(LOCK_TEST_WORK)
        .execute(&pool)
        .await
        .expect("restore holder");
        drop(WorkLock {
            pool: pool.clone(),
            creator_id: "ctr_test".into(),
            work_id: LOCK_TEST_WORK.into(),
            holder: holder.clone(),
            released: true,
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            lock_holder(&pool).await.as_deref(),
            Some(holder.as_str()),
            "Drop must not release a guard whose explicit release already ran"
        );
    }

    #[test]
    fn write_branch_keeps_its_spelled_root_fallback_for_an_unresolvable_root() {
        // The write branch contract is unchanged by the must_exist root fix:
        // it still resolves against the spelled root, so a root that does not
        // resolve walks to the filesystem root and reports the historical
        // no-parent forbidden shape — not the new unresolvable encoding.
        let missing_root = tempfile::tempdir().expect("temp dir").path().join("gone");

        let error = resolve_guarded_path(&missing_root, "chapter.md", false)
            .expect_err("write branch keeps its historical fallback outcome");

        match error {
            CoreError::InvalidInput { field, .. } => assert_eq!(
                field, "chapter_path_forbidden",
                "write branch outcome is unchanged: {field}"
            ),
            other => panic!("expected InvalidInput, got {other:?}"),
        }
    }
}
