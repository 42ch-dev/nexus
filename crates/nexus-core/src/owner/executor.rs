//! `WorkspaceExecutor` over the core-owned workspace commit authority
//! (v1.190 P3-T2; moved from the daemon's `workspace::executor`).
//!
//! Binds the orchestration `WorkspaceExecutor` capability surface to the SAME
//! shared [`nexus_execution::session::WorkspaceSessionManager`] the durable commit path
//! writes through, so a preset's `workspace.commit` observes real durable
//! workspace state.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use nexus_capability::{
    CapabilityError, WorkArtifactBatchError, WorkArtifactBatchInput, WorkArtifactBatchProgress,
    WorkArtifactWriteError, WorkspaceExecutor,
};
use nexus_contracts::local::orchestration::{
    WorkArtifactCommitInput, WorkArtifactCommitOutput, WorkspaceCommitInput, WorkspaceCommitOutput,
    WorkspaceOpenInput, WorkspaceOpenOutput, WorkspaceOpenSnapshot,
};
use nexus_home_layout;

use super::work_artifact::{
    check_works_boundary, BatchCommitError, FsWorkArtifactPort, OverwritePolicy, RecordedMutation,
    RecordingWorkArtifactPort, WorkArtifactPort, WorkArtifactWrite, WriteRefusal,
};
use crate::error::CoreError as NexusApiError;
use crate::error::CoreResult;
use crate::service::CoreService;
use nexus_execution::session::{SessionError, SessionId, WorkspaceSessionManager};

/// Production workspace executor bound to one canonical workspace root.
pub struct WorkspaceCommitExecutor {
    session_manager: Arc<WorkspaceSessionManager>,
    canonical_workspace_root: String,
    /// What [`WorkspaceExecutor::commit_work_artifact`] commits through.
    work_artifact: WorkArtifactBinding,
}

/// The Work artifact port one executor commits through.
enum WorkArtifactBinding {
    /// No production home attached: the commit refuses. Tests build this.
    Unbound,
    /// Production filesystem port; the home resolves the active
    /// creator/workspace the port addresses.
    Filesystem(PathBuf),
    /// Simulate: record the intended writes and touch nothing.
    Recording(Arc<RecordingWorkArtifactPort>),
    /// Test-only filesystem-shaped port: returns its own refusal, so the
    /// executor's error mapping runs on the real seam without a real
    /// filesystem failure.
    #[cfg(test)]
    TestFilesystem(Arc<TestFilesystemPort>),
}

/// Test-only filesystem-shaped port: returns the port's structured
/// `not_supported` refusal without needing a filesystem that cannot hard-link.
#[cfg(test)]
pub(crate) struct TestFilesystemPort;

/// The refusal `FsWorkArtifactPort` reports for a no-replace publication the
/// filesystem cannot hard-link.
#[cfg(test)]
fn not_supported_refusal() -> NexusApiError {
    NexusApiError::Coded {
        code: "not_supported".to_string(),
        message: "FILE_NO_REPLACE_UNSUPPORTED: cannot publish /ws/Works/demo/README.md \
                  without replacing it: the filesystem refused the hard link \
                  (Operation not supported). A no-replace Work write requires a \
                  filesystem that supports hard links."
            .to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unused_async_trait_impl)]
impl WorkArtifactPort for TestFilesystemPort {
    async fn commit(&self, _write: WorkArtifactWrite<'_>) -> Result<(), NexusApiError> {
        Err(not_supported_refusal())
    }

    async fn commit_batch(
        &self,
        _workspace_root: &Path,
        _work_ref: &str,
        _artifacts: Vec<(PathBuf, String, OverwritePolicy)>,
        _progress: &WorkArtifactBatchProgress,
        _trusted_holder: Option<&str>,
    ) -> Result<usize, BatchCommitError> {
        Err(BatchCommitError {
            landed: 1,
            error: not_supported_refusal(),
        })
    }

    async fn reconcile(
        &self,
        _request: crate::owner::work_artifact::WorkReconcile<'_>,
        _recheck: &(dyn Fn() -> Result<(), NexusApiError> + Send + Sync),
    ) -> Result<nexus_local_db::work_chapters::ReconcileReport, NexusApiError> {
        Err(NexusApiError::Internal {
            category: "SIMULATE_UNSUPPORTED: reconcile".to_string(),
        })
    }
}

impl WorkspaceCommitExecutor {
    #[must_use]
    pub const fn new(
        session_manager: Arc<WorkspaceSessionManager>,
        canonical_workspace_root: String,
    ) -> Self {
        Self {
            session_manager,
            canonical_workspace_root,
            work_artifact: WorkArtifactBinding::Unbound,
        }
    }

    /// The same executor, recording Work artifact writes instead of landing
    /// them.
    ///
    /// A dry run through a scaffold must leave an existing `Works/` tree — real
    /// chapter bytes included — byte-identical; this is the selection that
    /// makes every `commit_work_artifact` below it a log entry.
    #[must_use]
    pub fn new_simulated(
        session_manager: Arc<WorkspaceSessionManager>,
        canonical_workspace_root: String,
    ) -> Self {
        Self {
            session_manager,
            canonical_workspace_root,
            work_artifact: WorkArtifactBinding::Recording(Arc::new(
                RecordingWorkArtifactPort::new(),
            )),
        }
    }

    /// Attach the home whose creator/workspace config the Work artifact port
    /// resolves — the same value the hot path hands its port.
    ///
    /// A simulated executor keeps recording: attaching a home to it would
    /// otherwise turn the dry run back into a real writer.
    #[must_use]
    pub fn with_work_artifact_home(mut self, nexus_home: PathBuf) -> Self {
        if matches!(self.work_artifact, WorkArtifactBinding::Unbound) {
            self.work_artifact = WorkArtifactBinding::Filesystem(nexus_home);
        }
        self
    }

    /// The Work writes this executor recorded, or `None` for a production one.
    ///
    /// `None` is not an empty log: a production executor commits real bytes and
    /// records nothing.
    #[must_use]
    pub fn recorded_work_artifact_mutations(&self) -> Option<Vec<RecordedMutation>> {
        match &self.work_artifact {
            WorkArtifactBinding::Recording(port) => Some(port.mutations()),
            WorkArtifactBinding::Filesystem(_) | WorkArtifactBinding::Unbound => None,
            #[cfg(test)]
            WorkArtifactBinding::TestFilesystem(_) => None,
        }
    }
}

impl WorkspaceCommitExecutor {
    /// Commit one Work artifact write through the selected port.
    async fn commit_into_selected_port(
        &self,
        write: WorkArtifactWrite<'_>,
    ) -> Result<(), CapabilityError> {
        match &self.work_artifact {
            WorkArtifactBinding::Filesystem(nexus_home) => {
                let pool = self.session_manager.pool();
                FsWorkArtifactPort::new((*pool).clone(), nexus_home.clone())
                    .commit(write)
                    .await
                    .map_err(map_port_error)
            }
            WorkArtifactBinding::Recording(port) => {
                port.commit(write).await.map_err(map_port_error)
            }
            #[cfg(test)]
            WorkArtifactBinding::TestFilesystem(port) => {
                port.commit(write).await.map_err(map_port_error)
            }
            WorkArtifactBinding::Unbound => Err(CapabilityError::InputInvalid(
                "work artifact commit not wired".into(),
            )),
        }
    }

    /// Commit one Work artifact through the selected port's reported seam.
    async fn commit_into_selected_port_reported(
        &self,
        write: WorkArtifactWrite<'_>,
    ) -> Result<(), WorkArtifactWriteError> {
        match &self.work_artifact {
            WorkArtifactBinding::Filesystem(nexus_home) => {
                let pool = self.session_manager.pool();
                FsWorkArtifactPort::new((*pool).clone(), nexus_home.clone())
                    .commit_reported(write)
                    .await
                    .map_err(WriteRefusal::into_write_error)
            }
            WorkArtifactBinding::Recording(port) => {
                port.commit(write)
                    .await
                    .map_err(|error| WorkArtifactWriteError {
                        landed: false,
                        error: map_port_error(error),
                    })
            }
            #[cfg(test)]
            WorkArtifactBinding::TestFilesystem(port) => port
                .commit_reported(write)
                .await
                .map_err(WriteRefusal::into_write_error),
            WorkArtifactBinding::Unbound => Err(WorkArtifactWriteError {
                landed: false,
                error: CapabilityError::InputInvalid("work artifact commit not wired".into()),
            }),
        }
    }

    /// Commit a batch of Work artifact writes through the selected port.
    ///
    /// The production port resolves the Work and acquires its runtime lock
    /// once for the whole batch; the recording port keeps recording each write
    /// and lands nothing. Both report the landed prefix on a refusal.
    async fn commit_batch_into_selected_port(
        &self,
        workspace_root: &Path,
        work_ref: &str,
        artifacts: Vec<(PathBuf, String, OverwritePolicy)>,
        progress: &WorkArtifactBatchProgress,
        trusted_holder: Option<&str>,
    ) -> Result<usize, WorkArtifactBatchError> {
        match &self.work_artifact {
            WorkArtifactBinding::Filesystem(nexus_home) => {
                let pool = self.session_manager.pool();
                FsWorkArtifactPort::new((*pool).clone(), nexus_home.clone())
                    .commit_batch(
                        workspace_root,
                        work_ref,
                        artifacts,
                        progress,
                        trusted_holder,
                    )
                    .await
                    .map_err(WorkArtifactBatchError::from)
            }
            WorkArtifactBinding::Recording(port) => port
                .commit_batch(
                    workspace_root,
                    work_ref,
                    artifacts,
                    progress,
                    trusted_holder,
                )
                .await
                .map_err(WorkArtifactBatchError::from),
            #[cfg(test)]
            WorkArtifactBinding::TestFilesystem(port) => port
                .commit_batch(
                    workspace_root,
                    work_ref,
                    artifacts,
                    progress,
                    trusted_holder,
                )
                .await
                .map_err(WorkArtifactBatchError::from),
            WorkArtifactBinding::Unbound => Err(WorkArtifactBatchError {
                landed: 0,
                error: CapabilityError::InputInvalid("work artifact commit not wired".into()),
            }),
        }
    }
}

impl WriteRefusal {
    /// Map the port's refusal to the capability reported-write seam.
    fn into_write_error(self) -> WorkArtifactWriteError {
        WorkArtifactWriteError {
            landed: self.landed,
            error: map_port_error(self.error),
        }
    }
}

impl From<BatchCommitError> for WorkArtifactBatchError {
    fn from(failure: BatchCommitError) -> Self {
        Self {
            landed: failure.landed,
            error: map_port_error(failure.error),
        }
    }
}

impl CoreService {
    /// The Work artifact executor for THIS core's own workspace.
    ///
    /// A direct-writer open (the CLI) has no execution owner, so the hosted
    /// bundle's executor is not reachable from it. This accessor returns the
    /// ONE handle such a caller needs, built from the same pool and the same
    /// canonical selection the hosted bundle resolves, so a CLI `Works/<ref>/`
    /// write commits through the port instead of a local writer.
    ///
    /// `WorkspaceSessionManager::new` — not `new_recoverable`: the artifact
    /// commit only reads the shared pool, and the recoverable manager would
    /// take the exclusive workspace-authority lease (a rival authority).
    ///
    /// # Errors
    ///
    /// [`NexusApiError::AuthRequired`] when the on-disk selection no longer
    /// matches this open, [`NexusApiError::Uninitialized`] when the selected
    /// workspace registered no creative root, plus the read and representability
    /// refusals of [`crate::works::canonical_selected_workspace_root`] /
    /// [`crate::works::lossless_root_str`].
    pub async fn work_artifact_executor(&self) -> CoreResult<Arc<dyn WorkspaceExecutor>> {
        let principal = self.active_principal().await?;
        let canonical_root = crate::works::canonical_selected_workspace_root(
            &self.inner.nexus_home,
            principal.creator_id(),
            principal.workspace_slug(),
        )?
        .ok_or(NexusApiError::Uninitialized)?;
        let canonical_root_str = crate::works::lossless_root_str(&canonical_root)?.to_owned();
        Ok(Arc::new(
            WorkspaceCommitExecutor::new(
                Arc::new(WorkspaceSessionManager::new(Arc::new(
                    self.inner.pool.clone(),
                ))),
                canonical_root_str,
            )
            .with_work_artifact_home(self.inner.nexus_home.clone()),
        ))
    }
}

fn map_session_error(err: SessionError) -> CapabilityError {
    match err {
        SessionError::NotFound(_) => CapabilityError::PermanentExternal("session not found".into()),
        SessionError::AlreadyCommitted(_) => {
            CapabilityError::PermanentExternal("stale session".into())
        }
        SessionError::Expired(_) => CapabilityError::PermanentExternal("session expired".into()),
        SessionError::HashConflict { .. } => {
            CapabilityError::PermanentExternal("content hash conflict".into())
        }
        SessionError::CorruptSnapshot(_) => {
            CapabilityError::PermanentExternal("corrupt workspace snapshot".into())
        }
        SessionError::ManifestInvalid(msg) => CapabilityError::InputInvalid(msg),
        SessionError::RecoveryConflict(_) => {
            CapabilityError::PermanentExternal("workspace recovery conflict".into())
        }
        SessionError::PathEscape { .. } => CapabilityError::InputInvalid("path not allowed".into()),
        SessionError::ActiveWorkspaceMismatch { .. } => {
            CapabilityError::InputInvalid("session workspace root mismatch".into())
        }
        SessionError::AuthorityBusy => {
            CapabilityError::PermanentExternal("workspace authority busy".into())
        }
        SessionError::Database(_) | SessionError::Io(_) | SessionError::Internal(_) => {
            CapabilityError::Internal("workspace storage error".into())
        }
    }
}

/// Keep the port's refusal class on the capability surface.
fn map_port_error(err: NexusApiError) -> CapabilityError {
    match err {
        NexusApiError::Forbidden { resource } => CapabilityError::Forbidden(resource),
        NexusApiError::InvalidInput { field, reason } => {
            CapabilityError::InputInvalid(format!("{field} — {reason}"))
        }
        // The port's `not_supported` is a structured class on the capability
        // surface, not an internal failure: keep it for the caller.
        NexusApiError::Coded { code, message } if code == "not_supported" => {
            CapabilityError::NotSupported(message)
        }
        other => CapabilityError::Internal(other.to_string()),
    }
}

#[async_trait]
impl WorkspaceExecutor for WorkspaceCommitExecutor {
    fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
        Ok(Path::new(&self.canonical_workspace_root)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(&self.canonical_workspace_root)))
    }

    fn records_work_artifacts(&self) -> bool {
        matches!(self.work_artifact, WorkArtifactBinding::Recording(_))
    }

    async fn trusted_schedule_holder(&self, creator_id: &str, session_id: &str) -> Option<String> {
        if creator_id.trim().is_empty() || session_id.trim().is_empty() {
            return None;
        }
        let pool = self.session_manager.pool();
        match nexus_local_db::runtime_lock::schedule_run_for_session(
            pool.as_ref(),
            creator_id,
            session_id,
        )
        .await
        {
            Ok(resolved) => resolved.map(|(holder, _host_session_id)| holder),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "schedule holder lookup for capability dispatch failed"
                );
                None
            }
        }
    }

    async fn open(
        &self,
        input: WorkspaceOpenInput,
    ) -> Result<WorkspaceOpenOutput, CapabilityError> {
        nexus_home_layout::validate_workspace_path_safe(&input.path)
            .map_err(CapabilityError::InputInvalid)?;
        let target_path =
            std::path::PathBuf::from(&self.canonical_workspace_root).join(&input.path);
        let existed = target_path.exists();
        let session_id = self
            .session_manager
            .open_session(&self.canonical_workspace_root, &input.path, existed)
            .await
            .map_err(map_session_error)?;
        let row = self
            .session_manager
            .validate_session(&session_id)
            .await
            .map_err(map_session_error)?;
        let file_hashes = nexus_execution::session::parse_snapshot_hashes(&row.file_hashes_json)
            .map_err(map_session_error)?;
        Ok(WorkspaceOpenOutput {
            session_id: session_id.to_string(),
            snapshot: WorkspaceOpenSnapshot {
                workspace_root: self.canonical_workspace_root.clone(),
                path: input.path,
                existed,
                file_hashes,
            },
        })
    }

    async fn commit(
        &self,
        input: WorkspaceCommitInput,
    ) -> Result<WorkspaceCommitOutput, CapabilityError> {
        if input.session_id.trim().is_empty() {
            return Err(CapabilityError::InputInvalid(
                "session_id must not be empty".into(),
            ));
        }
        let session_id = SessionId(input.session_id.clone());
        let outcome = WorkspaceSessionManager::commit_session_durable_owned(
            Arc::clone(&self.session_manager),
            session_id,
            input.changes,
            self.canonical_workspace_root.clone(),
        )
        .await
        .map_err(map_session_error)?;
        Ok(WorkspaceCommitOutput {
            revision: outcome.revision,
            committed: outcome.committed,
        })
    }

    async fn commit_work_artifact(
        &self,
        input: WorkArtifactCommitInput,
    ) -> Result<WorkArtifactCommitOutput, CapabilityError> {
        if matches!(self.work_artifact, WorkArtifactBinding::Unbound) {
            return Err(CapabilityError::InputInvalid(
                "work artifact commit not wired".into(),
            ));
        }
        let requested_root =
            requested_workspace_root(&self.canonical_workspace_root, &input.workspace_root)?;
        let rel_child = validate_rel_child(&input.rel_child)?;
        self.commit_into_selected_port(WorkArtifactWrite {
            workspace_root: &requested_root,
            work_ref: &input.work_ref,
            rel_child,
            content: input.content,
            trusted_holder: None,
        })
        .await?;
        Ok(WorkArtifactCommitOutput { committed: true })
    }

    async fn commit_work_artifact_reported(
        &self,
        input: WorkArtifactCommitInput,
    ) -> Result<WorkArtifactCommitOutput, WorkArtifactWriteError> {
        if matches!(self.work_artifact, WorkArtifactBinding::Unbound) {
            return Err(WorkArtifactWriteError {
                landed: false,
                error: CapabilityError::InputInvalid("work artifact commit not wired".into()),
            });
        }
        let requested_root =
            requested_workspace_root(&self.canonical_workspace_root, &input.workspace_root)
                .map_err(|error| WorkArtifactWriteError {
                    landed: false,
                    error,
                })?;
        let rel_child =
            validate_rel_child(&input.rel_child).map_err(|error| WorkArtifactWriteError {
                landed: false,
                error,
            })?;
        self.commit_into_selected_port_reported(WorkArtifactWrite {
            workspace_root: &requested_root,
            work_ref: &input.work_ref,
            rel_child,
            content: input.content,
            trusted_holder: None,
        })
        .await?;
        Ok(WorkArtifactCommitOutput { committed: true })
    }

    async fn validate_work_boundary(
        &self,
        work_root: &Path,
        target: &Path,
    ) -> Result<(), CapabilityError> {
        let Some(work_ref) = work_root.file_name().and_then(|name| name.to_str()) else {
            return Err(CapabilityError::InputInvalid(
                "work root has no directory name".into(),
            ));
        };
        let canonical_root = Path::new(&self.canonical_workspace_root)
            .canonicalize()
            .map_err(|_| CapabilityError::Internal("workspace root does not resolve".into()))?;
        let target = target.to_path_buf();
        let work_ref = work_ref.to_string();
        tokio::task::spawn_blocking(move || {
            check_works_boundary(&canonical_root, &work_ref, &target)
        })
        .await
        .map_err(|e| CapabilityError::Internal(format!("path guard task panicked: {e}")))?
        .map_err(map_port_error)
    }

    async fn commit_work_artifact_batch(
        &self,
        batch: WorkArtifactBatchInput,
    ) -> Result<usize, WorkArtifactBatchError> {
        if matches!(self.work_artifact, WorkArtifactBinding::Unbound) {
            return Err(WorkArtifactBatchError {
                landed: 0,
                error: CapabilityError::InputInvalid("work artifact commit not wired".into()),
            });
        }
        let WorkArtifactBatchInput {
            workspace_root,
            work_ref,
            artifacts,
            progress,
            trusted_holder,
        } = batch;
        let requested_root =
            requested_workspace_root(&self.canonical_workspace_root, &workspace_root)
                .map_err(|error| WorkArtifactBatchError { landed: 0, error })?;
        let mut staged = Vec::with_capacity(artifacts.len());
        for artifact in artifacts {
            validate_rel_child(&artifact.rel_child)
                .map_err(|error| WorkArtifactBatchError { landed: 0, error })?;
            staged.push((
                PathBuf::from(artifact.rel_child),
                artifact.content,
                OverwritePolicy::from_replace(artifact.replace),
            ));
        }
        self.commit_batch_into_selected_port(
            &requested_root,
            &work_ref,
            staged,
            &progress,
            trusted_holder.as_deref(),
        )
        .await
    }
}

/// The one workspace root a Work artifact commit addresses.
///
/// A relative root resolves against the executor's own root; the result must
/// canonicalize to that root, so a foreign or escaping root is refused before
/// any child or byte is considered.
fn requested_workspace_root(
    canonical_workspace_root: &str,
    workspace_root: &str,
) -> Result<PathBuf, CapabilityError> {
    let Ok(canonical_root) = Path::new(canonical_workspace_root).canonicalize() else {
        return Err(CapabilityError::Internal(
            "workspace root does not resolve".into(),
        ));
    };
    let input_root = Path::new(workspace_root);
    let requested_root = if input_root.is_absolute() {
        input_root.to_path_buf()
    } else {
        canonical_root.join(input_root)
    };
    let Ok(requested_root) = requested_root.canonicalize() else {
        return Err(CapabilityError::Forbidden(format!(
            "workspace root '{workspace_root}' is not this executor's workspace root"
        )));
    };
    if requested_root != canonical_root {
        return Err(CapabilityError::Forbidden(format!(
            "workspace root '{workspace_root}' is not this executor's workspace root"
        )));
    }
    Ok(requested_root)
}

/// Refuse a child that is absolute or walks out of `Works/<work_ref>/`.
fn validate_rel_child(rel_child: &str) -> Result<&Path, CapabilityError> {
    let rel_child = Path::new(rel_child);
    if rel_child.is_absolute()
        || rel_child
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(CapabilityError::InputInvalid(format!(
            "rel_child '{}' must be a relative path below Works/<work_ref>/",
            rel_child.display()
        )));
    }
    Ok(rel_child)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use nexus_capability::{Capability, WorkArtifactBatchEntry};
    use nexus_local_db::works;

    use super::*;

    const CREATOR: &str = "ctr_seam";
    const WORK_ID: &str = "wrk_seam";
    const WORK_REF: &str = "demo";

    /// Record every `works.runtime_lock_holder` transition in this fixture's
    /// isolated database, so a batch test observes the real acquire/release
    /// sequence at the production executor boundary.
    async fn record_lock_transitions(pool: &sqlx::SqlitePool) {
        for sql in [
            "CREATE TABLE lock_transitions (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 old_holder TEXT,
                 new_holder TEXT
             )",
            "CREATE TRIGGER record_lock_transition
             AFTER UPDATE OF runtime_lock_holder ON works
             WHEN OLD.runtime_lock_holder IS NOT NEW.runtime_lock_holder
             BEGIN
                 INSERT INTO lock_transitions (old_holder, new_holder)
                 VALUES (OLD.runtime_lock_holder, NEW.runtime_lock_holder);
             END",
        ] {
            sqlx::query(sql)
                .execute(pool)
                .await
                .expect("lock transition recorder");
        }
    }

    async fn lock_transitions(pool: &sqlx::SqlitePool) -> Vec<(Option<String>, Option<String>)> {
        sqlx::query_as("SELECT old_holder, new_holder FROM lock_transitions ORDER BY seq")
            .fetch_all(pool)
            .await
            .expect("lock transitions")
    }

    /// The shape a scaffold builtin holds: the orchestration trait handle,
    /// received at construction, never a `nexus_core` type.
    struct BuiltinLikeCaller {
        executor: Arc<dyn WorkspaceExecutor>,
    }

    impl BuiltinLikeCaller {
        async fn write_chapter(
            &self,
            workspace_root: &str,
            work_ref: &str,
            content: &str,
        ) -> Result<(), CapabilityError> {
            let output = self
                .executor
                .commit_work_artifact(WorkArtifactCommitInput {
                    workspace_root: workspace_root.to_string(),
                    work_ref: work_ref.to_string(),
                    rel_child: "Body/chapter-01.md".to_string(),
                    content: content.to_string(),
                })
                .await?;
            assert!(output.committed, "the port reports a committed write");
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_builtin_receives_the_executor_and_commits_work_bytes() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (_pool, executor) = seam(home.path(), workspace.path()).await;

        BuiltinLikeCaller { executor }
            .write_chapter(
                &workspace.path().to_string_lossy(),
                WORK_REF,
                "# Chapter 1\n",
            )
            .await
            .expect("the builtin commits through the injected handle");

        let written = std::fs::read_to_string(
            workspace
                .path()
                .join("Works")
                .join(WORK_REF)
                .join("Body/chapter-01.md"),
        )
        .expect("artifact bytes");
        assert_eq!(written, "# Chapter 1\n");
    }

    /// The production executor keeps the port's `not_supported` class on the
    /// capability surface, with the landed prefix intact.
    #[tokio::test]
    async fn commit_batch_preserves_the_not_supported_refusal() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let pool = nexus_local_db::init_engine_pool(&home.path().join("state.db"))
            .await
            .expect("engine pool")
            .clone_pool();
        let mut executor = WorkspaceCommitExecutor::new(
            Arc::new(WorkspaceSessionManager::new(Arc::new(pool))),
            workspace.path().to_string_lossy().into_owned(),
        );
        executor.work_artifact = WorkArtifactBinding::TestFilesystem(Arc::new(TestFilesystemPort));

        let error = executor
            .commit_work_artifact_batch(WorkArtifactBatchInput {
                workspace_root: workspace.path().to_string_lossy().into_owned(),
                work_ref: WORK_REF.to_string(),
                artifacts: vec![WorkArtifactBatchEntry {
                    rel_child: "README.md".to_string(),
                    content: "# Scaffold\n".to_string(),
                    replace: false,
                }],
                progress: WorkArtifactBatchProgress::new(),
                trusted_holder: None,
            })
            .await
            .expect_err("the port refuses the publication");

        assert_eq!(
            error.landed, 1,
            "the landed prefix survives the executor conversion"
        );
        assert!(
            matches!(&error.error, CapabilityError::NotSupported(_)),
            "the not_supported class survives the executor conversion: {:?}",
            error.error
        );
    }

    /// Only `not_supported` becomes a structured capability refusal; every
    /// other coded error stays internal.
    #[test]
    fn map_port_error_preserves_only_the_not_supported_code() {
        let mapped = map_port_error(NexusApiError::Coded {
            code: "not_supported".to_string(),
            message: "FILE_NO_REPLACE_UNSUPPORTED: no hard links".to_string(),
        });
        assert!(
            matches!(
                mapped,
                CapabilityError::NotSupported(ref message)
                    if message.contains("FILE_NO_REPLACE_UNSUPPORTED")
            ),
            "not_supported keeps its class: {mapped:?}"
        );

        let mapped = map_port_error(NexusApiError::Coded {
            code: "policy_blocked".to_string(),
            message: "blocked".to_string(),
        });
        assert!(
            matches!(mapped, CapabilityError::Internal(_)),
            "other codes stay internal: {mapped:?}"
        );
    }

    #[tokio::test]
    async fn commit_work_artifact_refuses_an_unrelated_workspace_root() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let unrelated = tempfile::tempdir().expect("unrelated directory");
        let (_pool, executor) = seam(home.path(), workspace.path()).await;

        let err = executor
            .commit_work_artifact(WorkArtifactCommitInput {
                workspace_root: unrelated.path().to_string_lossy().into_owned(),
                work_ref: WORK_REF.to_string(),
                rel_child: "Body/chapter-01.md".to_string(),
                content: "# Leak\n".to_string(),
            })
            .await
            .expect_err("a foreign workspace root must be refused");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the confinement refusal, got: {err}"
        );
        assert!(
            !unrelated.path().join("Works").exists(),
            "no directory may be created in the foreign root"
        );
        assert!(
            !workspace.path().join("Works").exists(),
            "and nothing may be written inside the workspace either"
        );
    }

    #[tokio::test]
    async fn commit_work_artifact_refuses_a_parent_relative_workspace_root() {
        let parent = tempfile::tempdir().expect("parent");
        let workspace = parent.path().join("ws");
        let sibling = parent.path().join("other");
        std::fs::create_dir_all(&workspace).expect("workspace dir");
        std::fs::create_dir_all(&sibling).expect("sibling dir");
        let home = tempfile::tempdir().expect("temp home");
        let (_pool, executor) = seam(home.path(), &workspace).await;

        let err = executor
            .commit_work_artifact(WorkArtifactCommitInput {
                workspace_root: format!("{}/../other", workspace.display()),
                work_ref: WORK_REF.to_string(),
                rel_child: "Body/chapter-01.md".to_string(),
                content: "# Leak\n".to_string(),
            })
            .await
            .expect_err("a root outside the workspace must be refused");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the confinement refusal, got: {err}"
        );
        assert!(
            !sibling.join("Works").exists(),
            "`..` may not walk the target out of the workspace"
        );
    }

    #[tokio::test]
    async fn commit_work_artifact_refuses_a_child_that_leaves_the_work_tree() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let unrelated = tempfile::tempdir().expect("unrelated directory");
        let (_pool, executor) = seam(home.path(), workspace.path()).await;

        let err = executor
            .commit_work_artifact(WorkArtifactCommitInput {
                workspace_root: workspace.path().to_string_lossy().into_owned(),
                work_ref: WORK_REF.to_string(),
                rel_child: "../sibling/Body/chapter-01.md".to_string(),
                content: "# Leak\n".to_string(),
            })
            .await
            .expect_err("a parent-relative child must be refused");
        assert!(
            matches!(err, CapabilityError::InputInvalid(_)),
            "expected the shape refusal, got: {err}"
        );
        assert!(
            !workspace.path().join("Works").exists(),
            "no directory may be created for a refused child"
        );

        let err = executor
            .commit_work_artifact(WorkArtifactCommitInput {
                workspace_root: workspace.path().to_string_lossy().into_owned(),
                work_ref: WORK_REF.to_string(),
                rel_child: unrelated
                    .path()
                    .join("leak.md")
                    .to_string_lossy()
                    .into_owned(),
                content: "# Leak\n".to_string(),
            })
            .await
            .expect_err("an absolute child must be refused");
        assert!(
            matches!(err, CapabilityError::InputInvalid(_)),
            "expected the shape refusal, got: {err}"
        );
        assert!(
            !unrelated.path().join("leak.md").exists(),
            "nothing may be written outside the Work tree"
        );
    }

    #[tokio::test]
    async fn commit_work_artifact_batch_acquires_and_releases_the_work_lock_once() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (pool, executor) = seam(home.path(), workspace.path()).await;
        record_lock_transitions(&pool).await;

        let landed = executor
            .commit_work_artifact_batch(WorkArtifactBatchInput {
                workspace_root: workspace.path().to_string_lossy().into_owned(),
                work_ref: WORK_REF.to_string(),
                progress: WorkArtifactBatchProgress::new(),
                trusted_holder: None,
                artifacts: vec![
                    WorkArtifactBatchEntry {
                        rel_child: "Body/chapter-01.md".to_string(),
                        content: "# Chapter 1\n".to_string(),
                        replace: true,
                    },
                    WorkArtifactBatchEntry {
                        rel_child: "Body/chapter-02.md".to_string(),
                        content: "# Chapter 2\n".to_string(),
                        replace: true,
                    },
                    WorkArtifactBatchEntry {
                        rel_child: "README.md".to_string(),
                        content: "# Demo\n".to_string(),
                        replace: true,
                    },
                ],
            })
            .await
            .expect("batch commit");
        assert_eq!(landed, 3, "every artifact of the batch landed");

        for (rel, expected) in [
            ("Body/chapter-01.md", "# Chapter 1\n"),
            ("Body/chapter-02.md", "# Chapter 2\n"),
            ("README.md", "# Demo\n"),
        ] {
            assert_eq!(
                std::fs::read_to_string(workspace.path().join("Works/demo").join(rel))
                    .expect("read"),
                expected
            );
        }

        // The database itself reports one acquire (`NULL → holder`) followed by
        // one release of that same holder. A per-file dispatch would log a
        // cycle per artifact.
        let transitions = lock_transitions(&pool).await;
        assert_eq!(
            transitions.len(),
            2,
            "exactly one acquire and one release: {transitions:?}"
        );
        let (old, new) = &transitions[0];
        assert!(old.is_none(), "the batch starts unheld: {transitions:?}");
        let held = new.as_deref().expect("the first transition takes a holder");
        assert!(
            held.starts_with("cli:tool:fs_write:"),
            "the batch's own holder: {held}"
        );
        assert_eq!(
            transitions[1],
            (Some(held.to_string()), None),
            "the release clears the holder the batch acquired"
        );
        assert_eq!(
            nexus_local_db::runtime_lock::current_holder(&pool, CREATOR, WORK_ID)
                .await
                .expect("holder read"),
            None,
            "the batch releases the lock"
        );
    }

    #[tokio::test]
    async fn commit_work_artifact_batch_refuses_a_foreign_root_and_an_invalid_child() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let unrelated = tempfile::tempdir().expect("unrelated directory");
        let (_pool, executor) = seam(home.path(), workspace.path()).await;
        let entry = WorkArtifactBatchEntry {
            rel_child: "Body/chapter-01.md".to_string(),
            content: "# Leak\n".to_string(),
            replace: true,
        };

        let err = executor
            .commit_work_artifact_batch(WorkArtifactBatchInput {
                workspace_root: unrelated.path().to_string_lossy().into_owned(),
                work_ref: WORK_REF.to_string(),
                progress: WorkArtifactBatchProgress::new(),
                trusted_holder: None,
                artifacts: vec![entry.clone()],
            })
            .await
            .expect_err("a foreign workspace root must be refused");
        assert_eq!(err.landed, 0, "nothing lands in a refused root");
        assert!(
            matches!(err.error, CapabilityError::Forbidden(_)),
            "expected the confinement refusal, got: {}",
            err.error
        );

        let err = executor
            .commit_work_artifact_batch(WorkArtifactBatchInput {
                workspace_root: workspace.path().to_string_lossy().into_owned(),
                work_ref: WORK_REF.to_string(),
                progress: WorkArtifactBatchProgress::new(),
                trusted_holder: None,
                artifacts: vec![
                    entry,
                    WorkArtifactBatchEntry {
                        rel_child: "../sibling/chapter-02.md".to_string(),
                        content: "# Leak\n".to_string(),
                        replace: true,
                    },
                ],
            })
            .await
            .expect_err("a parent-relative child must be refused");
        assert_eq!(err.landed, 0, "a shape refusal precedes every write");
        assert!(
            matches!(err.error, CapabilityError::InputInvalid(_)),
            "expected the shape refusal, got: {}",
            err.error
        );
        assert!(
            !unrelated.path().join("Works").exists(),
            "nothing may be created in the foreign root"
        );
        assert!(
            !workspace.path().join("Works").exists(),
            "no child before the refused one is written"
        );
    }

    /// A post-rename failure is counted as landed, so the scaffold's rollback
    /// restores the bytes it already replaced and removes the file it already
    /// created. The failure is a bounded fault injection at the write boundary,
    /// not a platform-specific fsync failure.
    #[tokio::test]
    async fn an_essay_rollback_undoes_a_failed_but_renamed_artifact() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (pool, executor) = seam(home.path(), workspace.path()).await;
        let root = workspace
            .path()
            .canonicalize()
            .expect("canonical workspace root");
        let work_dir = root.join("Works").join(WORK_REF);
        std::fs::create_dir_all(&work_dir).expect("work dir");
        std::fs::write(work_dir.join("README.md"), "ORIGINAL\n").expect("seed readme");
        let outline = work_dir.join("Outlines/outline.md");
        crate::content::inject_post_rename_failure(&outline);

        let essay = nexus_capability::builtins::EssayProjectScaffold::with_pool(pool.clone())
            .with_workspace_executor(Some(executor));
        let error = essay
            .run(serde_json::json!({
                "creator_id": CREATOR,
                "work_id": WORK_ID,
                "work_ref": WORK_REF,
                "title": "Post-rename Essay",
            }))
            .await
            .expect_err("the injected post-rename failure fails the scaffold");
        assert!(
            matches!(error, CapabilityError::Internal(_)),
            "expected the write refusal, got: {error}"
        );

        assert_eq!(
            std::fs::read_to_string(work_dir.join("README.md")).expect("read readme"),
            "ORIGINAL\n",
            "the landed overwrite is restored"
        );
        assert!(
            !outline.exists(),
            "the failed-but-renamed file is rolled back"
        );
        assert!(
            !work_dir.join("Drafts").exists(),
            "directories this run created are removed"
        );
        assert_eq!(
            nexus_local_db::runtime_lock::current_holder(&pool, CREATOR, WORK_ID)
                .await
                .expect("holder read"),
            None,
            "the failed batch releases the lock"
        );
    }

    /// A worker suspended after preparing its temp, then cancelled before it can
    /// publish, must settle *before* the rollback runs: the temp removal happens
    /// under the publication gate and cancellation waits for the worker. Looped
    /// so the ordering is exercised repeatedly.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_cancelled_before_publication_settles_before_rollback() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (pool, executor) = seam(home.path(), workspace.path()).await;
        let root = workspace
            .path()
            .canonicalize()
            .expect("canonical workspace root");

        for iteration in 0..20 {
            let work_id = format!("wrk_cancel_pre_publish_{iteration}");
            let work_ref = format!("cancel-pre-publish-{iteration}");
            works::create_work(
                &pool,
                &crate::owner::fixtures::work_record(
                    &work_id,
                    CREATOR,
                    &work_ref,
                    "Cancelled Before Publish",
                    "Prove the ordering",
                    "A temp",
                ),
            )
            .await
            .expect("works row");

            let work_dir = root.join("Works").join(&work_ref);
            std::fs::create_dir_all(&work_dir).expect("work dir");
            let readme = work_dir.join("README.md");
            std::fs::write(&readme, "ORIGINAL\n").expect("seed readme");
            let outline = work_dir.join("Outlines/outline.md");
            let entered = crate::content::suspend_before_publish(&outline);

            let essay = Arc::new(
                nexus_capability::builtins::EssayProjectScaffold::with_pool(pool.clone())
                    .with_workspace_executor(Some(Arc::clone(&executor))),
            );
            let cancel_work_id = work_id.clone();
            let handle = tokio::spawn(async move {
                essay
                    .run(serde_json::json!({
                        "creator_id": CREATOR,
                        "work_id": work_id,
                        "work_ref": work_ref,
                        "title": "Cancelled Before Publish",
                    }))
                    .await
            });

            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                tokio::task::spawn_blocking(move || {
                    entered.recv_timeout(std::time::Duration::from_secs(10))
                }),
            )
            .await
            .expect("the worker must reach its pre-publication point")
            .expect("join the suspension probe")
            .expect("the worker reports entering");

            handle.abort();
            assert!(
                handle
                    .await
                    .expect_err("the abort cancels the run")
                    .is_cancelled(),
                "iteration {iteration}: the task is cancelled"
            );

            assert_eq!(
                std::fs::read_to_string(&readme).expect("read readme"),
                "ORIGINAL\n",
                "iteration {iteration}: the landed prefix is restored"
            );
            assert!(
                !work_dir.join("Outlines").exists(),
                "iteration {iteration}: the settled worker emptied the directory, so rollback removes it"
            );
            let leftovers: Vec<String> = std::fs::read_dir(&work_dir)
                .expect("work dir readable")
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with(".nexus-atomic-"))
                .collect();
            assert!(
                leftovers.is_empty(),
                "iteration {iteration}: no temp remains after settlement: {leftovers:?}"
            );

            let holder =
                nexus_local_db::runtime_lock::current_holder(&pool, CREATOR, &cancel_work_id)
                    .await
                    .expect("holder read")
                    .expect("the cancelled batch leaves its lock to the TTL");
            nexus_local_db::release_runtime_lock(&pool, CREATOR, &cancel_work_id, &holder)
                .await
                .expect("release the cancelled batch's lock");
        }
    }

    /// A worker cancelled while its temp is being prepared settles before the
    /// rollback: the prepare registration is drained, the temp it created is
    /// gone, and the directory rolls back. Looped to exercise the ordering.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_cancelled_while_preparing_settles_before_rollback() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (pool, executor) = seam(home.path(), workspace.path()).await;
        let root = workspace
            .path()
            .canonicalize()
            .expect("canonical workspace root");

        for iteration in 0..10 {
            let work_id = format!("wrk_cancel_prepare_{iteration}");
            let work_ref = format!("cancel-prepare-{iteration}");
            works::create_work(
                &pool,
                &crate::owner::fixtures::work_record(
                    &work_id,
                    CREATOR,
                    &work_ref,
                    "Cancelled While Preparing",
                    "Prove the ordering",
                    "A temp",
                ),
            )
            .await
            .expect("works row");

            let work_dir = root.join("Works").join(&work_ref);
            std::fs::create_dir_all(&work_dir).expect("work dir");
            let readme = work_dir.join("README.md");
            std::fs::write(&readme, "ORIGINAL\n").expect("seed readme");
            let entered = crate::content::suspend_after_temp_created_in(&work_dir.join("Outlines"));

            let cancel_work_id = work_id.clone();
            let essay = Arc::new(
                nexus_capability::builtins::EssayProjectScaffold::with_pool(pool.clone())
                    .with_workspace_executor(Some(Arc::clone(&executor))),
            );
            let handle = tokio::spawn(async move {
                essay
                    .run(serde_json::json!({
                        "creator_id": CREATOR,
                        "work_id": work_id,
                        "work_ref": work_ref,
                        "title": "Cancelled While Preparing",
                    }))
                    .await
            });

            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                tokio::task::spawn_blocking(move || {
                    entered.recv_timeout(std::time::Duration::from_secs(10))
                }),
            )
            .await
            .expect("the prepare must reach its post-temp point")
            .expect("join the suspension probe")
            .expect("the prepare worker reports entering");

            handle.abort();
            assert!(
                handle
                    .await
                    .expect_err("the abort cancels the run")
                    .is_cancelled(),
                "iteration {iteration}: the task is cancelled"
            );

            assert_eq!(
                std::fs::read_to_string(&readme).expect("read readme"),
                "ORIGINAL\n",
                "iteration {iteration}: the landed prefix is restored"
            );
            assert!(
                !work_dir.join("Outlines").exists(),
                "iteration {iteration}: settlement drained the prepare, so the directory rolls back"
            );
            let leftovers: Vec<String> = std::fs::read_dir(&work_dir)
                .expect("work dir readable")
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with(".nexus-atomic-"))
                .collect();
            assert!(
                leftovers.is_empty(),
                "iteration {iteration}: no temp remains after settlement: {leftovers:?}"
            );

            let holder =
                nexus_local_db::runtime_lock::current_holder(&pool, CREATOR, &cancel_work_id)
                    .await
                    .expect("holder read");
            if let Some(holder) = holder {
                nexus_local_db::release_runtime_lock(&pool, CREATOR, &cancel_work_id, &holder)
                    .await
                    .expect("release the cancelled batch's lock");
            }
        }
    }

    /// The production single-write reported seam sees a post-rename failure as
    /// landed, so a default batch built on it cannot undercount.
    #[tokio::test]
    async fn the_reported_single_write_counts_a_failed_but_renamed_artifact() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (pool, executor) = seam(home.path(), workspace.path()).await;
        let root = workspace
            .path()
            .canonicalize()
            .expect("canonical workspace root");
        let target = root.join("Works").join(WORK_REF).join("README.md");
        std::fs::create_dir_all(target.parent().expect("target parent")).expect("work dir");
        crate::content::inject_post_rename_failure(&target);

        let refusal = executor
            .commit_work_artifact_reported(WorkArtifactCommitInput {
                workspace_root: workspace.path().to_string_lossy().into_owned(),
                work_ref: WORK_REF.to_string(),
                rel_child: "README.md".to_string(),
                content: "# new\n".to_string(),
            })
            .await
            .expect_err("the injected post-rename failure refuses the single write");

        assert!(
            refusal.landed,
            "the bytes are already in place, so the refusal is landed"
        );
        assert!(
            matches!(refusal.error, CapabilityError::Internal(_)),
            "expected the write refusal, got: {}",
            refusal.error
        );
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "# new\n",
            "the injection fails after the publication"
        );
        assert_eq!(
            nexus_local_db::runtime_lock::current_holder(&pool, CREATOR, WORK_ID)
                .await
                .expect("holder read"),
            None,
            "the single write releases its lock"
        );
    }

    /// A publication that renamed before the batch was cancelled must still be
    /// rolled back: the shared gate makes the canceller wait for the in-flight
    /// commit, so no renamed byte is missed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_publication_renamed_before_cancellation_is_observed() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (pool, executor) = seam(home.path(), workspace.path()).await;
        let root = workspace
            .path()
            .canonicalize()
            .expect("canonical workspace root");
        let work_dir = root.join("Works").join(WORK_REF);
        std::fs::create_dir_all(&work_dir).expect("work dir");
        let readme = work_dir.join("README.md");
        std::fs::write(&readme, "ORIGINAL\n").expect("seed readme");
        let entered = crate::content::suspend_after_rename(&readme);

        let essay = Arc::new(
            nexus_capability::builtins::EssayProjectScaffold::with_pool(pool.clone())
                .with_workspace_executor(Some(executor)),
        );
        let handle = tokio::spawn(async move {
            essay
                .run(serde_json::json!({
                    "creator_id": CREATOR,
                    "work_id": WORK_ID,
                    "work_ref": WORK_REF,
                    "title": "Cancelled Rename",
                }))
                .await
        });

        // The publication renamed README and is suspended under the gate.
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::task::spawn_blocking(move || {
                entered.recv_timeout(std::time::Duration::from_secs(10))
            }),
        )
        .await
        .expect("the publication must reach its post-rename point")
        .expect("join the suspension probe")
        .expect("the publication reports entering");

        handle.abort();
        assert!(
            handle
                .await
                .expect_err("the abort cancels the run")
                .is_cancelled(),
            "the task is cancelled, not completed"
        );

        assert_eq!(
            std::fs::read_to_string(&readme).expect("read readme"),
            "ORIGINAL\n",
            "the renamed-but-cancelled write is rolled back"
        );
        assert!(
            !work_dir.join("Outlines").exists() && !work_dir.join("Logs").exists(),
            "no later artifact and no created directory survives"
        );

        // Explicit guarantee: the dropped batch future never ran its release, so
        // the Work lock is left to its TTL. Clean it up for the fixture.
        let holder = nexus_local_db::runtime_lock::current_holder(&pool, CREATOR, WORK_ID)
            .await
            .expect("holder read")
            .expect("the cancelled batch's holder is left to its TTL");
        assert!(
            holder.starts_with("cli:tool:fs_write:"),
            "the batch's own holder: {holder}"
        );
        nexus_local_db::release_runtime_lock(&pool, CREATOR, WORK_ID, &holder)
            .await
            .expect("release the cancelled batch's lock");
    }

    /// Seed one running schedule run whose engine session id is `session_id`.
    async fn seed_running_schedule(
        pool: &sqlx::SqlitePool,
        schedule_id: &str,
        creator_id: &str,
        session_id: &str,
    ) {
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO orchestration_sessions \
             (session_id, creator_id, preset_id, preset_version, status, context_json, \
              run_state_json, created_at, updated_at) \
             VALUES (?, ?, 'novel-project-init', 1, 'running', '{}', '{}', ?, ?)",
        )
        .bind(session_id)
        .bind(creator_id)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await
        .expect("session row");
        sqlx::query(
            "INSERT INTO creator_schedules \
             (schedule_id, creator_id, preset_id, preset_version, status, concurrency_kind, \
              current_core_context_version, current_session_id, created_at, updated_at) \
             VALUES (?, ?, 'novel-project-init', 1, 'running', 'serial', 0, ?, ?, ?)",
        )
        .bind(schedule_id)
        .bind(creator_id)
        .bind(session_id)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await
        .expect("schedule row");
    }

    #[tokio::test]
    async fn trusted_schedule_holder_resolves_only_a_running_schedule_session() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (pool, executor) = seam(home.path(), workspace.path()).await;
        seed_running_schedule(&pool, "SCH_LOOKUP", CREATOR, "novel-project-init:run").await;
        let holder = nexus_local_db::runtime_lock::schedule_holder("SCH_LOOKUP");

        assert_eq!(
            executor
                .trusted_schedule_holder(CREATOR, "novel-project-init:run")
                .await,
            Some(holder),
            "the running schedule session resolves its recorded holder"
        );
        assert_eq!(
            executor
                .trusted_schedule_holder(CREATOR, "novel-project-init:other")
                .await,
            None,
            "an unrelated session resolves no holder"
        );
        assert_eq!(
            executor
                .trusted_schedule_holder("ctr_other", "novel-project-init:run")
                .await,
            None,
            "another creator resolves no holder"
        );
        assert_eq!(
            executor.trusted_schedule_holder("", "").await,
            None,
            "an empty identity resolves no holder"
        );
    }

    #[tokio::test]
    async fn a_schedule_capability_run_commits_under_its_recorded_holder() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (pool, executor) = seam(home.path(), workspace.path()).await;
        let schedule_id = "SCH_CAP_OWNER";
        let session_id = "essay-init:sess_owner";
        seed_running_schedule(&pool, schedule_id, CREATOR, session_id).await;
        let holder = nexus_local_db::runtime_lock::schedule_holder(schedule_id);
        nexus_local_db::acquire_runtime_lock(
            &pool,
            CREATOR,
            WORK_ID,
            &holder,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");
        record_lock_transitions(&pool).await;

        let essay = nexus_capability::builtins::EssayProjectScaffold::with_pool(pool.clone())
            .with_workspace_executor(Some(executor));
        essay
            .run(serde_json::json!({
                "creator_id": CREATOR,
                "work_id": WORK_ID,
                "work_ref": WORK_REF,
                "title": "Schedule Essay",
                "_creator_id": CREATOR,
                "_session_id": session_id,
            }))
            .await
            .expect("the schedule run's scaffold commits under its recorded holder");

        assert!(
            workspace
                .path()
                .join("Works")
                .join(WORK_REF)
                .join("README.md")
                .is_file(),
            "the scaffold artifact landed"
        );
        assert_eq!(
            nexus_local_db::runtime_lock::current_holder(&pool, CREATOR, WORK_ID)
                .await
                .expect("holder read")
                .as_deref(),
            Some(holder.as_str()),
            "the owning schedule holder is preserved"
        );
        assert!(
            lock_transitions(&pool).await.is_empty(),
            "the schedule run writes under its recorded holder without a transition"
        );
    }

    #[tokio::test]
    async fn an_unrelated_capability_run_is_refused_by_the_recorded_schedule_holder() {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let (pool, executor) = seam(home.path(), workspace.path()).await;
        let schedule_id = "SCH_CAP_OTHER";
        seed_running_schedule(&pool, schedule_id, CREATOR, "essay-init:sess_owner").await;
        let holder = nexus_local_db::runtime_lock::schedule_holder(schedule_id);
        nexus_local_db::acquire_runtime_lock(
            &pool,
            CREATOR,
            WORK_ID,
            &holder,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");

        let essay = nexus_capability::builtins::EssayProjectScaffold::with_pool(pool.clone())
            .with_workspace_executor(Some(executor));
        let error = essay
            .run(serde_json::json!({
                "creator_id": CREATOR,
                "work_id": WORK_ID,
                "work_ref": WORK_REF,
                "title": "Unrelated Essay",
                "_creator_id": CREATOR,
                "_session_id": "essay-init:sess_unrelated",
            }))
            .await
            .expect_err("an unrelated caller is refused by the recorded schedule holder");

        assert!(
            matches!(&error, CapabilityError::Forbidden(message) if message.contains("work_locked")),
            "expected the work_locked refusal, got: {error}"
        );
        assert!(
            !workspace
                .path()
                .join("Works")
                .join(WORK_REF)
                .join("README.md")
                .exists(),
            "the refused scaffold lands no artifact"
        );
        assert_eq!(
            nexus_local_db::runtime_lock::current_holder(&pool, CREATOR, WORK_ID)
                .await
                .expect("holder read")
                .as_deref(),
            Some(holder.as_str()),
            "the recorded holder is untouched"
        );
    }

    /// The production shape: a home carrying the CLI selection, an engine pool
    /// with one works row, and a real executor bound to `workspace`.
    async fn seam(
        home: &std::path::Path,
        workspace: &std::path::Path,
    ) -> (sqlx::SqlitePool, Arc<dyn WorkspaceExecutor>) {
        let config = format!(
            "active_creator_id = \"{CREATOR}\"\n\
             active_workspace_slug_by_creator = {{ {CREATOR} = \"default\" }}\n"
        );
        std::fs::write(home.join("config.toml"), config).expect("cli config");
        let pool = nexus_local_db::init_engine_pool(&home.join("state.db"))
            .await
            .expect("engine pool")
            .clone_pool();
        works::create_work(
            &pool,
            &crate::owner::fixtures::work_record(
                WORK_ID,
                CREATOR,
                WORK_REF,
                "Seam Novel",
                "Prove the seam",
                "A seam",
            ),
        )
        .await
        .expect("works row");

        let executor: Arc<dyn WorkspaceExecutor> = Arc::new(
            WorkspaceCommitExecutor::new(
                Arc::new(WorkspaceSessionManager::new(Arc::new(pool.clone()))),
                workspace.to_string_lossy().into_owned(),
            )
            .with_work_artifact_home(home.to_path_buf()),
        );
        (pool, executor)
    }
}
