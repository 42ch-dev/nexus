//! Work byte writes for the scaffold/status builtins (ADR #485 §6.1 P2).
//!
//! Each builtin here writes below its `Works/<work_ref>/` root. The injected
//! [`WorkspaceExecutor`] carries the core `WorkArtifactPort`, so those bytes
//! land under the Work lock and the shared durability path instead of a local
//! temp+rename. Only the byte write moves: template/status rendering, scaffold
//! ordering, and the synchronous `Drop` rollback stay where they were.

use std::path::{Path, PathBuf};

use nexus_contracts::local::orchestration::WorkArtifactCommitInput;
use serde_json::Value;
use sqlx::SqlitePool;
use tracing::info;

use crate::{
    path_is_occupied, CapabilityError, WorkArtifactBatchEntry, WorkArtifactBatchError,
    WorkArtifactBatchInput, WorkArtifactBatchProgress, WorkspaceExecutor,
};

/// The injected executor, or the house "provider not wired" refusal.
///
/// # Errors
/// [`CapabilityError::WorkerUnavailable`] when the registry arm attached no
/// executor, so a Work byte write can never fall back to a local writer.
pub fn require_executor(
    executor: Option<&std::sync::Arc<dyn WorkspaceExecutor>>,
) -> Result<&dyn WorkspaceExecutor, CapabilityError> {
    executor
        .map(std::sync::Arc::as_ref)
        .ok_or(CapabilityError::WorkerUnavailable)
}

/// The orchestration context-injected identity of one capability invocation.
///
/// `_creator_id` and `_session_id` are injected by the preset state task from
/// the engine context after stripping any preset-supplied values, so they are
/// server-owned run identity rather than caller input.
pub(crate) struct TrustedRunIdentity {
    creator_id: String,
    session_id: String,
}

impl TrustedRunIdentity {
    /// Read the context-injected identity from a capability input, if present.
    pub(crate) fn from_input(input: &Value) -> Option<Self> {
        let creator_id = input.get("_creator_id")?.as_str()?;
        let session_id = input.get("_session_id")?.as_str()?;
        if creator_id.trim().is_empty() || session_id.trim().is_empty() {
            return None;
        }
        Some(Self {
            creator_id: creator_id.to_string(),
            session_id: session_id.to_string(),
        })
    }
}

/// Resolve the running schedule run's runtime-lock holder for one capability
/// invocation, when the executor recognizes its trusted session identity.
pub(crate) async fn resolve_schedule_holder(
    identity: Option<TrustedRunIdentity>,
    executor: &dyn WorkspaceExecutor,
) -> Option<String> {
    let identity = identity?;
    executor
        .trusted_schedule_holder(&identity.creator_id, &identity.session_id)
        .await
}

/// The absolute `Works/` directory a scaffold run writes into, plus the
/// workspace root the port rebuilds it under.
///
/// Resolved once per run from the executor's own workspace root — never the
/// process cwd — so existence checks, directory creation, the port commit and
/// rollback bookkeeping all address the same tree.
///
/// # Errors
/// [`CapabilityError::WorkerUnavailable`] when the executor carries no
/// workspace root, so no caller falls back to a relative path.
/// [`CapabilityError::InputInvalid`] when `works_root` resolves anywhere but
/// this executor's own `Works/` tree (external or nested), refused here before
/// the claim or any directory/byte mutation.
pub(crate) fn resolve_works_dirs(
    executor: &dyn WorkspaceExecutor,
    works_root: &Path,
) -> Result<(PathBuf, PathBuf), CapabilityError> {
    let workspace_root = executor.workspace_root()?;
    let works_dir = workspace_root.join("Works");
    if workspace_root.join(works_root) != works_dir {
        return Err(CapabilityError::InputInvalid(format!(
            "works_root must resolve to {}: {}",
            works_dir.display(),
            works_root.display()
        )));
    }
    Ok((workspace_root, works_dir))
}

/// The `work_ref` this run claimed on the works row, kept so a failed or
/// cancelled scaffold can put the prior value back.
///
/// The claim stays armed until the scaffold decides: [`Self::disarm`] keeps
/// the claimed ref, [`Self::restore`] reverts it, and the [`Drop`] guard
/// reverts it when the future is dropped before either runs.
pub struct WorkRefClaim {
    pool: Option<SqlitePool>,
    prior: Option<PriorWorkRef>,
    effective: String,
}

struct PriorWorkRef {
    creator_id: String,
    work_id: String,
    prior_ref: Option<String>,
    claimed_ref: String,
}

impl WorkRefClaim {
    /// The ref this run must use for every `Works/<ref>/` read and port commit.
    #[must_use]
    pub fn effective(&self) -> &str {
        &self.effective
    }

    /// Keep the claimed ref: the scaffold finished, so the guard must not fire.
    pub fn disarm(mut self) {
        self.prior = None;
    }

    /// Put the prior `work_ref` back after an unsuccessful scaffold.
    ///
    /// The update matches only while the row still holds the ref this run
    /// claimed, so a concurrent writer's ref is never clobbered. The guard
    /// keeps its recovery state until the update has landed, so a caller
    /// cancelled while this is pending still reverts through [`Drop`].
    ///
    /// # Errors
    /// [`CapabilityError::Internal`] when the compensating update fails; the
    /// caller reports the original scaffold error and logs this one, and the
    /// still-armed guard retries the revert on drop.
    pub async fn restore(&mut self) -> Result<(), CapabilityError> {
        let (Some(pool), Some(prior)) = (self.pool.as_ref(), self.prior.as_ref()) else {
            return Ok(());
        };
        restore_prior(pool, prior).await?;
        self.prior = None;
        Ok(())
    }
}

impl Drop for WorkRefClaim {
    fn drop(&mut self) {
        let (Some(pool), Some(prior)) = (self.pool.take(), self.prior.take()) else {
            return;
        };
        // A cancelled scaffold never reaches `restore`, so the revert has to
        // run from here. Drop cannot await; the runtime finishes the update.
        // shortcut: needs a live runtime — a cancellation while the runtime is
        // shutting down can miss the revert.
        // upgrade: when the guard can run the revert without a live runtime.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(err) = restore_prior(&pool, &prior).await {
                    tracing::warn!(
                        work_id = %prior.work_id,
                        error = %err,
                        "cancelled scaffold: restore prior work_ref failed"
                    );
                }
            });
        } else {
            tracing::warn!(
                work_id = %prior.work_id,
                "cancelled scaffold: no runtime for the prior work_ref restore"
            );
        }
    }
}

async fn restore_prior(pool: &SqlitePool, prior: &PriorWorkRef) -> Result<(), CapabilityError> {
    sqlx::query(
        "UPDATE works SET work_ref = ? \
         WHERE work_id = ? AND creator_id = ? AND work_ref = ?",
    )
    .bind(&prior.prior_ref)
    .bind(&prior.work_id)
    .bind(&prior.creator_id)
    .bind(&prior.claimed_ref)
    .execute(pool)
    .await
    .map_err(|e| CapabilityError::Internal(format!("restore work_ref: {e}")))?;
    Ok(())
}

/// Claim `work_ref` for the Work so the port can resolve `Works/<work_ref>/`.
///
/// The port resolves the Work through the works row, so a first scaffold has
/// to publish its ref before the first byte. This publishes only that minimum
/// identity; the profile and any final metadata land after the files do.
///
/// `requested` is `None` for a partial re-init that does not select
/// `work_ref`: the stored ref is then kept and returned as the effective one,
/// so the port and the filesystem reads address the same directory.
///
/// # Errors
/// [`CapabilityError::Forbidden`] when no works row belongs to `creator_id`
/// (nothing is claimed), [`CapabilityError::InputInvalid`] for a partial
/// re-init of a Work with no stored ref, [`CapabilityError::Internal`] on a
/// database failure.
pub async fn claim_work_ref(
    pool: Option<&SqlitePool>,
    creator_id: &str,
    work_id: &str,
    requested: Option<&str>,
) -> Result<WorkRefClaim, CapabilityError> {
    claim_work_ref_with_recording(pool, creator_id, work_id, requested, false).await
}

/// [`claim_work_ref`] with an explicit recording flag.
///
/// A recording (dry) run owns no row, so it performs the same ownership reads
/// and writes none of them: a missing or foreign works row still refuses (the
/// dry run meets the same gate the real run does), while the effective
/// `work_ref` is taken as-is instead of being persisted, and no rollback state
/// is armed because there is nothing to restore.
///
/// # Errors
/// Same as [`claim_work_ref`].
pub(crate) async fn claim_work_ref_with_recording(
    pool: Option<&SqlitePool>,
    creator_id: &str,
    work_id: &str,
    requested: Option<&str>,
    recording: bool,
) -> Result<WorkRefClaim, CapabilityError> {
    let Some(pool) = pool else {
        let Some(work_ref) = requested else {
            return Err(CapabilityError::InputInvalid(
                "a re-init excluding work_ref needs a works row".to_string(),
            ));
        };
        return Ok(WorkRefClaim {
            pool: None,
            prior: None,
            effective: work_ref.to_string(),
        });
    };
    let prior: Option<Option<String>> =
        sqlx::query_scalar("SELECT work_ref FROM works WHERE work_id = ? AND creator_id = ?")
            .bind(work_id)
            .bind(creator_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| CapabilityError::Internal(format!("read works row: {e}")))?;
    let Some(prior) = prior else {
        return Err(CapabilityError::Forbidden(format!(
            "work '{work_id}' has no works row for creator '{creator_id}'"
        )));
    };
    let Some(work_ref) = requested else {
        let Some(stored) = prior else {
            return Err(CapabilityError::InputInvalid(format!(
                "work '{work_id}' has no stored work_ref to re-init"
            )));
        };
        return Ok(WorkRefClaim {
            pool: Some(pool.clone()),
            prior: None,
            effective: stored,
        });
    };
    if recording {
        return Ok(WorkRefClaim {
            pool: None,
            prior: None,
            effective: work_ref.to_string(),
        });
    }
    if prior.as_deref() == Some(work_ref) {
        return Ok(WorkRefClaim {
            pool: Some(pool.clone()),
            prior: None,
            effective: work_ref.to_string(),
        });
    }
    let updated = sqlx::query("UPDATE works SET work_ref = ? WHERE work_id = ? AND creator_id = ?")
        .bind(work_ref)
        .bind(work_id)
        .bind(creator_id)
        .execute(pool)
        .await
        .map_err(|e| CapabilityError::Internal(format!("claim work_ref: {e}")))?;
    if updated.rows_affected() != 1 {
        return Err(CapabilityError::Forbidden(format!(
            "work '{work_id}' is not owned by creator '{creator_id}'"
        )));
    }
    Ok(WorkRefClaim {
        pool: Some(pool.clone()),
        prior: Some(PriorWorkRef {
            creator_id: creator_id.to_string(),
            work_id: work_id.to_string(),
            prior_ref: prior,
            claimed_ref: work_ref.to_string(),
        }),
        effective: work_ref.to_string(),
    })
}

/// Publish a scaffold's final profile + ref after its files landed.
///
/// # Errors
/// [`CapabilityError::Forbidden`] when the row is missing or not owned by
/// `creator_id`, [`CapabilityError::Internal`] on a database failure.
pub async fn publish_work_identity(
    pool: Option<&SqlitePool>,
    creator_id: &str,
    work_id: &str,
    work_profile: &str,
    work_ref: &str,
) -> Result<(), CapabilityError> {
    publish_work_identity_with_recording(pool, creator_id, work_id, work_profile, work_ref, false)
        .await
}

/// [`publish_work_identity`] with an explicit recording flag.
///
/// A recording (dry) run lands no bytes, so it publishes no identity either:
/// the works row keeps whatever profile and ref it already had. The row's
/// ownership was already checked by the run's claim.
///
/// # Errors
/// Same as [`publish_work_identity`]; a recording run never fails here.
pub(crate) async fn publish_work_identity_with_recording(
    pool: Option<&SqlitePool>,
    creator_id: &str,
    work_id: &str,
    work_profile: &str,
    work_ref: &str,
    recording: bool,
) -> Result<(), CapabilityError> {
    if recording {
        return Ok(());
    }
    let Some(pool) = pool else {
        return Ok(());
    };
    let updated = sqlx::query(
        "UPDATE works SET work_profile = ?, work_ref = ? WHERE work_id = ? AND creator_id = ?",
    )
    .bind(work_profile)
    .bind(work_ref)
    .bind(work_id)
    .bind(creator_id)
    .execute(pool)
    .await
    .map_err(|e| CapabilityError::Internal(format!("patch works row: {e}")))?;
    if updated.rows_affected() != 1 {
        return Err(CapabilityError::Forbidden(format!(
            "work '{work_id}' is not owned by creator '{creator_id}'"
        )));
    }
    Ok(())
}

/// Commit one Work artifact byte write (`<workspace_root>/Works/<work_ref>/<rel_child>`).
///
/// # Errors
/// Propagates the executor's refusal: [`CapabilityError::Forbidden`] for a
/// missing works row or a path outside the Work, [`CapabilityError::Internal`]
/// on a write failure.
pub async fn commit_work_bytes(
    executor: &dyn WorkspaceExecutor,
    workspace_root: &Path,
    work_ref: &str,
    rel_child: &Path,
    content: &str,
) -> Result<(), CapabilityError> {
    executor
        .commit_work_artifact(WorkArtifactCommitInput {
            workspace_root: workspace_root.to_string_lossy().into_owned(),
            work_ref: work_ref.to_string(),
            rel_child: rel_child.to_string_lossy().into_owned(),
            content: content.to_string(),
        })
        .await
        .map(|_| ())
}

/// Commit one Work artifact byte write under a trusted runtime-lock holder.
///
/// With a trusted holder the single artifact routes through the batch seam so
/// the holder reaches [`WorkArtifactBatchInput::trusted_holder`]; without one
/// it keeps the single-write path.
///
/// # Errors
/// Same as [`commit_work_bytes`].
pub async fn commit_work_bytes_with_holder(
    executor: &dyn WorkspaceExecutor,
    workspace_root: &Path,
    work_ref: &str,
    rel_child: &Path,
    content: &str,
    trusted_holder: Option<&str>,
) -> Result<(), CapabilityError> {
    let Some(trusted_holder) = trusted_holder else {
        return commit_work_bytes(executor, workspace_root, work_ref, rel_child, content).await;
    };
    executor
        .commit_work_artifact_batch(WorkArtifactBatchInput {
            workspace_root: workspace_root.to_string_lossy().into_owned(),
            work_ref: work_ref.to_string(),
            artifacts: vec![WorkArtifactBatchEntry {
                rel_child: rel_child.to_string_lossy().into_owned(),
                content: content.to_string(),
                replace: true,
            }],
            progress: WorkArtifactBatchProgress::new(),
            trusted_holder: Some(trusted_holder.to_string()),
        })
        .await
        .map(|_| ())
        .map_err(|failure| failure.error)
}

/// What one staged write needs undone once the batch reports it landed.
enum PlannedUndo {
    /// The write creates the file; rollback removes it.
    Create(PathBuf),
    /// The write replaces the file; rollback restores these bytes.
    Overwrite(PathBuf, Vec<u8>),
}

/// One staged artifact write and whether it may replace an existing target.
struct StagedWrite {
    rel_child: PathBuf,
    content: String,
    replace: bool,
}

/// One scaffold run's staged artifact writes, committed as ONE Work batch.
///
/// Shared by the essay, game-bible, script and novel scaffolds: each stages its
/// files, calls [`Self::flush`] once, then [`Self::commit`]s. Rollback is armed
/// only for the writes the port reported as landed, so a refused or cancelled
/// batch undoes exactly its landed prefix and never touches a path the port
/// refused — including from [`Drop`] when the run is cancelled mid-flush.
///
/// A target classified `Create` at staging (absent then) is published with
/// `replace = false`, so a file another writer created before the flush is
/// refused instead of being overwritten and then deleted by rollback. An
/// `Overwrite` entry keeps `replace = true` (the existing re-init semantics),
/// which still relies on the existing single-writer model: one scaffold per
/// Work is in flight, and no external process mutates its tree.
pub struct ScaffoldBatch {
    /// Staged artifact writes, in commit order. Nothing lands until [`flush`].
    ///
    /// [`flush`]: ScaffoldBatch::flush
    pending: Vec<StagedWrite>,
    /// What each staged write needs undone, in `pending` order — a snapshot,
    /// not armed rollback state. Only [`Self::flush`] arms it, and only for the
    /// writes the batch reports as landed: a run that fails before (or during)
    /// the flush must undo no file at all.
    planned: Vec<PlannedUndo>,
    /// Landed progress of the batch this batch is currently awaiting.
    ///
    /// Present only while `flush` is in flight: a cancelled future returns no
    /// count, so `Drop` arms rollback from what this receipt observed.
    progress: Option<WorkArtifactBatchProgress>,
    /// How many entries at the front of `planned` are already armed.
    ///
    /// `flush` arms the refusal's own prefix before it awaits settlement, and
    /// `Drop` may then run on a cancelled future: both arm through this count,
    /// so no entry is armed twice.
    armed: usize,
    /// Files that did NOT exist before — deleted on rollback.
    pub(crate) created_files: Vec<PathBuf>,
    /// Files that existed before — original content restored on rollback.
    pub(crate) overwritten_files: Vec<(PathBuf, Vec<u8>)>,
    /// Directories created — removed in reverse on rollback.
    pub(crate) created_dirs: Vec<PathBuf>,
    /// Temp files a caller armed for cleanup (a half-written local stage).
    pub(crate) temp_files: Vec<PathBuf>,
    /// Whether the executor records its writes instead of landing them. Such a
    /// run never owns a path on disk, so its rollback is inert.
    recording: bool,
    committed: bool,
}

impl ScaffoldBatch {
    /// A batch over a recording (dry) or landing executor.
    #[must_use]
    pub const fn new(recording: bool) -> Self {
        Self {
            pending: Vec::new(),
            planned: Vec::new(),
            progress: None,
            armed: 0,
            created_files: Vec::new(),
            overwritten_files: Vec::new(),
            created_dirs: Vec::new(),
            temp_files: Vec::new(),
            recording,
            committed: false,
        }
    }

    /// Mark the scaffold as committed; the [`Drop`] rollback becomes a no-op.
    /// Call only after the run's DB writes succeeded.
    pub const fn commit(&mut self) {
        self.committed = true;
    }

    /// Create a directory if it doesn't exist.
    ///
    /// Under a recording executor the checks still run — an occupied path
    /// refuses exactly as it does in a real run — but nothing is created: the
    /// bytes those directories would hold never land, so leaving them behind
    /// would change the tree a dry run promises to leave alone.
    ///
    /// # Errors
    /// [`CapabilityError::Internal`] when the path is occupied by a
    /// non-directory or the directory cannot be created.
    pub fn create_dir(&mut self, dir: &Path) -> Result<(), CapabilityError> {
        if dir.is_dir() {
            return Ok(());
        }
        if path_is_occupied(dir) {
            return Err(CapabilityError::Internal(format!(
                "mkdir {}: occupied by a non-directory",
                dir.display()
            )));
        }
        if self.recording {
            return Ok(());
        }
        std::fs::create_dir_all(dir)
            .map_err(|e| CapabilityError::Internal(format!("mkdir {}: {e}", dir.display())))?;
        self.created_dirs.push(dir.to_path_buf());
        Ok(())
    }

    /// Stage a write that may replace an existing target.
    ///
    /// If the file already exists, its original content is saved, but only as a
    /// snapshot: [`Self::flush`] arms it for rollback once the batch reports the
    /// write landed. Nothing lands here, and a run that fails before its flush
    /// rolls back no file at all.
    ///
    /// # Errors
    /// [`CapabilityError::Internal`] when an existing target cannot be read.
    pub fn write_file(
        &mut self,
        workspace_root: &Path,
        work_ref: &str,
        rel_child: &Path,
        content: &str,
    ) -> Result<(), CapabilityError> {
        let path = workspace_root.join("Works").join(work_ref).join(rel_child);
        let original = if path_is_occupied(&path) {
            let data = std::fs::read(&path).map_err(|e| {
                CapabilityError::Internal(format!("read original {}: {e}", path.display()))
            })?;
            Some(data)
        } else {
            None
        };
        let is_create = original.is_none();
        info!(path = %path.display(), is_create, "scaffold.write_file: staged");
        self.stage(path, rel_child, content, original);
        Ok(())
    }

    /// Stage a write that must not replace an existing target — an occupied
    /// path is skipped, exactly as the per-file writer skipped it.
    pub(crate) fn stage_file(
        &mut self,
        workspace_root: &Path,
        work_ref: &str,
        rel_child: &Path,
        content: &str,
    ) {
        let path = workspace_root.join("Works").join(work_ref).join(rel_child);
        if path_is_occupied(&path) {
            info!(path = %path.display(), "scaffold.stage_file: skip (occupied)");
            return;
        }
        self.stage(path, rel_child, content, None);
    }

    /// Record one staged write and, for a real run, its rollback snapshot.
    fn stage(&mut self, path: PathBuf, rel_child: &Path, content: &str, original: Option<Vec<u8>>) {
        // The `replace` flag follows the staging-time classification: a target
        // absent now may not be overwritten if it appears before the flush.
        self.pending.push(StagedWrite {
            rel_child: rel_child.to_path_buf(),
            content: content.to_string(),
            replace: original.is_some(),
        });
        // A recording run lands nothing, so it owns nothing: reporting these
        // paths as created would name files that do not exist. A real run only
        // arms them once the batch reports them landed.
        if !self.recording {
            self.planned.push(match original {
                Some(data) => PlannedUndo::Overwrite(path, data),
                None => PlannedUndo::Create(path),
            });
        }
    }

    /// Commit every staged write as ONE Work batch, so the port resolves the
    /// Work and takes its runtime lock once instead of once per file.
    ///
    /// Only writes the batch reports as landed are armed for rollback, so a
    /// refused batch keeps exactly its landed prefix and a run that fails before
    /// the flush restores nothing: an unattempted path must not be removed, and
    /// an occupied path the port refused must not be restored through — that
    /// write would land outside the Work.
    ///
    /// # Errors
    /// The port's refusal for the first artifact it refuses; the landed prefix
    /// is still armed so [`Drop`] can undo exactly that much.
    pub async fn flush(
        &mut self,
        executor: &dyn WorkspaceExecutor,
        workspace_root: &Path,
        work_ref: &str,
        trusted_holder: Option<&str>,
    ) -> Result<(), CapabilityError> {
        let staged = std::mem::take(&mut self.pending);
        let expected = staged.len();
        let artifacts = staged
            .into_iter()
            .map(|write| (write.rel_child, write.content, write.replace))
            .collect();
        let progress = WorkArtifactBatchProgress::new();
        // Visible to `Drop` while the batch runs: a cancelled future never sees
        // the returned count, only this receipt.
        self.progress = Some(progress.clone());
        self.armed = 0;
        let outcome = commit_work_bytes_batch(
            executor,
            workspace_root,
            work_ref,
            artifacts,
            progress,
            trusted_holder,
        )
        .await;
        match outcome {
            Ok(landed) => {
                self.progress = None;
                // Only the reported prefix changed the tree; arm it for the
                // caller's rollback before rejecting the incomplete batch.
                self.arm_through(landed);
                self.planned.clear();
                if landed != expected && !self.recording {
                    return Err(CapabilityError::Internal(format!(
                        "scaffold batch landed {landed} of {expected} artifacts"
                    )));
                }
                Ok(())
            }
            Err(failure) => {
                // The refusal's own prefix is authoritative over the receipt,
                // and it is armed before the await: a future cancelled while
                // settling must not depend on `Drop` recovering it.
                let floor = failure.landed;
                self.arm_through(floor);
                // Signal cancellation here, on the async thread: a publication
                // worker may be holding the last blocking slot while it waits
                // for this signal, so queueing it behind the pool would wait
                // for the worker it has to release.
                let settlement = self.progress.clone();
                let settled = match &settlement {
                    Some(progress) => {
                        progress.cancel_signal();
                        // One deadline covers the queue delay, the settlement
                        // and this join: a worker that cannot finish must not
                        // hold the refusal past the bound.
                        let deadline =
                            std::time::Instant::now() + crate::PUBLICATION_SETTLEMENT_TIMEOUT;
                        let retained = progress.clone();
                        let settling = progress.clone();
                        let join =
                            tokio::task::spawn_blocking(move || settling.settle_within(deadline));
                        match tokio::time::timeout_at(deadline.into(), join).await {
                            Ok(Ok(observed)) => observed,
                            Ok(Err(_join)) => retained.confirmed().max(floor),
                            Err(_elapsed) => retained.confirmed().max(floor),
                        }
                    }
                    None => floor,
                };
                self.arm_through(settled.max(floor));
                self.progress = None;
                self.planned.clear();
                Err(failure.error)
            }
        }
    }

    /// Arm the planned undos up to `landed`, never arming one twice.
    ///
    /// `flush` and [`Drop`] can both run for one batch, so the count is
    /// relative to what is already armed; entries past it stay planned for
    /// `Drop` to decide.
    fn arm_through(&mut self, landed: usize) {
        let additional = landed.saturating_sub(self.armed).min(self.planned.len());
        if additional == 0 {
            return;
        }
        let undos: Vec<PlannedUndo> = self.planned.drain(..additional).collect();
        self.armed += undos.len();
        self.arm(undos);
    }

    /// Arm rollback for the staged writes the batch reported as landed.
    ///
    /// Only those changed the tree, so only those may be undone. Everything else
    /// — never attempted, or refused at the port boundary — is dropped with its
    /// snapshot, so `Drop` can never write through a refused path.
    fn arm(&mut self, planned: Vec<PlannedUndo>) {
        for undo in planned {
            match undo {
                PlannedUndo::Create(path) => self.created_files.push(path),
                PlannedUndo::Overwrite(path, original) => {
                    self.overwritten_files.push((path, original));
                }
            }
        }
    }
}

impl Drop for ScaffoldBatch {
    fn drop(&mut self) {
        if self.committed || self.recording {
            return;
        }
        // A run cancelled mid-flush never saw the batch result. Cancel the
        // shared receipt first: it waits for any in-flight publication, so every
        // renamed write is observed and exactly the prefix not armed yet is
        // added. The wait is bounded; a worker that cannot settle is left to its
        // own temp cleanup, exactly as before.
        if let Some(progress) = self.progress.take() {
            let observed = progress.cancel_and_observed();
            self.arm_through(observed);
        }
        for tmp in &self.temp_files {
            if let Err(e) = std::fs::remove_file(tmp) {
                tracing::warn!(
                    path = %tmp.display(),
                    error = %e,
                    "scaffold rollback: remove temp file failed"
                );
            }
        }
        for (path, original) in &self.overwritten_files {
            if let Err(e) = std::fs::write(path, original) {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "scaffold rollback: restore original failed"
                );
            }
        }
        for f in &self.created_files {
            if let Err(e) = std::fs::remove_file(f) {
                tracing::warn!(
                    path = %f.display(),
                    error = %e,
                    "scaffold rollback: remove_file failed"
                );
            }
        }
        for d in self.created_dirs.iter().rev() {
            if let Err(e) = std::fs::remove_dir(d) {
                tracing::warn!(
                    path = %d.display(),
                    error = %e,
                    "scaffold rollback: remove_dir failed (likely non-empty — expected)"
                );
            }
        }
        tracing::warn!(
            created_files = self.created_files.len(),
            overwritten_files = self.overwritten_files.len(),
            created_dirs = self.created_dirs.len(),
            temp_files = self.temp_files.len(),
            "scaffold: rolled back filesystem state"
        );
    }
}

/// Commit a scaffold's staged artifact writes for ONE Work as one batch.
///
/// The executor resolves the Work and takes its runtime lock once for the whole
/// batch instead of once per file; an executor without a batch implementation
/// falls back to one commit per artifact.
///
/// Returns how many artifacts landed. A refusal carries the landed prefix so a
/// caller can undo exactly the writes that changed the tree, and `progress`
/// reports the same prefix while the batch is still running, so a cancelled
/// caller reads it without a return value. Each entry's `replace` flag is its
/// staging-time classification: `false` publishes only when the target does not
/// exist yet, so a file that appeared after staging is refused instead of
/// overwritten.
///
/// # Errors
/// Propagates the executor's refusal for the first artifact it refuses;
/// nothing after it is committed.
pub(crate) async fn commit_work_bytes_batch(
    executor: &dyn WorkspaceExecutor,
    workspace_root: &Path,
    work_ref: &str,
    artifacts: Vec<(PathBuf, String, bool)>,
    progress: WorkArtifactBatchProgress,
    trusted_holder: Option<&str>,
) -> Result<usize, WorkArtifactBatchError> {
    executor
        .commit_work_artifact_batch(WorkArtifactBatchInput {
            workspace_root: workspace_root.to_string_lossy().into_owned(),
            work_ref: work_ref.to_string(),
            artifacts: artifacts
                .into_iter()
                .map(|(rel_child, content, replace)| WorkArtifactBatchEntry {
                    rel_child: rel_child.to_string_lossy().into_owned(),
                    content,
                    replace,
                })
                .collect(),
            progress,
            trusted_holder: trusted_holder.map(str::to_string),
        })
        .await
}

/// Recording test executor for the builtin modules' own tests.
#[cfg(any(test, feature = "test-hooks"))]
pub mod test_support {
    use std::path::Path;

    use async_trait::async_trait;
    use nexus_contracts::local::orchestration::{
        WorkArtifactCommitInput, WorkArtifactCommitOutput, WorkspaceCommitInput,
        WorkspaceCommitOutput, WorkspaceOpenInput, WorkspaceOpenOutput,
    };

    use crate::{
        CapabilityError, WorkArtifactBatchError, WorkArtifactBatchInput, WorkspaceExecutor,
    };

    /// Writes each artifact where the core port would put it and records the
    /// commit; `fail_on` simulates the port's missing-work-row refusal.
    #[derive(Default)]
    pub struct RecordingExecutor {
        commits: std::sync::Mutex<Vec<WorkArtifactCommitInput>>,
        fail_on: Option<&'static str>,
        hang: Option<std::sync::Arc<tokio::sync::Notify>>,
        workspace_root: Option<std::path::PathBuf>,
    }

    impl RecordingExecutor {
        /// A recorder with no bound workspace: `commit_work_artifact` still
        /// writes, but a caller that must resolve `Works/` refuses first.
        #[must_use]
        pub fn new() -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self::default())
        }

        /// A recorder bound to `workspace_root` — the root a scaffold run
        /// resolves its `Works/` bookkeeping against.
        pub fn at(workspace_root: impl Into<std::path::PathBuf>) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                workspace_root: Some(workspace_root.into()),
                ..Self::default()
            })
        }

        /// A recorder whose commit of `rel_child` refuses like the port does
        /// for a Work with no `works` row.
        #[must_use]
        pub fn refusing(rel_child: &'static str) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                commits: std::sync::Mutex::new(Vec::new()),
                fail_on: Some(rel_child),
                workspace_root: None,
                ..Self::default()
            })
        }

        /// [`Self::refusing`] over a bound workspace root.
        pub fn refusing_at(
            workspace_root: impl Into<std::path::PathBuf>,
            rel_child: &'static str,
        ) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                commits: std::sync::Mutex::new(Vec::new()),
                fail_on: Some(rel_child),
                workspace_root: Some(workspace_root.into()),
                ..Self::default()
            })
        }

        /// [`Self::at`] whose commits signal [`Self::reached`] and then never
        /// finish — a scaffold suspended mid-write, ready to be cancelled.
        pub fn hanging_at(workspace_root: impl Into<std::path::PathBuf>) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                hang: Some(std::sync::Arc::new(tokio::sync::Notify::new())),
                workspace_root: Some(workspace_root.into()),
                ..Self::default()
            })
        }

        pub const fn reached(&self) -> Option<&std::sync::Arc<tokio::sync::Notify>> {
            self.hang.as_ref()
        }

        pub fn commits(&self) -> Vec<WorkArtifactCommitInput> {
            self.commits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }
    }

    #[async_trait]
    impl WorkspaceExecutor for RecordingExecutor {
        fn workspace_root(&self) -> Result<std::path::PathBuf, CapabilityError> {
            self.workspace_root
                .clone()
                .ok_or(CapabilityError::WorkerUnavailable)
        }

        async fn open(
            &self,
            _input: WorkspaceOpenInput,
        ) -> Result<WorkspaceOpenOutput, CapabilityError> {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit(
            &self,
            _input: WorkspaceCommitInput,
        ) -> Result<WorkspaceCommitOutput, CapabilityError> {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit_work_artifact(
            &self,
            input: WorkArtifactCommitInput,
        ) -> Result<WorkArtifactCommitOutput, CapabilityError> {
            if let Some(reached) = &self.hang {
                reached.notify_one();
                std::future::pending::<()>().await;
            }
            if self.fail_on == Some(input.rel_child.as_str()) {
                return Err(CapabilityError::Forbidden(format!(
                    "work '{}' has no works row in the active workspace",
                    input.work_ref
                )));
            }
            let target = Path::new(&input.workspace_root)
                .join("Works")
                .join(&input.work_ref)
                .join(&input.rel_child);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    CapabilityError::Internal(format!("mkdir {}: {e}", parent.display()))
                })?;
            }
            std::fs::write(&target, &input.content).map_err(|e| {
                CapabilityError::Internal(format!("write {}: {e}", target.display()))
            })?;
            self.commits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(input);
            Ok(WorkArtifactCommitOutput { committed: true })
        }
    }

    /// Lands batch entries under the real no-replace contract and records each
    /// entry's staging-time `replace` flag.
    ///
    /// `late` simulates another writer creating one target between the
    /// scaffold's staging and its flush.
    pub struct BatchProbeExecutor {
        workspace_root: std::path::PathBuf,
        late: Option<(&'static str, &'static str)>,
        observed: std::sync::Mutex<Vec<(String, bool)>>,
    }

    impl BatchProbeExecutor {
        /// A probe bound to `workspace_root` that lands every entry.
        #[must_use]
        pub fn at(workspace_root: impl Into<std::path::PathBuf>) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                workspace_root: workspace_root.into(),
                late: None,
                observed: std::sync::Mutex::new(Vec::new()),
            })
        }

        /// A probe that first creates `rel_child` with `content`, like a writer
        /// that wins the race after the scaffold staged that path.
        #[must_use]
        pub fn late_creating(
            workspace_root: impl Into<std::path::PathBuf>,
            rel_child: &'static str,
            content: &'static str,
        ) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                workspace_root: workspace_root.into(),
                late: Some((rel_child, content)),
                observed: std::sync::Mutex::new(Vec::new()),
            })
        }

        /// Every `(rel_child, replace)` the batch was handed, in batch order.
        #[must_use]
        pub fn observed(&self) -> Vec<(String, bool)> {
            self.observed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }
    }

    #[async_trait]
    impl WorkspaceExecutor for BatchProbeExecutor {
        fn workspace_root(&self) -> Result<std::path::PathBuf, CapabilityError> {
            Ok(self.workspace_root.clone())
        }

        async fn open(
            &self,
            _input: WorkspaceOpenInput,
        ) -> Result<WorkspaceOpenOutput, CapabilityError> {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit(
            &self,
            _input: WorkspaceCommitInput,
        ) -> Result<WorkspaceCommitOutput, CapabilityError> {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit_work_artifact_batch(
            &self,
            batch: WorkArtifactBatchInput,
        ) -> Result<usize, WorkArtifactBatchError> {
            let work_dir = Path::new(&batch.workspace_root)
                .join("Works")
                .join(&batch.work_ref);
            std::fs::create_dir_all(&work_dir).map_err(|e| WorkArtifactBatchError {
                landed: 0,
                error: CapabilityError::Internal(format!("mkdir {}: {e}", work_dir.display())),
            })?;
            if let Some((rel_child, content)) = self.late {
                std::fs::write(work_dir.join(rel_child), content).map_err(|e| {
                    WorkArtifactBatchError {
                        landed: 0,
                        error: CapabilityError::Internal(format!("late write {rel_child}: {e}")),
                    }
                })?;
            }
            let mut landed = 0;
            for artifact in batch.artifacts {
                self.observed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((artifact.rel_child.clone(), artifact.replace));
                let target = work_dir.join(&artifact.rel_child);
                if !artifact.replace && std::fs::symlink_metadata(&target).is_ok() {
                    return Err(WorkArtifactBatchError {
                        landed,
                        error: CapabilityError::Forbidden(format!(
                            "file: '{}' already exists",
                            target.display()
                        )),
                    });
                }
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| WorkArtifactBatchError {
                        landed,
                        error: CapabilityError::Internal(format!(
                            "mkdir {}: {e}",
                            parent.display()
                        )),
                    })?;
                }
                std::fs::write(&target, &artifact.content).map_err(|e| WorkArtifactBatchError {
                    landed,
                    error: CapabilityError::Internal(format!("write {}: {e}", target.display())),
                })?;
                landed += 1;
                batch.progress.record(landed);
            }
            Ok(landed)
        }
    }

    /// One works row, written through the real engine pool.
    pub fn work_record(
        work_id: &str,
        creator_id: &str,
        work_ref: Option<&str>,
        work_profile: Option<&str>,
    ) -> nexus_local_db::works::WorkRecord {
        nexus_local_db::works::WorkRecord {
            work_id: work_id.to_string(),
            creator_id: creator_id.to_string(),
            workspace_slug: "default".to_string(),
            status: "draft".to_string(),
            title: "Claimed Work".to_string(),
            long_term_goal: "Prove the claim".to_string(),
            initial_idea: "A claim".to_string(),
            creative_brief: None,
            intake_status: "pending".to_string(),
            world_id: None,
            story_ref: None,
            inspiration_log: "[]".to_string(),
            primary_preset_id: "novel-writing".to_string(),
            schedule_ids: "[]".to_string(),
            created_at: "2026-06-04T10:00:00Z".to_string(),
            updated_at: "2026-06-04T10:00:00Z".to_string(),
            current_stage: "intake".to_string(),
            stage_status: "pending".to_string(),
            work_profile: work_profile.map(str::to_string),
            work_ref: work_ref.map(str::to_string),
            total_planned_chapters: None,
            current_chapter: 0,
            auto_chain_enabled: true,
            driver_schedule_id: None,
            auto_chain_interrupted: false,
            auto_review_master_on_timeout: false,
            runtime_lock_holder: None,
            runtime_lock_acquired_at: None,
            completion_locked_at: None,
            novel_completion_status: None,
            lineage_from_work_id: None,
        }
    }

    /// An engine pool under `dir` holding one works row for
    /// `work_id`/`creator_id` (`state.db` sits beside any `Works/` tree).
    ///
    /// # Panics
    /// When the engine pool cannot open or the works row cannot be written.
    pub async fn pool_with_work(
        dir: &Path,
        work_id: &str,
        creator_id: &str,
        work_ref: Option<&str>,
        work_profile: Option<&str>,
    ) -> sqlx::SqlitePool {
        let guarded = nexus_local_db::init_engine_pool(&dir.join("state.db"))
            .await
            .expect("engine pool");
        let pool = guarded.clone_pool();
        nexus_local_db::works::create_work(
            &pool,
            &work_record(work_id, creator_id, work_ref, work_profile),
        )
        .await
        .expect("works row");
        pool
    }

    /// The `(work_ref, work_profile)` pair stored for `work_id`.
    ///
    /// # Panics
    /// When the row cannot be read.
    pub async fn stored_identity(
        pool: &sqlx::SqlitePool,
        work_id: &str,
    ) -> (Option<String>, Option<String>) {
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "SELECT work_ref, work_profile FROM works WHERE work_id = ?",
        )
        .bind(work_id)
        .fetch_one(pool)
        .await
        .expect("read works row")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::test_support::{BatchProbeExecutor, RecordingExecutor};
    use super::*;
    use crate::builtins::{EssayProjectScaffold, NovelProjectScaffold};
    use crate::Capability;
    use nexus_local_db::works::WorkRecord;
    use serde_json::json;

    const CREATOR: &str = "ctr_claim";
    const WORK_ID: &str = "wrk_claim";

    fn work_record(work_ref: Option<&str>, work_profile: Option<&str>) -> WorkRecord {
        super::test_support::work_record(WORK_ID, CREATOR, work_ref, work_profile)
    }

    async fn pool_with_work(
        dir: &Path,
        work_ref: Option<&str>,
        work_profile: Option<&str>,
    ) -> SqlitePool {
        super::test_support::pool_with_work(dir, WORK_ID, CREATOR, work_ref, work_profile).await
    }

    async fn stored_identity(pool: &SqlitePool) -> (Option<String>, Option<String>) {
        super::test_support::stored_identity(pool, WORK_ID).await
    }

    /// One pooled connection, no acquire timeout: holding it keeps any
    /// competing statement pending until the test releases it.
    async fn single_connection_pool(dir: &Path, work_ref: Option<&str>) -> SqlitePool {
        let guarded = nexus_local_db::writer_protocol::init_engine_pool(
            &dir.join("state.db"),
            nexus_local_db::BOOTSTRAP_CREATOR_ID,
            nexus_local_db::GuardedPoolOptions {
                max_connections: 1,
                acquire_timeout: None,
            },
        )
        .await
        .expect("engine pool");
        let pool = guarded.clone_pool();
        nexus_local_db::works::create_work(&pool, &work_record(work_ref, None))
            .await
            .expect("works row");
        pool
    }

    #[tokio::test]
    async fn a_refused_first_commit_restores_the_prior_ref_and_profile() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pool = pool_with_work(tmp.path(), Some("prior-ref"), Some("novel")).await;
        let works_root = tmp.path().join("Works");
        let executor = RecordingExecutor::refusing_at(tmp.path(), "README.md");
        let cap = EssayProjectScaffold::new_with_root(pool.clone(), works_root.clone())
            .with_workspace_executor(Some(executor));

        let err = cap
            .run(json!({
                "creator_id": CREATOR,
                "work_id": WORK_ID,
                "work_ref": "new-ref",
                "title": "Claimed Essay",
            }))
            .await
            .expect_err("the first port commit refuses");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the port refusal to propagate, got: {err}"
        );

        assert_eq!(
            stored_identity(&pool).await,
            (Some("prior-ref".to_string()), Some("novel".to_string())),
            "a failed scaffold must restore the claimed ref and leave the profile alone"
        );
        assert!(
            !works_root.join("new-ref").exists(),
            "the rolled-back tree must not survive"
        );
    }

    #[tokio::test]
    async fn a_late_novel_transaction_failure_restores_the_prior_ref() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pool = pool_with_work(tmp.path(), Some("prior-ref"), None).await;
        let works_root = tmp.path().join("Works");
        let executor = RecordingExecutor::at(tmp.path());
        let cap = NovelProjectScaffold::new_with_root(pool.clone(), works_root.clone())
            .with_workspace_executor(Some(executor));

        cap.run(json!({
            "creator_id": CREATOR,
            "work_id": WORK_ID,
            "work_ref": "novel-ref",
            "title": "Claimed Novel",
            "create_world": true,
            "world_title": "Claim World",
            "total_planned_chapters": 2,
        }))
        .await
        .expect_err("create_world_tx fails on the missing creator row");

        assert_eq!(
            stored_identity(&pool).await.0,
            Some("prior-ref".to_string()),
            "the late transaction failure must restore the claimed ref"
        );
        assert!(
            !works_root.join("novel-ref").join("README.md").exists(),
            "the filesystem rollback still removes the files this run wrote"
        );
    }

    #[tokio::test]
    async fn a_partial_reinit_excluding_work_ref_keeps_the_stored_ref() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pool = pool_with_work(tmp.path(), Some("keep-ref"), Some("novel")).await;
        nexus_local_db::creators::ensure_creator_row(&pool, CREATOR, "Claimed Work")
            .await
            .expect("creator row");
        let works_root = tmp.path().join("Works");
        let executor = RecordingExecutor::at(tmp.path());
        let cap = NovelProjectScaffold::new_with_root(pool.clone(), works_root)
            .with_workspace_executor(Some(executor));

        cap.run(json!({
            "creator_id": CREATOR,
            "work_id": WORK_ID,
            "work_ref": "other-ref",
            "title": "Renamed",
            "create_world": true,
            "world_title": "Claim World",
            "total_planned_chapters": 1,
            "fields_changed": ["title"],
        }))
        .await
        .expect("a partial re-init excluding work_ref succeeds");

        assert_eq!(
            stored_identity(&pool).await.0,
            Some("keep-ref".to_string()),
            "a selection without work_ref must not overwrite the stored ref"
        );
    }

    #[tokio::test]
    async fn a_custom_works_root_reads_and_commits_the_same_tree() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pool = pool_with_work(tmp.path(), Some("custom-ref"), Some("essay")).await;
        let elsewhere = tmp.path().join("elsewhere");
        let works_root = elsewhere.join("Works");
        let executor = RecordingExecutor::at(elsewhere.clone());
        let probe = std::sync::Arc::clone(&executor);
        let cap = EssayProjectScaffold::new_with_root(pool.clone(), works_root.clone())
            .with_workspace_executor(Some(executor));

        cap.run(json!({
            "creator_id": CREATOR,
            "work_id": WORK_ID,
            "work_ref": "custom-ref",
            "title": "Custom Root Essay",
        }))
        .await
        .expect("a custom Works root is a supported override");

        let commit = probe.commits().into_iter().next().expect("one commit");
        assert_eq!(
            Path::new(&commit.workspace_root).join("Works"),
            works_root,
            "the port target must be the same tree the scaffold read"
        );
        assert!(works_root.join("custom-ref").join("README.md").is_file());
        assert!(
            !tmp.path().join("Works").exists(),
            "no default Works tree may appear beside the custom root"
        );
    }

    #[tokio::test]
    async fn a_works_root_not_named_works_is_refused_before_mutation() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pool = pool_with_work(tmp.path(), Some("keep-ref"), Some("essay")).await;
        let works_root = tmp.path().join("Custom");
        let executor = RecordingExecutor::at(tmp.path().to_path_buf());
        let probe = std::sync::Arc::clone(&executor);
        let cap = EssayProjectScaffold::new_with_root(pool.clone(), works_root.clone())
            .with_workspace_executor(Some(executor));

        let err = cap
            .run(json!({
                "creator_id": CREATOR,
                "work_id": WORK_ID,
                "work_ref": "other-ref",
                "title": "Split Root Essay",
            }))
            .await
            .expect_err("a root that is not a Works directory must be refused");
        assert!(
            matches!(err, CapabilityError::InputInvalid(_)),
            "expected the works_root refusal, got: {err}"
        );
        assert!(!works_root.exists(), "no directory may be created");
        assert!(probe.commits().is_empty(), "no byte may be committed");
        assert_eq!(
            stored_identity(&pool).await,
            (Some("keep-ref".to_string()), Some("essay".to_string())),
            "the refusal lands before the claim, so metadata is untouched"
        );
    }

    #[tokio::test]
    async fn a_cancelled_scaffold_restores_the_claimed_ref() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pool = pool_with_work(tmp.path(), Some("prior-ref"), Some("essay")).await;
        let works_root = tmp.path().join("Works");
        let executor = RecordingExecutor::hanging_at(tmp.path().to_path_buf());
        let reached = executor
            .reached()
            .expect("hanging executor carries a signal")
            .clone();
        let cap = EssayProjectScaffold::new_with_root(pool.clone(), works_root.clone())
            .with_workspace_executor(Some(executor));

        let run = tokio::spawn(async move {
            cap.run(json!({
                "creator_id": CREATOR,
                "work_id": WORK_ID,
                "work_ref": "cancelled-ref",
                "title": "Cancelled Essay",
            }))
            .await
        });
        reached.notified().await;
        run.abort();
        assert!(run.await.is_err(), "the scaffold run was cancelled");

        let mut restored = false;
        for _ in 0..200 {
            if stored_identity(&pool).await.0.as_deref() == Some("prior-ref") {
                restored = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            restored,
            "cancellation must restore the prior work_ref, not keep the claim"
        );
        assert!(
            !works_root.join("cancelled-ref").exists(),
            "the cancelled scaffold also rolls back the tree it created"
        );
    }

    #[tokio::test]
    async fn a_cancelled_restore_still_restores_the_prior_ref() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pool = single_connection_pool(tmp.path(), Some("prior-ref")).await;
        let mut claim = claim_work_ref(Some(&pool), CREATOR, WORK_ID, Some("claimed-ref"))
            .await
            .expect("claim the ref");
        assert_eq!(
            stored_identity(&pool).await.0.as_deref(),
            Some("claimed-ref")
        );

        let held = pool.acquire().await.expect("occupy the only connection");
        let started = std::sync::Arc::new(tokio::sync::Notify::new());
        let signal = std::sync::Arc::clone(&started);
        let restore = tokio::spawn(async move {
            signal.notify_one();
            claim.restore().await
        });
        started.notified().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        restore.abort();
        assert!(restore.await.is_err(), "the restore was cancelled");
        drop(held);

        let mut restored = false;
        for _ in 0..200 {
            if stored_identity(&pool).await.0.as_deref() == Some("prior-ref") {
                restored = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            restored,
            "cancelling a pending restore must still revert through the guard"
        );
    }

    /// An alternate `Works` tree is refused by the resolver, before the claim
    /// or any directory/byte mutation.
    async fn refuses_works_root(workspace: &Path, works_root: PathBuf) {
        let dir = tempfile::tempdir().expect("tmpdir");
        let pool = pool_with_work(dir.path(), Some("keep-ref"), Some("essay")).await;
        let executor = RecordingExecutor::at(workspace.to_path_buf());
        let probe = std::sync::Arc::clone(&executor);
        let cap = EssayProjectScaffold::new_with_root(pool.clone(), works_root.clone())
            .with_workspace_executor(Some(executor));

        let err = cap
            .run(json!({
                "creator_id": CREATOR,
                "work_id": WORK_ID,
                "work_ref": "other-ref",
                "title": "Foreign Root Essay",
            }))
            .await
            .expect_err("an unconfined works_root must be refused");
        assert!(
            matches!(err, CapabilityError::InputInvalid(_)),
            "expected the works_root refusal, got: {err}"
        );
        assert!(!works_root.exists(), "no directory may be created");
        assert!(
            !workspace.join("Works").exists(),
            "the executor's own tree must stay untouched"
        );
        assert!(probe.commits().is_empty(), "no byte may be committed");
        assert_eq!(
            stored_identity(&pool).await,
            (Some("keep-ref".to_string()), Some("essay".to_string())),
            "the refusal lands before the claim, so metadata is untouched"
        );
    }

    #[tokio::test]
    async fn external_and_nested_works_roots_are_refused_before_mutation() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let workspace = tmp.path().join("ws");
        std::fs::create_dir_all(&workspace).expect("workspace dir");

        refuses_works_root(&workspace, tmp.path().join("other").join("Works")).await;
        refuses_works_root(&workspace, workspace.join("nested").join("Works")).await;
    }

    #[tokio::test]
    async fn commit_work_bytes_batch_falls_back_to_one_commit_per_artifact() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let workspace = tmp.path().join("ws");
        std::fs::create_dir_all(&workspace).expect("workspace dir");
        let executor = RecordingExecutor::at(workspace.clone());

        commit_work_bytes_batch(
            executor.as_ref(),
            &workspace,
            "demo",
            vec![
                (PathBuf::from("Stories/ch1.md"), "# One\n".to_string(), true),
                (PathBuf::from("README.md"), "# Demo\n".to_string(), true),
            ],
            WorkArtifactBatchProgress::new(),
            None,
        )
        .await
        .expect("the default batch falls back to per-file commits");

        let commits = executor.commits();
        let rel_children: Vec<&str> = commits
            .iter()
            .map(|commit| commit.rel_child.as_str())
            .collect();
        assert_eq!(
            rel_children,
            ["Stories/ch1.md", "README.md"],
            "one commit per artifact, in batch order"
        );
        let expected_root = workspace.to_string_lossy().into_owned();
        assert!(
            commits
                .iter()
                .all(|commit| commit.workspace_root == expected_root && commit.work_ref == "demo"),
            "every fallback commit addresses the batch's root and Work"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("Works/demo/Stories/ch1.md")).expect("read"),
            "# One\n"
        );
    }

    #[tokio::test]
    async fn a_default_batch_counts_a_single_write_that_failed_after_publication() {
        /// A custom executor that leaves the default batch in place and reports
        /// its second artifact as refused after publication.
        struct LandedFailure;

        #[async_trait::async_trait]
        impl WorkspaceExecutor for LandedFailure {
            async fn open(
                &self,
                _input: nexus_contracts::local::orchestration::WorkspaceOpenInput,
            ) -> Result<nexus_contracts::local::orchestration::WorkspaceOpenOutput, CapabilityError>
            {
                Err(CapabilityError::WorkerUnavailable)
            }

            async fn commit(
                &self,
                _input: nexus_contracts::local::orchestration::WorkspaceCommitInput,
            ) -> Result<nexus_contracts::local::orchestration::WorkspaceCommitOutput, CapabilityError>
            {
                Err(CapabilityError::WorkerUnavailable)
            }

            async fn commit_work_artifact_reported(
                &self,
                input: nexus_contracts::local::orchestration::WorkArtifactCommitInput,
            ) -> Result<
                nexus_contracts::local::orchestration::WorkArtifactCommitOutput,
                crate::WorkArtifactWriteError,
            > {
                if input.rel_child == "AGENTS.md" {
                    return Err(crate::WorkArtifactWriteError {
                        landed: true,
                        error: CapabilityError::Internal(
                            "durability failed after publication".into(),
                        ),
                    });
                }
                Ok(
                    nexus_contracts::local::orchestration::WorkArtifactCommitOutput {
                        committed: true,
                    },
                )
            }
        }

        let executor = LandedFailure;
        let progress = WorkArtifactBatchProgress::new();
        let error = commit_work_bytes_batch(
            &executor,
            Path::new("/unused"),
            "demo",
            vec![
                (PathBuf::from("README.md"), "# One\n".to_string(), true),
                (PathBuf::from("AGENTS.md"), "# Two\n".to_string(), true),
            ],
            progress.clone(),
            None,
        )
        .await
        .expect_err("the reported failure stops the default batch");

        assert_eq!(
            error.landed, 2,
            "the failed write already published, so it is counted as landed"
        );
        assert_eq!(
            progress.observed(),
            2,
            "the receipt advanced for the published failure"
        );
    }

    #[tokio::test]
    async fn commit_work_bytes_batch_with_no_artifacts_commits_nothing() {
        let executor = RecordingExecutor::new();

        commit_work_bytes_batch(
            executor.as_ref(),
            Path::new("/unused"),
            "demo",
            Vec::new(),
            WorkArtifactBatchProgress::new(),
            None,
        )
        .await
        .expect("an empty batch is a no-op");

        assert!(executor.commits().is_empty(), "no commit is attempted");
    }

    /// A path classified `Create` at staging is published no-replace: a file
    /// another writer creates before the flush is refused, keeps its bytes, and
    /// is never armed for rollback deletion.
    #[tokio::test]
    async fn a_create_refuses_and_preserves_a_late_created_target() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let workspace = tmp.path();
        let executor =
            BatchProbeExecutor::late_creating(workspace, "README.md", "# another writer\n");
        let target = workspace.join("Works/demo/README.md");

        let mut batch = ScaffoldBatch::new(false);
        batch
            .write_file(workspace, "demo", Path::new("README.md"), "# scaffold\n")
            .expect("stage the create");
        assert!(batch.created_files.is_empty(), "staging arms nothing");

        let err = batch
            .flush(executor.as_ref(), workspace, "demo", None)
            .await
            .expect_err("the late-created target is refused");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the target-exists refusal, got: {err}"
        );
        assert_eq!(
            executor.observed(),
            vec![("README.md".to_string(), false)],
            "a create is staged no-replace"
        );
        assert!(
            batch.created_files.is_empty(),
            "a refused write is not armed"
        );

        drop(batch);
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "# another writer\n",
            "the late writer's bytes survive the refusal and the rollback"
        );
    }

    /// An `Overwrite` entry keeps `replace = true`, and its snapshot is
    /// restored by rollback.
    #[tokio::test]
    async fn an_overwrite_still_replaces_and_restores() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let workspace = tmp.path();
        let target = workspace.join("Works/demo/README.md");
        std::fs::create_dir_all(target.parent().expect("parent")).expect("work dir");
        std::fs::write(&target, "# user\n").expect("user file");
        let executor = BatchProbeExecutor::at(workspace);

        let mut batch = ScaffoldBatch::new(false);
        batch
            .write_file(workspace, "demo", Path::new("README.md"), "# scaffold\n")
            .expect("stage the overwrite");
        batch
            .flush(executor.as_ref(), workspace, "demo", None)
            .await
            .expect("the overwrite lands");

        assert_eq!(
            executor.observed(),
            vec![("README.md".to_string(), true)],
            "an overwrite keeps replacing, under the single-writer model"
        );
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "# scaffold\n"
        );

        drop(batch);
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "# user\n",
            "rollback restores the snapshot"
        );
    }

    /// A custom executor whose batch lands only the first artifact and reports
    /// exactly that one, leaving the rest unattempted.
    struct ShortOkBatch {
        workspace_root: PathBuf,
    }

    #[async_trait::async_trait]
    impl WorkspaceExecutor for ShortOkBatch {
        fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
            Ok(self.workspace_root.clone())
        }

        async fn open(
            &self,
            _input: nexus_contracts::local::orchestration::WorkspaceOpenInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkspaceOpenOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit(
            &self,
            _input: nexus_contracts::local::orchestration::WorkspaceCommitInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkspaceCommitOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit_work_artifact_batch(
            &self,
            batch: WorkArtifactBatchInput,
        ) -> Result<usize, WorkArtifactBatchError> {
            let first = batch.artifacts.first().expect("one staged artifact");
            let target = Path::new(&batch.workspace_root)
                .join("Works")
                .join(&batch.work_ref)
                .join(&first.rel_child);
            std::fs::create_dir_all(target.parent().expect("parent")).expect("work dir");
            std::fs::write(&target, &first.content).expect("land the first artifact");
            batch.progress.record(1);
            Ok(1)
        }
    }

    /// A batch that reports fewer landings than it was handed fails the
    /// scaffold flush and arms only the reported prefix for rollback.
    #[tokio::test]
    async fn a_short_ok_batch_fails_and_arms_only_the_reported_prefix() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let workspace = tmp.path();
        let executor = ShortOkBatch {
            workspace_root: workspace.to_path_buf(),
        };
        let mut batch = ScaffoldBatch::new(false);
        batch
            .write_file(workspace, "demo", Path::new("README.md"), "# scaffold\n")
            .expect("stage the first artifact");
        batch
            .write_file(workspace, "demo", Path::new("AGENTS.md"), "# agents\n")
            .expect("stage the second artifact");

        let error = batch
            .flush(&executor, workspace, "demo", None)
            .await
            .expect_err("a short ok must not publish an incomplete scaffold");
        match &error {
            CapabilityError::Internal(message)
                if message == "scaffold batch landed 1 of 2 artifacts" => {}
            other => panic!("the incomplete count is surfaced, got: {other}"),
        }
        assert_eq!(
            batch.created_files,
            vec![workspace.join("Works/demo/README.md")],
            "only the reported prefix is armed"
        );

        // Another writer takes the unattempted path before rollback runs.
        let unattempted = workspace.join("Works/demo/AGENTS.md");
        std::fs::write(&unattempted, "# another writer\n").expect("late writer");

        drop(batch);
        assert!(
            !workspace.join("Works/demo/README.md").exists(),
            "the reported prefix is still rolled back"
        );
        assert_eq!(
            std::fs::read_to_string(&unattempted).expect("read target"),
            "# another writer\n",
            "an unattempted entry is never armed for deletion"
        );
    }

    /// Recording batches intentionally report zero landed artifacts; a dry run
    /// must still succeed and must not arm rollback.
    #[tokio::test]
    async fn a_recording_short_ok_batch_remains_a_success() {
        struct ZeroLanded;
        #[async_trait::async_trait]
        impl WorkspaceExecutor for ZeroLanded {
            fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
                Ok(PathBuf::new())
            }
            async fn open(
                &self,
                _input: nexus_contracts::local::orchestration::WorkspaceOpenInput,
            ) -> Result<nexus_contracts::local::orchestration::WorkspaceOpenOutput, CapabilityError>
            {
                Err(CapabilityError::WorkerUnavailable)
            }
            async fn commit(
                &self,
                _input: nexus_contracts::local::orchestration::WorkspaceCommitInput,
            ) -> Result<nexus_contracts::local::orchestration::WorkspaceCommitOutput, CapabilityError>
            {
                Err(CapabilityError::WorkerUnavailable)
            }
            async fn commit_work_artifact_batch(
                &self,
                _batch: WorkArtifactBatchInput,
            ) -> Result<usize, WorkArtifactBatchError> {
                Ok(0)
            }
        }

        let tmp = tempfile::tempdir().expect("tmpdir");
        let workspace = tmp.path();
        let mut batch = ScaffoldBatch::new(true);
        batch
            .write_file(workspace, "demo", Path::new("README.md"), "# scaffold\n")
            .expect("stage");

        batch
            .flush(&ZeroLanded, workspace, "demo", None)
            .await
            .expect("recording batches land zero by contract");
        assert_eq!(batch.created_files, [] as [std::path::PathBuf; 0]);
    }

    /// A custom executor that lands every artifact, reports the whole batch as
    /// landed, records only one on the receipt, and leaves a registered worker
    /// in flight so the settlement has to wait.
    struct RefusalBeyondReceipt {
        workspace_root: PathBuf,
        release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    #[async_trait::async_trait]
    impl WorkspaceExecutor for RefusalBeyondReceipt {
        fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
            Ok(self.workspace_root.clone())
        }

        async fn open(
            &self,
            _input: nexus_contracts::local::orchestration::WorkspaceOpenInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkspaceOpenOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit(
            &self,
            _input: nexus_contracts::local::orchestration::WorkspaceCommitInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkspaceCommitOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit_work_artifact_batch(
            &self,
            batch: WorkArtifactBatchInput,
        ) -> Result<usize, WorkArtifactBatchError> {
            let root = Path::new(&batch.workspace_root)
                .join("Works")
                .join(&batch.work_ref);
            std::fs::create_dir_all(&root).expect("work dir");
            for artifact in &batch.artifacts {
                std::fs::write(root.join(&artifact.rel_child), &artifact.content)
                    .expect("land every artifact");
            }
            // The receipt records one landing; the refusal reports both.
            batch.progress.record(1);
            let registration = batch.progress.register_publication();
            let release = self
                .release
                .lock()
                .expect("release receiver")
                .take()
                .expect("one release receiver");
            std::thread::spawn(move || {
                let _registration = registration;
                let _ = release.recv_timeout(std::time::Duration::from_secs(10));
            });
            Err(WorkArtifactBatchError {
                landed: 2,
                error: CapabilityError::Forbidden("refused after two landings".into()),
            })
        }
    }

    /// A flush cancelled during settlement must still roll back the refusal's
    /// own landed prefix, not only what the receipt recorded.
    #[tokio::test]
    async fn a_cancelled_settlement_still_rolls_back_the_refusal_prefix() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let workspace = tmp.path();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let executor = RefusalBeyondReceipt {
            workspace_root: workspace.to_path_buf(),
            release: std::sync::Mutex::new(Some(release_rx)),
        };
        let mut batch = ScaffoldBatch::new(false);
        batch
            .write_file(workspace, "demo", Path::new("README.md"), "# scaffold\n")
            .expect("stage the first artifact");
        batch
            .write_file(workspace, "demo", Path::new("AGENTS.md"), "# agents\n")
            .expect("stage the second artifact");

        let aborted = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            batch.flush(&executor, workspace, "demo", None),
        )
        .await;
        assert!(
            aborted.is_err(),
            "the settlement waits on the registered worker"
        );
        assert!(workspace.join("Works/demo/README.md").is_file());
        assert!(workspace.join("Works/demo/AGENTS.md").is_file());

        drop(batch);
        assert!(
            !workspace.join("Works/demo/README.md").exists(),
            "the first landing is rolled back"
        );
        assert!(
            !workspace.join("Works/demo/AGENTS.md").exists(),
            "the refusal's own prefix is rolled back even though the receipt recorded one"
        );
        release_tx.send(()).expect("release the registered worker");
    }

    /// One publication worker waits for the receipt's cancellation while it
    /// occupies the whole blocking pool.
    struct BlockingPoolWaiter;

    #[async_trait::async_trait]
    impl WorkspaceExecutor for BlockingPoolWaiter {
        async fn open(
            &self,
            _input: nexus_contracts::local::orchestration::WorkspaceOpenInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkspaceOpenOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit(
            &self,
            _input: nexus_contracts::local::orchestration::WorkspaceCommitInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkspaceCommitOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit_work_artifact_batch(
            &self,
            batch: WorkArtifactBatchInput,
        ) -> Result<usize, WorkArtifactBatchError> {
            let progress = batch.progress.clone();
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            tokio::task::spawn_blocking(move || {
                let _registration = progress.register_publication();
                let _ = started_tx.send(());
                // Holds the only blocking slot until the receipt is cancelled.
                let _ = progress.wait_until_cancelled(std::time::Duration::from_secs(2));
            });
            started_rx.await.expect("the pool worker registered");
            Err(WorkArtifactBatchError {
                landed: 0,
                error: CapabilityError::Forbidden("refused with the pool held".into()),
            })
        }
    }

    /// The cancellation signal must not queue behind the blocking work it has
    /// to release: with the single blocking slot held by a worker waiting for
    /// that signal, the refusal still returns inside the settlement budget.
    #[test]
    fn a_cancellation_signal_reaches_a_worker_holding_the_blocking_pool() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .expect("test runtime");

        runtime.block_on(async {
            let tmp = tempfile::tempdir().expect("tmpdir");
            let workspace = tmp.path();
            let executor = BlockingPoolWaiter;
            let mut batch = ScaffoldBatch::new(false);
            batch
                .write_file(workspace, "demo", Path::new("README.md"), "# scaffold\n")
                .expect("stage the artifact");

            let refusal = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                batch.flush(&executor, workspace, "demo", None),
            )
            .await
            .expect("the signal reaches the pool worker without a settlement slot")
            .expect_err("the batch refuses");
            assert!(
                matches!(refusal, CapabilityError::Forbidden(_)),
                "expected the injected refusal, got: {refusal}"
            );
            assert!(
                !workspace.join("Works/demo/README.md").exists(),
                "the refusal landed nothing"
            );
            drop(batch);
        });
    }

    /// A publication worker that receives the cancellation signal and then
    /// keeps the only blocking slot past the settlement deadline.
    struct CancelThenHoldSlot;

    #[async_trait::async_trait]
    impl WorkspaceExecutor for CancelThenHoldSlot {
        async fn open(
            &self,
            _input: nexus_contracts::local::orchestration::WorkspaceOpenInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkspaceOpenOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit(
            &self,
            _input: nexus_contracts::local::orchestration::WorkspaceCommitInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkspaceCommitOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit_work_artifact_batch(
            &self,
            batch: WorkArtifactBatchInput,
        ) -> Result<usize, WorkArtifactBatchError> {
            let first = batch.artifacts.first().expect("one staged artifact");
            let target = Path::new(&batch.workspace_root)
                .join("Works")
                .join(&batch.work_ref)
                .join(&first.rel_child);
            std::fs::create_dir_all(target.parent().expect("parent")).expect("work dir");
            std::fs::write(&target, &first.content).expect("land the first artifact");

            let progress = batch.progress.clone();
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            tokio::task::spawn_blocking(move || {
                let _registration = progress.register_publication();
                let _ = started_tx.send(());
                let _ = progress.wait_until_cancelled(std::time::Duration::from_secs(2));
                // Cancelled, yet deliberately holds the slot past the deadline.
                std::thread::sleep(std::time::Duration::from_secs(5));
            });
            started_rx.await.expect("the pool worker registered");
            Err(WorkArtifactBatchError {
                landed: 1,
                error: CapabilityError::Forbidden("refused while the pool stays held".into()),
            })
        }
    }

    /// A settlement job that cannot run before the deadline must not hold the
    /// refusal: the join is bounded, and the prefix is already armed.
    #[test]
    fn a_join_that_outlives_the_settlement_deadline_keeps_the_armed_prefix() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .expect("test runtime");

        runtime.block_on(async {
            let tmp = tempfile::tempdir().expect("tmpdir");
            let workspace = tmp.path();
            let executor = CancelThenHoldSlot;
            let mut batch = ScaffoldBatch::new(false);
            batch
                .write_file(workspace, "demo", Path::new("README.md"), "# scaffold\n")
                .expect("stage the first artifact");
            batch
                .write_file(workspace, "demo", Path::new("AGENTS.md"), "# agents\n")
                .expect("stage the second artifact");
            let target = workspace.join("Works/demo/README.md");

            let refusal = tokio::time::timeout(
                crate::PUBLICATION_SETTLEMENT_TIMEOUT + std::time::Duration::from_secs(1),
                batch.flush(&executor, workspace, "demo", None),
            )
            .await
            .expect("the refusal returns inside the settlement bound")
            .expect_err("the batch refuses");
            assert!(
                matches!(refusal, CapabilityError::Forbidden(_)),
                "expected the injected refusal, got: {refusal}"
            );
            assert_eq!(
                batch.created_files,
                vec![target.clone()],
                "the refusal's prefix is armed and stays armed"
            );
            assert!(target.is_file(), "rollback has not run yet");

            drop(batch);
            assert!(!target.exists(), "rollback removes the armed prefix");
        });
    }

    #[tokio::test]
    async fn restore_does_not_clobber_a_concurrent_writers_ref() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pool = pool_with_work(tmp.path(), Some("prior-ref"), None).await;
        let mut claim = claim_work_ref(Some(&pool), CREATOR, WORK_ID, Some("claimed-ref"))
            .await
            .expect("claim the ref");
        assert_eq!(
            stored_identity(&pool).await.0.as_deref(),
            Some("claimed-ref")
        );

        sqlx::query("UPDATE works SET work_ref = ? WHERE work_id = ?")
            .bind("concurrent-ref")
            .bind(WORK_ID)
            .execute(&pool)
            .await
            .expect("concurrent write");

        claim
            .restore()
            .await
            .expect("a guarded restore reports no failure");
        assert_eq!(
            stored_identity(&pool).await.0.as_deref(),
            Some("concurrent-ref"),
            "restore must only match the ref this run claimed"
        );
    }

    #[tokio::test]
    async fn a_schedule_capability_input_propagates_its_recorded_holder() {
        struct HolderProbe {
            observed: std::sync::Mutex<Vec<Option<String>>>,
        }

        #[async_trait::async_trait]
        impl WorkspaceExecutor for HolderProbe {
            async fn open(
                &self,
                _input: nexus_contracts::local::orchestration::WorkspaceOpenInput,
            ) -> Result<nexus_contracts::local::orchestration::WorkspaceOpenOutput, CapabilityError>
            {
                Err(CapabilityError::WorkerUnavailable)
            }

            async fn commit(
                &self,
                _input: nexus_contracts::local::orchestration::WorkspaceCommitInput,
            ) -> Result<nexus_contracts::local::orchestration::WorkspaceCommitOutput, CapabilityError>
            {
                Err(CapabilityError::WorkerUnavailable)
            }

            async fn trusted_schedule_holder(
                &self,
                creator_id: &str,
                session_id: &str,
            ) -> Option<String> {
                (creator_id == "ctr_run" && session_id == "novel-project-init:sess")
                    .then(|| "daemon:schedule:SCH_CAP".to_string())
            }

            async fn commit_work_artifact_batch(
                &self,
                batch: WorkArtifactBatchInput,
            ) -> Result<usize, WorkArtifactBatchError> {
                self.observed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(batch.trusted_holder);
                Ok(batch.artifacts.len())
            }
        }

        let executor = HolderProbe {
            observed: std::sync::Mutex::new(Vec::new()),
        };
        let input = json!({
            "_creator_id": "ctr_run",
            "_session_id": "novel-project-init:sess",
        });
        let holder =
            resolve_schedule_holder(TrustedRunIdentity::from_input(&input), &executor).await;
        assert_eq!(holder.as_deref(), Some("daemon:schedule:SCH_CAP"));

        let workspace = Path::new("/unused");
        let mut batch = ScaffoldBatch::new(false);
        batch
            .write_file(workspace, "demo", Path::new("README.md"), "# scaffold\n")
            .expect("stage the artifact");
        batch
            .flush(&executor, workspace, "demo", holder.as_deref())
            .await
            .expect("the schedule run flushes under its resolved holder");
        assert_eq!(
            executor
                .observed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            vec![Some("daemon:schedule:SCH_CAP".to_string())],
            "the resolved holder reaches the batch input"
        );

        let unrelated = json!({
            "_creator_id": "ctr_run",
            "_session_id": "novel-project-init:other",
        });
        assert_eq!(
            resolve_schedule_holder(TrustedRunIdentity::from_input(&unrelated), &executor).await,
            None,
            "an unrelated session resolves no trusted holder"
        );
        assert_eq!(
            resolve_schedule_holder(TrustedRunIdentity::from_input(&json!({})), &executor).await,
            None,
            "an input without context-injected identity resolves no trusted holder"
        );
    }
}
