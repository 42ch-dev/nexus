//! `essay.project_scaffold` capability.
//!
//! V1.52 T-A P2: first non-novel profile scaffold.
//! V1.63 P0: upgraded with `ScaffoldBatch` + `validate_work_ref`.
//! Creates `Works/<work_ref>/Outlines/outline.md` and `Drafts/draft.md`
//! from embedded templates, a README.md, and `PATCH`es the works row
//! to set `work_profile = 'essay'` and `work_ref`.
//!
//! # Concurrency note
//!
//! This capability runs in the single-user daemon process. We assume:
//! 1. Only one `essay.project_scaffold` invocation per `(creator_id, work_id)`
//!    is in flight at any time.
//! 2. No external process is mutating `Works/<work_ref>/` while this runs.
//!
//! # `ScaffoldBatch` (V1.63 P0)
//!
//! Wraps FS writes + DB PATCH in a `ScaffoldBatch` with Drop-based FS
//! rollback. Tracks create vs overwrite separately: on rollback, created
//! files are deleted and overwritten files are restored from snapshot.
//! Writes commit through the injected Work artifact port (Work lock +
//! durable atomic write); the rollback guard still restores via Drop.
//!
//! # Path safety (V1.63 P0)
//!
//! Calls `validate_work_ref` from `novel_scaffold_sanitize` before any
//! path joining, mirroring the game-bible/script scaffold pattern.

use super::novel_scaffold_sanitize::validate_work_ref;
use super::work_commit::{
    claim_work_ref_with_recording, publish_work_identity_with_recording, require_executor,
    resolve_schedule_holder, resolve_works_dirs, ScaffoldBatch, TrustedRunIdentity,
};
use crate::{Capability, CapabilityError, WorkspaceExecutor};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

/// Input for the essay scaffold capability.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct ScaffoldInput {
    creator_id: String,
    work_id: String,
    work_ref: String,
    title: String,
    #[serde(default)]
    world_id: Option<String>,
}

/// Output from the essay scaffold capability.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct ScaffoldOutput {
    scaffold_root: String,
    files_created: Vec<String>,
    dirs_created: Vec<String>,
}

//   - Temp files are cleaned up
//   - Overwritten files are restored from snapshot
//   - Created files are deleted
//   - Created directories are removed (reverse order)
//
// Writes commit through the Work artifact port; rollback (Drop) restores or
// removes what this run wrote.

/// `essay.project_scaffold` capability.
pub struct EssayProjectScaffold {
    pool: Option<sqlx::SqlitePool>,
    works_root: PathBuf,
    executor: Option<Arc<dyn WorkspaceExecutor>>,
}

impl EssayProjectScaffold {
    /// Create a standalone (no-pool) instance for testing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pool: None,
            works_root: PathBuf::from("Works"),
            executor: None,
        }
    }

    /// Create an instance with a DB pool (default Works root).
    #[must_use]
    pub fn with_pool(pool: sqlx::SqlitePool) -> Self {
        Self {
            pool: Some(pool),
            works_root: PathBuf::from("Works"),
            executor: None,
        }
    }

    /// Create an instance with a DB pool and custom Works root (for e2e tests).
    #[must_use]
    pub const fn new_with_root(pool: sqlx::SqlitePool, works_root: PathBuf) -> Self {
        Self {
            pool: Some(pool),
            works_root,
            executor: None,
        }
    }

    /// Attach the workspace executor that carries the Work artifact port.
    #[must_use]
    pub fn with_workspace_executor(mut self, executor: Option<Arc<dyn WorkspaceExecutor>>) -> Self {
        self.executor = executor;
        self
    }
}

impl Default for EssayProjectScaffold {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Capability for EssayProjectScaffold {
    fn name(&self) -> &'static str {
        "essay.project_scaffold"
    }
    fn input_schema(&self) -> &'static str {
        nexus_preset::capability_catalog::ESSAY_PROJECT_SCAFFOLD_INPUT_SCHEMA
    }
    fn output_schema(&self) -> &'static str {
        r#"{"type":"object","properties":{"scaffold_root":{"type":"string"},"files_created":{"type":"array","items":{"type":"string"}},"dirs_created":{"type":"array","items":{"type":"string"}}},"required":["scaffold_root","files_created","dirs_created"],"additionalProperties":false}"#
    }

    // SAFETY: The run method handles 6 directory/file operations through the
    // Work artifact port; the length is inherent to the scaffold batch.
    #[allow(clippy::too_many_lines)]
    async fn run(&self, input: Value) -> Result<Value, CapabilityError> {
        let identity = TrustedRunIdentity::from_input(&input);
        let inp: ScaffoldInput = serde_json::from_value(input).map_err(|e| {
            CapabilityError::InputInvalid(format!("essay.project_scaffold input: {e}"))
        })?;

        let work_ref = validate_work_ref(&inp.work_ref)?;

        info!(
            work_id = %inp.work_id,
            work_ref = %work_ref,
            world_id = ?inp.world_id,
            "essay.project_scaffold: start"
        );

        let title = inp.title.clone();
        let work_id_for_fs = inp.work_id.clone();
        let executor = require_executor(self.executor.as_ref())?;
        let recording = executor.records_work_artifacts();
        let trusted_holder = resolve_schedule_holder(identity, executor).await;
        let (workspace_root, resolved_works) = resolve_works_dirs(executor, &self.works_root)?;
        let work_dir = resolved_works.join(&work_ref);

        let mut claim = claim_work_ref_with_recording(
            self.pool.as_ref(),
            &inp.creator_id,
            &inp.work_id,
            Some(&work_ref),
            recording,
        )
        .await?;

        let result: Result<(Vec<String>, Vec<String>), CapabilityError> = async {
            let mut tx = ScaffoldBatch::new(recording);

            let outlines_dir = work_dir.join("Outlines");
            let drafts_dir = work_dir.join("Drafts");
            let logs_dir = work_dir.join("Logs");
            let logs_write_dir = logs_dir.join("write");
            let logs_review_dir = logs_dir.join("review");

            let dirs = [
                &work_dir,
                &outlines_dir,
                &drafts_dir,
                &logs_dir,
                &logs_write_dir,
                &logs_review_dir,
            ];
            // Every path this run will create must resolve inside the Work: a
            // symlinked Work root or fixed child is refused here, before the
            // first `create_dir`, through the run's awaited rollback path.
            for dir in dirs {
                executor.validate_work_boundary(&work_dir, dir).await?;
            }
            for dir in dirs {
                tx.create_dir(dir)?;
            }

            let readme_content = format!(
                "# {title}\n\nEssay project.\n\n- **Work ID**: {work_id_for_fs}\n- **Profile**: essay\n",
            );
            tx.write_file(&workspace_root, &work_ref, Path::new("README.md"), &readme_content)?;

            let outline_content = format!(
                "---\ntitle: {title}\nstatus: outline\n---\n\n# Thesis\n\n# Audience\n\n# Structure\n\n1. Opening hook\n2. Core argument\n3. Supporting evidence\n4. Counterpoint / nuance\n5. Ending takeaway\n",
            );
            tx.write_file(
                &workspace_root,
                &work_ref,
                Path::new("Outlines/outline.md"),
                &outline_content,
            )?;

            let draft_content = format!(
                "---\ntitle: {title}\nstatus: draft\nword_count: 0\n---\n\n# {title}\n\nWrite your essay here.\n",
            );
            tx.write_file(
                &workspace_root,
                &work_ref,
                Path::new("Drafts/draft.md"),
                &draft_content,
            )?;

            // One flush for the whole scaffold: the port resolves the Work and
            // takes its runtime lock once, before the identity is published.
            tx.flush(executor, &workspace_root, &work_ref, trusted_holder.as_deref())
                .await?;

            publish_work_identity_with_recording(
                self.pool.as_ref(),
                &inp.creator_id,
                &inp.work_id,
                "essay",
                &work_ref,
                recording,
            )
            .await?;

            let files_created: Vec<String> = tx
                .created_files
                .iter()
                .chain(tx.overwritten_files.iter().map(|(p, _)| p))
                .map(|p| p.strip_prefix(&work_dir).unwrap_or(p).display().to_string())
                .collect();
            let dirs_created: Vec<String> = tx
                .created_dirs
                .iter()
                .map(|d| d.strip_prefix(&work_dir).unwrap_or(d).display().to_string())
                .collect();

            tx.commit();
            Ok((files_created, dirs_created))
        }
        .await;

        let (files_created, dirs_created) = match result {
            Ok(created) => created,
            Err(err) => {
                if let Err(restore_err) = claim.restore().await {
                    tracing::warn!(
                        work_id = %inp.work_id,
                        error = %restore_err,
                        "essay.project_scaffold: restore prior work_ref failed"
                    );
                }
                return Err(err);
            }
        };
        claim.disarm();

        let output = ScaffoldOutput {
            scaffold_root: work_dir.display().to_string(),
            files_created,
            dirs_created,
        };

        info!(
            work_id = %inp.work_id,
            files = ?output.files_created,
            "essay.project_scaffold: done"
        );

        serde_json::to_value(output)
            .map_err(|e| CapabilityError::Internal(format!("essay.project_scaffold output: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::super::work_commit::test_support::{
        pool_with_work, stored_identity, BatchProbeExecutor, RecordingExecutor,
    };
    use super::*;
    use crate::WorkArtifactBatchProgress;
    use std::collections::BTreeMap;

    /// Capability over a temp `Works/` root with a recording executor.
    fn cap_with_root(works_root: PathBuf) -> EssayProjectScaffold {
        let executor: Arc<dyn WorkspaceExecutor> =
            RecordingExecutor::at(works_root.parent().expect("works root has a parent"));
        EssayProjectScaffold {
            pool: None,
            works_root,
            executor: Some(executor),
        }
    }

    /// Every entry below `root` and the bytes it holds (`None` for a directory).
    fn tree_snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut snapshot = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    snapshot.insert(path.clone(), None);
                    pending.push(path);
                } else {
                    snapshot.insert(path.clone(), std::fs::read(&path).ok());
                }
            }
        }
        snapshot
    }

    /// A dry-run executor: reports recording and lands no bytes. `fail_on`
    /// reproduces the port refusing one later artifact.
    struct DryRunExecutor {
        workspace_root: PathBuf,
        fail_on: Option<&'static str>,
    }

    impl DryRunExecutor {
        fn at(workspace_root: PathBuf) -> Self {
            Self {
                workspace_root,
                fail_on: None,
            }
        }

        fn refusing_at(workspace_root: PathBuf, rel_child: &'static str) -> Self {
            Self {
                workspace_root,
                fail_on: Some(rel_child),
            }
        }
    }

    #[async_trait]
    impl WorkspaceExecutor for DryRunExecutor {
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

        fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
            Ok(self.workspace_root.clone())
        }

        fn records_work_artifacts(&self) -> bool {
            true
        }

        async fn commit_work_artifact(
            &self,
            input: nexus_contracts::local::orchestration::WorkArtifactCommitInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkArtifactCommitOutput, CapabilityError>
        {
            if self.fail_on == Some(input.rel_child.as_str()) {
                return Err(CapabilityError::Forbidden(format!(
                    "work '{}' has no works row in the active workspace",
                    input.work_ref
                )));
            }
            Ok(nexus_contracts::local::orchestration::WorkArtifactCommitOutput { committed: true })
        }
    }

    #[test]
    fn essay_capability_name() {
        let cap = EssayProjectScaffold::new();
        assert_eq!(cap.name(), "essay.project_scaffold");
    }

    #[test]
    fn scaffold_transaction_rollback_cleans_up_created_files() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let work_dir = root.join("rollback-test-essay");
        std::fs::create_dir_all(&work_dir).expect("mkdir");

        let file_path = work_dir.join("test.txt");
        std::fs::write(&file_path, "data").expect("write");
        let sub_dir = work_dir.join("subdir");
        std::fs::create_dir_all(&sub_dir).expect("mkdir subdir");

        let mut tx = ScaffoldBatch::new(false);
        tx.created_files.push(file_path.clone());
        tx.created_dirs.push(sub_dir.clone());

        drop(tx);

        assert!(
            !file_path.exists(),
            "created file should be removed by rollback"
        );
        assert!(
            !sub_dir.exists(),
            "created subdir should be removed by rollback"
        );
        assert!(
            work_dir.exists(),
            "pre-existing work_dir should survive rollback"
        );
    }

    #[test]
    fn scaffold_transaction_commit_no_rollback() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let work_dir = root.join("commit-test-essay");
        std::fs::create_dir_all(&work_dir).expect("mkdir");

        let file_path = work_dir.join("keep.txt");
        std::fs::write(&file_path, "keep").expect("write");

        let mut tx = ScaffoldBatch::new(false);
        tx.created_files.push(file_path.clone());
        tx.created_dirs.push(work_dir);
        tx.commit();

        drop(tx);

        assert!(file_path.exists(), "file should remain after commit");
    }

    #[tokio::test]
    async fn rollback_preserves_pre_existing_user_content() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let work_dir = root.join("essay-user-data-survival");
        std::fs::create_dir_all(&work_dir).expect("mkdir");

        let readme_path = work_dir.join("README.md");
        let user_content = "# My Essay\n\nPersonal notes.\n";
        std::fs::write(&readme_path, user_content).expect("write user README");

        let executor = RecordingExecutor::new();
        let mut tx = ScaffoldBatch::new(false);
        tx.create_dir(&work_dir).unwrap();
        let scaffold_content = "# Overwritten\n\nScaffold template.\n";
        tx.write_file(
            tmp.path(),
            "essay-user-data-survival",
            Path::new("README.md"),
            scaffold_content,
        )
        .expect("stage scaffold README");
        tx.flush(
            executor.as_ref(),
            tmp.path(),
            "essay-user-data-survival",
            None,
        )
        .await
        .expect("flush the staged README over the user file");
        assert_eq!(
            std::fs::read_to_string(&readme_path).expect("read flushed README"),
            scaffold_content,
            "the flush lands the staged bytes before rollback"
        );

        drop(tx);

        let restored = std::fs::read_to_string(&readme_path).expect("read restored README");
        assert_eq!(
            restored, user_content,
            "rollback must restore pre-existing user-authored file content"
        );
        assert!(!restored.contains("Overwritten"));
    }

    #[tokio::test]
    async fn essay_scaffold_rejects_path_traversal_in_work_ref() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = cap_with_root(root.clone());

        let input = serde_json::json!({
            "creator_id": "attacker",
            "work_id": "wrk_essay_traversal",
            "work_ref": "../etc/passwd",
            "title": "Path Traversal",
        });

        let result = cap.run(input).await;
        assert!(
            result.is_err(),
            "essay scaffold must reject path traversal in work_ref"
        );
        let err_msg = format!("{}", result.unwrap_err());
        assert!(
            err_msg.contains("path-traversal")
                || err_msg.contains("contains invalid character")
                || err_msg.contains("must start with [a-z0-9]"),
            "error must mention traversal/invalid path, got: {err_msg}"
        );
    }

    #[test]
    fn crash_mid_transaction_leaves_no_half_written_file() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let work_dir = root.join("essay-crash-test");
        std::fs::create_dir_all(&work_dir).expect("mkdir");

        let final_path = work_dir.join("template.md");
        let tmp_path = final_path.with_extension("tmp");
        std::fs::write(&tmp_path, "partial content").expect("write temp");

        let mut tx = ScaffoldBatch::new(false);
        tx.temp_files.push(tmp_path.clone());

        drop(tx);

        assert!(
            !tmp_path.exists(),
            "temp file must be cleaned up on rollback"
        );
        assert!(!final_path.exists(), "final path must not exist");
    }

    /// A refusal returned while a publication is already in flight settles before
    /// rollback, so every observed landed artifact is undone and the late writer
    /// cannot publish again.
    #[allow(clippy::too_many_lines)] // one inline double plus its scenario
    #[tokio::test]
    async fn refusal_settles_an_in_flight_publication_before_rollback() {
        use crate::WorkArtifactBatchError;
        use nexus_contracts::local::orchestration::{
            WorkArtifactCommitInput, WorkArtifactCommitOutput,
        };
        use tempfile::TempDir;

        /// A custom executor that publishes the first artifact directly on the
        /// receipt, then returns a refusal that reports a zero prefix.
        struct LatePublicationRefusal {
            root: PathBuf,
            receipt: Arc<std::sync::Mutex<Option<WorkArtifactBatchProgress>>>,
        }

        #[async_trait::async_trait]
        impl WorkspaceExecutor for LatePublicationRefusal {
            fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
                Ok(self.root.clone())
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

            async fn commit_work_artifact(
                &self,
                _input: WorkArtifactCommitInput,
            ) -> Result<WorkArtifactCommitOutput, CapabilityError> {
                Err(CapabilityError::WorkerUnavailable)
            }

            async fn commit_work_artifact_batch(
                &self,
                batch: crate::WorkArtifactBatchInput,
            ) -> Result<usize, WorkArtifactBatchError> {
                let progress = batch.progress.clone();
                let target = Path::new(&batch.workspace_root)
                    .join("Works")
                    .join(&batch.work_ref)
                    .join("README.md");
                progress
                    .publish(
                        || {
                            if let Some(parent) = target.parent() {
                                std::fs::create_dir_all(parent).expect("target parent");
                            }
                            std::fs::write(&target, "late publication\n").expect("late write");
                            ((), true)
                        },
                        || {},
                    )
                    .expect("the batch is not cancelled yet");
                *self.receipt.lock().expect("receipt") = Some(progress);
                Err(WorkArtifactBatchError {
                    landed: 0,
                    error: CapabilityError::Forbidden("injected refusal".into()),
                })
            }
        }

        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("workspace dir");
        let work_ref = "essay-settle";
        let work_dir = root.join("Works").join(work_ref);
        let receipt = Arc::new(std::sync::Mutex::new(None));
        let executor: Arc<dyn WorkspaceExecutor> = Arc::new(LatePublicationRefusal {
            root: root.clone(),
            receipt: Arc::clone(&receipt),
        });
        let cap = EssayProjectScaffold {
            pool: None,
            works_root: root.join("Works"),
            executor: Some(executor),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_essay_settle",
                "work_ref": work_ref,
                "title": "Settle Essay",
            }))
            .await
            .expect_err("the injected refusal fails the scaffold");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the refusal to propagate, got: {err}"
        );

        assert!(
            !work_dir.join("README.md").exists(),
            "the observed publication is rolled back even though the refusal reported zero"
        );
        assert!(
            !work_dir.join("Drafts").exists(),
            "directories this run created are removed"
        );

        let progress = receipt
            .lock()
            .expect("receipt")
            .clone()
            .expect("the batch handed its receipt over");
        assert!(
            progress.is_cancelled(),
            "the flush cancelled the receipt before arming rollback"
        );
        let published = std::cell::Cell::new(false);
        assert!(
            progress
                .publish(
                    || {
                        published.set(true);
                        ((), true)
                    },
                    || {},
                )
                .is_err(),
            "a later publication is refused"
        );
        assert!(!published.get(), "the later publication never runs");
    }

    /// A custom executor that publishes and confirms the first artifact, then
    /// holds the landed gate with a second publication past the settlement
    /// deadline before refusing with an unrecorded count.
    struct ConfirmedPrefixThenHold {
        root: PathBuf,
        release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        held: Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>>,
        receipt: Arc<std::sync::Mutex<Option<WorkArtifactBatchProgress>>>,
    }

    #[async_trait::async_trait]
    impl WorkspaceExecutor for ConfirmedPrefixThenHold {
        fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
            Ok(self.root.clone())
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

        async fn commit_work_artifact(
            &self,
            _input: nexus_contracts::local::orchestration::WorkArtifactCommitInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkArtifactCommitOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit_work_artifact_batch(
            &self,
            batch: crate::WorkArtifactBatchInput,
        ) -> Result<usize, crate::WorkArtifactBatchError> {
            let progress = batch.progress.clone();
            let work_dir = Path::new(&batch.workspace_root)
                .join("Works")
                .join(&batch.work_ref);
            progress
                .publish(
                    || {
                        std::fs::create_dir_all(&work_dir).expect("work dir");
                        std::fs::write(work_dir.join("README.md"), "confirmed prefix\n")
                            .expect("first artifact");
                        ((), true)
                    },
                    || {},
                )
                .expect("the first publication is not cancelled yet");
            let release = self
                .release
                .lock()
                .expect("release receiver")
                .take()
                .expect("one release receiver");
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let holder = progress.clone();
            let held = std::thread::spawn(move || {
                let _ = holder.publish(
                    || {
                        let _ = entered_tx.send(());
                        let _ = release.recv_timeout(std::time::Duration::from_secs(10));
                        ((), true)
                    },
                    || {},
                );
            });
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("the second publication holds the gate");
            *self.held.lock().expect("held handle") = Some(held);
            *self.receipt.lock().expect("receipt") = Some(progress);
            // The refusal loses the prefix count: only the receipt's confirmed
            // landing can keep the first artifact in rollback.
            Err(crate::WorkArtifactBatchError {
                landed: 0,
                error: CapabilityError::Forbidden("injected after the confirmed prefix".into()),
            })
        }
    }

    /// A gate held past the deadline must not drop the prefix already
    /// confirmed: the first artifact stays in rollback, only the in-flight one
    /// is best-effort.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_held_gate_keeps_the_confirmed_prefix_in_rollback() {
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("workspace dir");
        let work_ref = "essay-confirmed";
        let work_dir = root.join("Works").join(work_ref);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let held = Arc::new(std::sync::Mutex::new(None));
        let receipt = Arc::new(std::sync::Mutex::new(None));
        let executor: Arc<dyn WorkspaceExecutor> = Arc::new(ConfirmedPrefixThenHold {
            root: root.clone(),
            release: std::sync::Mutex::new(Some(release_rx)),
            held: Arc::clone(&held),
            receipt: Arc::clone(&receipt),
        });
        let cap = EssayProjectScaffold {
            pool: None,
            works_root: root.join("Works"),
            executor: Some(executor),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_essay_confirmed",
                "work_ref": work_ref,
                "title": "Confirmed Essay",
            }))
            .await
            .expect_err("the injected refusal fails the scaffold");
        assert!(matches!(err, CapabilityError::Forbidden(_)));
        assert!(
            !work_dir.join("README.md").exists(),
            "the confirmed first artifact is rolled back even though the gate was held"
        );

        release_tx.send(()).expect("release the held publication");
        held.lock()
            .expect("held handle")
            .take()
            .expect("the held publication")
            .join()
            .expect("join the held publication");

        let progress = receipt
            .lock()
            .expect("receipt")
            .clone()
            .expect("the batch handed its receipt over");
        assert!(progress.is_cancelled(), "the flush cancelled the receipt");
        let published = std::cell::Cell::new(false);
        assert!(
            progress
                .publish(
                    || {
                        published.set(true);
                        ((), true)
                    },
                    || {},
                )
                .is_err(),
            "a new publication is refused"
        );
        assert!(!published.get(), "the new publication never runs");
    }

    #[tokio::test]
    async fn scaffold_creates_directory_tree() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let executor = RecordingExecutor::at(tmp.path());
        let cap = EssayProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(executor.clone()),
        };

        let input = serde_json::json!({
            "creator_id": "creator_test",
            "work_id": "wrk_essay_test",
            "work_ref": "test-essay",
            "title": "Test Essay",
        });

        let out = cap.run(input).await.expect("scaffold should succeed");
        let scaffold = out["scaffold_root"].as_str().expect("scaffold_root");
        let scaffold_path = std::path::Path::new(scaffold);

        let committed: Vec<String> = executor
            .commits()
            .into_iter()
            .map(|c| c.rel_child)
            .collect();
        assert_eq!(
            committed,
            vec!["README.md", "Outlines/outline.md", "Drafts/draft.md"],
            "each forward write must go through the executor"
        );

        assert!(scaffold_path.join("Outlines").is_dir());
        assert!(scaffold_path.join("Drafts").is_dir());
        assert!(scaffold_path.join("Logs").is_dir());
        assert!(scaffold_path.join("Logs/write").is_dir());
        assert!(scaffold_path.join("Logs/review").is_dir());

        assert!(scaffold_path.join("README.md").is_file());
        assert!(scaffold_path.join("Outlines/outline.md").is_file());
        assert!(scaffold_path.join("Drafts/draft.md").is_file());

        let outline_content =
            std::fs::read_to_string(scaffold_path.join("Outlines/outline.md")).unwrap();
        assert!(outline_content.contains("status: outline"));
        assert!(outline_content.contains("# Thesis"));

        let draft_content = std::fs::read_to_string(scaffold_path.join("Drafts/draft.md")).unwrap();
        assert!(draft_content.contains("status: draft"));
        assert!(draft_content.contains("word_count: 0"));
    }

    /// A README another writer creates between staging and the flush is
    /// refused, keeps its bytes, and is not deleted by rollback.
    #[tokio::test]
    async fn a_late_created_readme_is_refused_and_preserved() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let executor =
            BatchProbeExecutor::late_creating(tmp.path(), "README.md", "# another writer\n");
        let cap = EssayProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(executor),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_essay_late",
                "work_ref": "late-essay",
                "title": "Late Essay",
            }))
            .await
            .expect_err("the late-created README must be refused");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the target-exists refusal, got: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("late-essay/README.md")).expect("read README"),
            "# another writer\n",
            "the late writer's bytes survive the refused scaffold"
        );
    }

    #[tokio::test]
    async fn recording_run_leaves_the_works_tree_identical() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = EssayProjectScaffold {
            pool: None,
            works_root: root,
            executor: Some(Arc::new(DryRunExecutor::at(tmp.path().to_path_buf()))),
        };

        std::fs::write(tmp.path().join("sentinel.txt"), "pre-existing\n").expect("sentinel entry");
        let before = tree_snapshot(tmp.path());
        assert!(!before.is_empty(), "the snapshot must see the seeded entry");
        let out = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_essay_recording",
                "work_ref": "recording-essay",
                "title": "Recording Essay",
            }))
            .await
            .expect("a recording run must succeed");

        assert_eq!(
            before,
            tree_snapshot(tmp.path()),
            "a recording run must leave the whole Works tree untouched"
        );
        assert_eq!(out["dirs_created"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn recording_run_leaves_the_works_row_untouched() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let pool = pool_with_work(
            tmp.path(),
            "wrk_essay_dry",
            "creator_test",
            Some("kept-ref"),
            Some("novel"),
        )
        .await;
        let cap = EssayProjectScaffold {
            pool: Some(pool.clone()),
            works_root: root.clone(),
            executor: Some(Arc::new(DryRunExecutor::at(tmp.path().to_path_buf()))),
        };

        std::fs::create_dir_all(&root).expect("works root");
        std::fs::write(root.join("sentinel.txt"), "pre-existing\n").expect("sentinel entry");
        let before_tree = tree_snapshot(&root);
        assert!(
            !before_tree.is_empty(),
            "the snapshot must see the seeded entry"
        );
        let out = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_essay_dry",
                "work_ref": "recording-essay",
                "title": "Recording Essay",
            }))
            .await
            .expect("a recording run must succeed against a real works row");

        assert_eq!(
            stored_identity(&pool, "wrk_essay_dry").await,
            (Some("kept-ref".to_string()), Some("novel".to_string())),
            "a recording run must neither claim nor publish the works row"
        );
        assert!(
            !root.join("recording-essay").exists(),
            "a recording run must not create Works/<work_ref>"
        );
        assert_eq!(
            before_tree,
            tree_snapshot(&root),
            "a recording run must leave the seeded Works tree as it found it"
        );
        assert_eq!(
            out["files_created"],
            serde_json::json!([]),
            "a recording run creates no files to report"
        );
        assert_eq!(out["dirs_created"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn failed_recording_run_leaves_no_works_row_or_tree_side_effect() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let pool =
            pool_with_work(tmp.path(), "wrk_essay_dry_fail", "creator_test", None, None).await;
        let cap = EssayProjectScaffold {
            pool: Some(pool.clone()),
            works_root: root.clone(),
            executor: Some(Arc::new(DryRunExecutor::refusing_at(
                tmp.path().to_path_buf(),
                "Drafts/draft.md",
            ))),
        };

        std::fs::create_dir_all(&root).expect("works root");
        std::fs::write(root.join("sentinel.txt"), "pre-existing\n").expect("sentinel entry");
        let before_tree = tree_snapshot(&root);
        let before_row = stored_identity(&pool, "wrk_essay_dry_fail").await;
        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_essay_dry_fail",
                "work_ref": "recording-essay-fail",
                "title": "Recording Essay Fail",
            }))
            .await
            .expect_err("a refused later artifact must fail the dry run");

        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the port refusal to propagate, got: {err}"
        );
        assert_eq!(
            before_row,
            stored_identity(&pool, "wrk_essay_dry_fail").await,
            "a failed dry run must not write the works row"
        );
        assert!(
            !root.join("recording-essay-fail").exists(),
            "a failed dry run must not create Works/<work_ref>"
        );
        assert_eq!(
            before_tree,
            tree_snapshot(&root),
            "a failed dry run must leave the seeded Works tree untouched"
        );
    }

    #[tokio::test]
    async fn recording_run_still_refuses_an_occupied_directory_path() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let link = root
            .join("recording-essay-occupied")
            .join("Logs")
            .join("write");
        std::fs::create_dir_all(link.parent().expect("link has a parent")).expect("mkdir");
        std::os::unix::fs::symlink(tmp.path().join("absent-essay-dry-target"), &link)
            .expect("symlink");
        let cap = EssayProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(Arc::new(DryRunExecutor::at(tmp.path().to_path_buf()))),
        };

        let before_tree = tree_snapshot(&root);
        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_essay_dry_occupied",
                "work_ref": "recording-essay-occupied",
                "title": "Recording Essay Occupied",
            }))
            .await
            .expect_err("a recording run must still refuse an occupied directory path");

        assert!(
            matches!(err, CapabilityError::Internal(_)),
            "expected the occupied-directory refusal, got: {err}"
        );
        assert_eq!(
            before_tree,
            tree_snapshot(&root),
            "the refusal must leave the tree untouched"
        );
    }

    #[tokio::test]
    async fn scaffold_rejects_invalid_input() {
        let cap = EssayProjectScaffold::new();
        let result = cap.run(serde_json::json!({})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn scaffold_refuses_without_workspace_executor() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = EssayProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: None,
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_nowire",
                "work_ref": "no-executor-essay",
                "title": "No Executor",
            }))
            .await
            .expect_err("a Work byte write without the port must refuse");

        assert!(
            matches!(err, CapabilityError::WorkerUnavailable),
            "expected WorkerUnavailable, got: {err}"
        );
        assert!(
            !root.join("no-executor-essay").exists(),
            "no directory may be created before the port is available"
        );
    }

    #[tokio::test]
    async fn scaffold_rolls_back_when_port_refuses_a_later_file() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let executor = RecordingExecutor::refusing_at(tmp.path(), "Drafts/draft.md");
        let cap = EssayProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(executor.clone()),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_rollback",
                "work_ref": "rollback-essay",
                "title": "Rollback Essay",
            }))
            .await
            .expect_err("missing work row must refuse the write");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the port refusal to propagate, got: {err}"
        );

        let work_dir = root.join("rollback-essay");
        assert!(
            !work_dir.join("README.md").exists(),
            "rollback must remove the file committed before the refusal"
        );
        assert!(
            !work_dir.join("Outlines/outline.md").exists(),
            "rollback must remove every file this run created"
        );
    }

    #[tokio::test]
    async fn scaffold_keeps_a_preexisting_dangling_symlink_on_rollback() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let link = root.join("essay-symlink").join("README.md");
        std::fs::create_dir_all(link.parent().expect("link has a parent")).expect("mkdir");
        std::os::unix::fs::symlink(tmp.path().join("absent-essay-target.md"), &link)
            .expect("symlink");
        let executor = RecordingExecutor::refusing_at(tmp.path(), "Drafts/draft.md");
        let cap = EssayProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(executor),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_essay_symlink",
                "work_ref": "essay-symlink",
                "title": "Essay Symlink",
            }))
            .await
            .expect_err("a dangling link must refuse to be read as an original");
        assert!(
            matches!(err, CapabilityError::Internal(_)),
            "expected the original read to fail, got: {err}"
        );

        assert!(
            std::fs::symlink_metadata(&link).is_ok(),
            "rollback unlinked a symlink this run never created"
        );
        assert!(
            std::fs::symlink_metadata(tmp.path().join("absent-essay-target.md")).is_err(),
            "the run wrote through the user's dangling link"
        );
    }

    #[tokio::test]
    async fn scaffold_refuses_a_dangling_symlink_at_a_directory_path() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let link = root.join("essay-dir-symlink").join("Logs").join("write");
        std::fs::create_dir_all(link.parent().expect("link has a parent")).expect("mkdir");
        std::os::unix::fs::symlink(tmp.path().join("absent-essay-dir-target"), &link)
            .expect("symlink");
        let cap = EssayProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(RecordingExecutor::at(tmp.path())),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_essay_dir_symlink",
                "work_ref": "essay-dir-symlink",
                "title": "Essay Dir Symlink",
            }))
            .await
            .expect_err(
                "an occupied non-directory must refuse the scaffold instead of reporting success",
            );
        assert!(
            matches!(err, CapabilityError::Internal(_)),
            "expected the occupied-directory refusal, got: {err}"
        );
        assert!(
            std::fs::symlink_metadata(&link).is_ok(),
            "rollback unlinked a symlink this run never created"
        );
        assert!(
            std::fs::symlink_metadata(tmp.path().join("absent-essay-dir-target")).is_err(),
            "the run created the dangling link's target"
        );
    }
}
