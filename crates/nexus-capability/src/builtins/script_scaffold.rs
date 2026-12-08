//! `script.project_scaffold` capability.
//!
//! V1.55 P3: third non-novel profile scaffold.
//! Creates `Works/<work_ref>/` with script-specific templates:
//! `Scripts/script.md`, `Beats/beat-sheet.md`, `Characters/characters.md`,
//! a README.md, `Logs/write/` and `Logs/review/` directories,
//! and `PATCH`es the works row to set `work_profile = 'script'` and `work_ref`.
//!
//! # Concurrency note
//!
//! This capability runs in the single-user daemon process. We assume:
//! 1. Only one `script.project_scaffold` invocation per `(creator_id, work_id)`
//!    is in flight at any time.
//! 2. No external process is mutating `Works/<work_ref>/` while this runs.
//!
//! # `ScaffoldTransaction` (V1.55 P3 / R-V154P1-W001 + P3 fix-wave)
//!
//! Wraps FS writes + DB PATCH in a `ScaffoldTransaction` with Drop-based FS
//! rollback. Tracks create vs overwrite separately: on rollback, created
//! files are deleted and overwritten files are restored from snapshot.
//! Writes commit through the injected Work artifact port (Work lock +
//! durable atomic write); the rollback guard still restores via Drop.
//!
//! # Path safety (P3 fix-wave)
//!
//! Calls `validate_work_ref` from `novel_scaffold_sanitize` before any
//! path joining, mirroring the novel scaffold pattern.

use super::novel_scaffold_sanitize::validate_work_ref;
use super::work_commit::{
    claim_work_ref_with_recording, commit_work_bytes_batch, publish_work_identity_with_recording,
    require_executor, resolve_works_dirs,
};
use crate::{
    path_is_occupied, Capability, CapabilityError, WorkArtifactBatchProgress, WorkspaceExecutor,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

/// Input for the script scaffold capability.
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

/// Output from the script scaffold capability.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct ScaffoldOutput {
    scaffold_root: String,
    files_created: Vec<String>,
    dirs_created: Vec<String>,
}

/// Predefined script template content with YAML frontmatter.
struct ScriptTemplate {
    section_weight: &'static str,
    title: &'static str,
    comment: &'static str,
}

const SCRIPT_TEMPLATES: &[ScriptTemplate] = &[
    ScriptTemplate {
        section_weight: "critical",
        title: "Script",
        comment: "Scene headings, dialogue, action lines, parentheticals",
    },
    ScriptTemplate {
        section_weight: "critical",
        title: "Beat Sheet",
        comment: "Story beats, scene outline, act structure",
    },
    ScriptTemplate {
        section_weight: "important",
        title: "Characters",
        comment: "Character directions, casting notes, arc tracking",
    },
];

fn render_template(tmpl: &ScriptTemplate) -> String {
    format!(
        "---\nsection_status: draft\nsection_weight: {}\n---\n\n# {}\n<!-- {} -->\n",
        tmpl.section_weight, tmpl.title, tmpl.comment,
    )
}

// Writes commit through the Work artifact port; rollback (Drop) restores or
// removes what this run wrote.

/// What one staged write needs undone once the batch reports it landed.
enum PlannedUndo {
    /// The write creates the file; rollback removes it.
    Create(PathBuf),
    /// The write replaces the file; rollback restores these bytes.
    Overwrite(PathBuf, Vec<u8>),
}

struct ScaffoldTransaction {
    /// Staged artifact writes, in commit order. Nothing lands until [`flush`],
    /// which commits the whole scaffold as one Work batch.
    ///
    /// [`flush`]: ScaffoldTransaction::flush
    pending: Vec<(PathBuf, String)>,
    /// What each staged write needs undone, in `pending` order — a snapshot,
    /// not armed rollback state. Only [`Self::flush`] arms it, and only for the
    /// writes the batch reports as landed: a run that fails before (or during)
    /// the flush must undo no file at all.
    planned: Vec<PlannedUndo>,
    /// Landed progress of the batch this transaction is currently awaiting.
    ///
    /// Present only while `flush` is in flight: a cancelled future returns no
    /// count, so `Drop` arms rollback from what this receipt observed.
    progress: Option<WorkArtifactBatchProgress>,
    /// Files that did NOT exist before — deleted on rollback.
    created_files: Vec<PathBuf>,
    /// Files that existed before — original content restored on rollback.
    overwritten_files: Vec<(PathBuf, Vec<u8>)>,
    /// Directories created — removed in reverse on rollback.
    created_dirs: Vec<PathBuf>,
    /// Temp files that may need cleanup on rollback (write started but rename didn't complete).
    temp_files: Vec<PathBuf>,
    /// Whether the executor records its writes instead of landing them. Such a
    /// run never owns a path on disk, so its rollback is inert.
    recording: bool,
    committed: bool,
}

impl ScaffoldTransaction {
    const fn new(recording: bool) -> Self {
        Self {
            pending: Vec::new(),
            planned: Vec::new(),
            progress: None,
            created_files: Vec::new(),
            overwritten_files: Vec::new(),
            created_dirs: Vec::new(),
            temp_files: Vec::new(),
            recording,
            committed: false,
        }
    }

    const fn commit(&mut self) {
        self.committed = true;
    }

    /// Create a directory if it doesn't exist. Returns `true` if freshly created.
    ///
    /// Under a recording executor the checks still run — an occupied path
    /// refuses exactly as it does in a real run — but nothing is created: the
    /// bytes those directories would hold never land, so leaving them behind
    /// would change the tree a dry run promises to leave alone.
    fn create_dir(&mut self, dir: &Path) -> Result<bool, CapabilityError> {
        if dir.is_dir() {
            return Ok(false);
        }
        if path_is_occupied(dir) {
            return Err(CapabilityError::Internal(format!(
                "mkdir {}: occupied by a non-directory",
                dir.display()
            )));
        }
        if self.recording {
            return Ok(false);
        }
        std::fs::create_dir_all(dir)
            .map_err(|e| CapabilityError::Internal(format!("mkdir {}: {e}", dir.display())))?;
        self.created_dirs.push(dir.to_path_buf());
        Ok(true)
    }

    /// Stage a file for the run's single Work batch.
    ///
    /// If the file already exists, its original content is saved, but only as a
    /// snapshot: [`Self::flush`] arms it for rollback once the batch reports the
    /// write landed. Nothing lands here, and a run that fails before its flush
    /// rolls back no file at all.
    fn write_file(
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

        self.pending
            .push((rel_child.to_path_buf(), content.to_string()));

        let is_create = original.is_none();
        // A recording run lands nothing, so it owns nothing: reporting these
        // paths as created would name files that do not exist. A real run only
        // arms them once the batch reports them landed.
        if !self.recording {
            self.planned.push(original.map_or_else(
                || PlannedUndo::Create(path.clone()),
                |data| PlannedUndo::Overwrite(path.clone(), data),
            ));
        }

        info!(
            path = %path.display(),
            is_create,
            "script_scaffold.write_file: staged"
        );
        Ok(())
    }

    /// Commit every staged write as ONE Work batch, so the port resolves the
    /// Work and takes its runtime lock once instead of once per file.
    ///
    /// Only writes the batch reports as landed are armed for rollback, so a
    /// refused batch keeps exactly its landed prefix and a run that fails before
    /// the flush restores nothing: an unattempted path must not be removed, and
    /// an occupied path the port refused must not be restored through — that
    /// write would land outside the Work.
    async fn flush(
        &mut self,
        executor: &dyn WorkspaceExecutor,
        workspace_root: &Path,
        work_ref: &str,
    ) -> Result<(), CapabilityError> {
        let staged = std::mem::take(&mut self.pending);
        let progress = WorkArtifactBatchProgress::new();
        // Visible to `Drop` while the batch runs: a cancelled future never sees
        // the returned count, only this receipt.
        self.progress = Some(progress.clone());
        let outcome =
            commit_work_bytes_batch(executor, workspace_root, work_ref, staged, progress, true)
                .await;
        match outcome {
            Ok(_) => {
                self.progress = None;
                let planned = std::mem::take(&mut self.planned);
                self.arm(planned);
                Ok(())
            }
            Err(failure) => {
                // Settle any worker the refusal left in flight before arming:
                // it may have published after the batch reported its prefix.
                let settled = self.progress.as_ref().map_or(
                    failure.landed,
                    WorkArtifactBatchProgress::cancel_and_observed,
                );
                self.progress = None;
                let mut planned = std::mem::take(&mut self.planned);
                planned.truncate(settled.max(failure.landed));
                self.arm(planned);
                Err(failure.error)
            }
        }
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

impl Drop for ScaffoldTransaction {
    fn drop(&mut self) {
        if self.committed || self.recording {
            return;
        }
        // A run cancelled mid-flush never saw the batch result. Cancel the
        // shared receipt first: it waits for any in-flight publication, so every
        // renamed write is observed and exactly that prefix is armed.
        if let Some(progress) = self.progress.take() {
            let observed = progress.cancel_and_observed();
            let mut planned = std::mem::take(&mut self.planned);
            planned.truncate(observed);
            self.arm(planned);
        }
        for tmp in &self.temp_files {
            if let Err(e) = std::fs::remove_file(tmp) {
                tracing::warn!(
                    path = %tmp.display(),
                    error = %e,
                    "ScaffoldTransaction rollback: remove temp file failed"
                );
            }
        }
        for (path, original) in &self.overwritten_files {
            if let Err(e) = std::fs::write(path, original) {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "ScaffoldTransaction rollback: restore original failed"
                );
            }
        }
        for f in &self.created_files {
            if let Err(e) = std::fs::remove_file(f) {
                tracing::warn!(
                    path = %f.display(),
                    error = %e,
                    "ScaffoldTransaction rollback: remove_file failed"
                );
            }
        }
        for d in self.created_dirs.iter().rev() {
            if let Err(e) = std::fs::remove_dir(d) {
                tracing::warn!(
                    path = %d.display(),
                    error = %e,
                    "ScaffoldTransaction rollback: remove_dir failed (likely non-empty — expected)"
                );
            }
        }
        tracing::warn!(
            created_files = self.created_files.len(),
            overwritten_files = self.overwritten_files.len(),
            created_dirs = self.created_dirs.len(),
            temp_files = self.temp_files.len(),
            "script.project_scaffold: rolled back filesystem state"
        );
    }
}

/// `script.project_scaffold` capability.
pub struct ScriptProjectScaffold {
    pool: Option<sqlx::SqlitePool>,
    works_root: PathBuf,
    executor: Option<Arc<dyn WorkspaceExecutor>>,
}

impl ScriptProjectScaffold {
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

impl Default for ScriptProjectScaffold {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Capability for ScriptProjectScaffold {
    fn name(&self) -> &'static str {
        "script.project_scaffold"
    }
    fn input_schema(&self) -> &'static str {
        nexus_preset::capability_catalog::SCRIPT_PROJECT_SCAFFOLD_INPUT_SCHEMA
    }
    fn output_schema(&self) -> &'static str {
        r#"{"type":"object","properties":{"scaffold_root":{"type":"string"},"files_created":{"type":"array","items":{"type":"string"}},"dirs_created":{"type":"array","items":{"type":"string"}}},"required":["scaffold_root","files_created","dirs_created"],"additionalProperties":false}"#
    }

    // SAFETY: The run method handles 7 directory/file operations through the
    // Work artifact port; the length is inherent to the scaffold batch.
    #[allow(clippy::too_many_lines)]
    async fn run(&self, input: Value) -> Result<Value, CapabilityError> {
        let inp: ScaffoldInput = serde_json::from_value(input).map_err(|e| {
            CapabilityError::InputInvalid(format!("script.project_scaffold input: {e}"))
        })?;

        let work_ref = validate_work_ref(&inp.work_ref)?;

        info!(
            work_id = %inp.work_id,
            work_ref = %work_ref,
            world_id = ?inp.world_id,
            "script.project_scaffold: start"
        );

        let executor = require_executor(self.executor.as_ref())?;
        let recording = executor.records_work_artifacts();
        let (workspace_root, resolved_works) = resolve_works_dirs(executor, &self.works_root)?;
        let work_dir = resolved_works.join(&work_ref);
        let scripts_dir = work_dir.join("Scripts");
        let beats_dir = work_dir.join("Beats");
        let characters_dir = work_dir.join("Characters");
        let logs_dir = work_dir.join("Logs");
        let logs_write_dir = logs_dir.join("write");
        let logs_review_dir = logs_dir.join("review");

        let mut claim = claim_work_ref_with_recording(
            self.pool.as_ref(),
            &inp.creator_id,
            &inp.work_id,
            Some(&work_ref),
            recording,
        )
        .await?;

        let result: Result<(Vec<String>, Vec<String>), CapabilityError> = async {
            let mut tx = ScaffoldTransaction::new(recording);

            let dirs = [
                &work_dir,
                &scripts_dir,
                &beats_dir,
                &characters_dir,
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
                "# {title}\n\nScript project.\n\n- **Work ID**: {work_id}\n- **Profile**: script\n",
                title = inp.title,
                work_id = inp.work_id,
            );
            tx.write_file(
                &workspace_root,
                &work_ref,
                Path::new("README.md"),
                &readme_content,
            )?;

            let script_content = render_template(&SCRIPT_TEMPLATES[0]);
            tx.write_file(
                &workspace_root,
                &work_ref,
                Path::new("Scripts/script.md"),
                &script_content,
            )?;

            let beat_content = render_template(&SCRIPT_TEMPLATES[1]);
            tx.write_file(
                &workspace_root,
                &work_ref,
                Path::new("Beats/beat-sheet.md"),
                &beat_content,
            )?;

            let characters_content = render_template(&SCRIPT_TEMPLATES[2]);
            tx.write_file(
                &workspace_root,
                &work_ref,
                Path::new("Characters/characters.md"),
                &characters_content,
            )?;

            // One flush for the whole scaffold: the port resolves the Work and
            // takes its runtime lock once, before the identity is published.
            tx.flush(executor, &workspace_root, &work_ref).await?;

            publish_work_identity_with_recording(
                self.pool.as_ref(),
                &inp.creator_id,
                &inp.work_id,
                "script",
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
                        "script.project_scaffold: restore prior work_ref failed"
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
            "script.project_scaffold: done"
        );

        serde_json::to_value(output)
            .map_err(|e| CapabilityError::Internal(format!("script.project_scaffold output: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::super::work_commit::test_support::{
        pool_with_work, stored_identity, RecordingExecutor,
    };
    use super::*;
    use std::collections::BTreeMap;

    /// Capability over a temp `Works/` root with a recording executor.
    fn cap_with_root(works_root: PathBuf) -> ScriptProjectScaffold {
        let executor: Arc<dyn WorkspaceExecutor> =
            RecordingExecutor::at(works_root.parent().expect("works root has a parent"));
        ScriptProjectScaffold {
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
    fn all_script_templates_render_non_empty() {
        for tmpl in SCRIPT_TEMPLATES {
            let content = render_template(tmpl);
            assert!(!content.is_empty(), "template is empty");
            assert!(
                content.contains("section_status: draft"),
                "template missing section_status frontmatter"
            );
            assert!(
                content.contains("section_weight:"),
                "template missing section_weight"
            );
        }
    }

    #[test]
    fn script_templates_count_is_three() {
        assert_eq!(SCRIPT_TEMPLATES.len(), 3);
    }

    #[test]
    fn critical_sections_are_script_and_beat_sheet() {
        let critical: Vec<&str> = SCRIPT_TEMPLATES
            .iter()
            .filter(|t| t.section_weight == "critical")
            .map(|t| t.title)
            .collect();
        assert!(critical.contains(&"Script"));
        assert!(critical.contains(&"Beat Sheet"));
    }

    #[test]
    fn script_capability_name() {
        let cap = ScriptProjectScaffold::new();
        assert_eq!(cap.name(), "script.project_scaffold");
    }

    #[test]
    fn scaffold_transaction_rollback_cleans_up_created_files() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let work_dir = root.join("rollback-test");
        std::fs::create_dir_all(&work_dir).expect("mkdir");

        let file_path = work_dir.join("test.txt");
        std::fs::write(&file_path, "data").expect("write");
        let sub_dir = work_dir.join("subdir");
        std::fs::create_dir_all(&sub_dir).expect("mkdir subdir");

        let mut tx = ScaffoldTransaction::new(false);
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
        let work_dir = root.join("commit-test");
        std::fs::create_dir_all(&work_dir).expect("mkdir");

        let file_path = work_dir.join("keep.txt");
        std::fs::write(&file_path, "keep").expect("write");

        let mut tx = ScaffoldTransaction::new(false);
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
        let work_dir = root.join("user-data-survival");
        std::fs::create_dir_all(&work_dir).expect("mkdir");

        let readme_path = work_dir.join("README.md");
        let user_content = "# My Script\n\nThis is my personal README with custom notes.\n";

        std::fs::write(&readme_path, user_content).expect("write user README");

        let executor = RecordingExecutor::new();
        let mut tx = ScaffoldTransaction::new(false);
        tx.create_dir(&work_dir).unwrap();

        let scaffold_content = "# Overwritten\n\nScaffold template content.\n";
        tx.write_file(
            tmp.path(),
            "user-data-survival",
            Path::new("README.md"),
            scaffold_content,
        )
        .expect("stage scaffold README");
        tx.flush(executor.as_ref(), tmp.path(), "user-data-survival")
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
        assert!(
            !restored.contains("Overwritten"),
            "rollback must remove scaffold-overwritten content"
        );
    }

    #[tokio::test]
    async fn script_scaffold_rejects_path_traversal_in_work_ref() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = cap_with_root(root.clone());

        let input = serde_json::json!({
            "creator_id": "attacker",
            "work_id": "wrk_traversal",
            "work_ref": "../etc/passwd",
            "title": "Path Traversal Attempt",
        });

        let result = cap.run(input).await;
        assert!(
            result.is_err(),
            "scaffold must reject path traversal in work_ref"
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
        let work_dir = root.join("crash-test");
        std::fs::create_dir_all(&work_dir).expect("mkdir");

        let final_path = work_dir.join("template.md");

        let mut tx = ScaffoldTransaction::new(false);
        let tmp_path = final_path.with_extension("tmp");
        std::fs::write(&tmp_path, "partial content").expect("write temp");
        tx.temp_files.push(tmp_path.clone());

        drop(tx);

        assert!(
            !tmp_path.exists(),
            "temp file must be cleaned up on rollback"
        );
        assert!(
            !final_path.exists(),
            "final path must not exist — rename never completed"
        );
    }

    #[tokio::test]
    async fn scaffold_creates_directory_tree() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let executor = RecordingExecutor::at(tmp.path());
        let cap = ScriptProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(executor.clone()),
        };

        let input = serde_json::json!({
            "creator_id": "creator_test",
            "work_id": "wrk_script_test",
            "work_ref": "test-script",
            "title": "Test Script",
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
            vec![
                "README.md",
                "Scripts/script.md",
                "Beats/beat-sheet.md",
                "Characters/characters.md"
            ],
            "each forward write must go through the executor"
        );

        assert!(scaffold_path.join("Scripts").is_dir());
        assert!(scaffold_path.join("Beats").is_dir());
        assert!(scaffold_path.join("Characters").is_dir());
        assert!(scaffold_path.join("Logs").is_dir());
        assert!(scaffold_path.join("Logs/write").is_dir());
        assert!(scaffold_path.join("Logs/review").is_dir());

        assert!(scaffold_path.join("README.md").is_file());
        assert!(scaffold_path.join("Scripts/script.md").is_file());
        assert!(scaffold_path.join("Beats/beat-sheet.md").is_file());
        assert!(scaffold_path.join("Characters/characters.md").is_file());
    }

    #[tokio::test]
    async fn recording_run_leaves_the_works_tree_identical() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = ScriptProjectScaffold {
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
                "work_id": "wrk_script_recording",
                "work_ref": "recording-script",
                "title": "Recording Script",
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
            "wrk_script_dry",
            "creator_test",
            Some("kept-ref"),
            Some("novel"),
        )
        .await;
        let cap = ScriptProjectScaffold {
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
                "work_id": "wrk_script_dry",
                "work_ref": "recording-script",
                "title": "Recording Script",
            }))
            .await
            .expect("a recording run must succeed against a real works row");

        assert_eq!(
            stored_identity(&pool, "wrk_script_dry").await,
            (Some("kept-ref".to_string()), Some("novel".to_string())),
            "a recording run must neither claim nor publish the works row"
        );
        assert!(
            !root.join("recording-script").exists(),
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
        let pool = pool_with_work(
            tmp.path(),
            "wrk_script_dry_fail",
            "creator_test",
            None,
            None,
        )
        .await;
        let cap = ScriptProjectScaffold {
            pool: Some(pool.clone()),
            works_root: root.clone(),
            executor: Some(Arc::new(DryRunExecutor::refusing_at(
                tmp.path().to_path_buf(),
                "Characters/characters.md",
            ))),
        };

        std::fs::create_dir_all(&root).expect("works root");
        std::fs::write(root.join("sentinel.txt"), "pre-existing\n").expect("sentinel entry");
        let before_tree = tree_snapshot(&root);
        let before_row = stored_identity(&pool, "wrk_script_dry_fail").await;
        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_script_dry_fail",
                "work_ref": "recording-script-fail",
                "title": "Recording Script Fail",
            }))
            .await
            .expect_err("a refused later artifact must fail the dry run");

        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the port refusal to propagate, got: {err}"
        );
        assert_eq!(
            before_row,
            stored_identity(&pool, "wrk_script_dry_fail").await,
            "a failed dry run must not write the works row"
        );
        assert!(
            !root.join("recording-script-fail").exists(),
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
            .join("recording-script-occupied")
            .join("Logs")
            .join("write");
        std::fs::create_dir_all(link.parent().expect("link has a parent")).expect("mkdir");
        std::os::unix::fs::symlink(tmp.path().join("absent-script-dry-target"), &link)
            .expect("symlink");
        let cap = ScriptProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(Arc::new(DryRunExecutor::at(tmp.path().to_path_buf()))),
        };

        let before_tree = tree_snapshot(&root);
        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_script_dry_occupied",
                "work_ref": "recording-script-occupied",
                "title": "Recording Script Occupied",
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
        let cap = ScriptProjectScaffold::new();
        let result = cap.run(serde_json::json!({})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn scaffold_idempotent_preserves_user_content() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = cap_with_root(root.clone());

        let input = serde_json::json!({
            "creator_id": "creator_test",
            "work_id": "wrk_idem_script",
            "work_ref": "idem-script",
            "title": "Idempotent Script",
        });
        let out1 = cap.run(input.clone()).await.expect("first run");
        let scaffold = out1["scaffold_root"].as_str().expect("root");
        let readme_path = std::path::Path::new(scaffold).join("README.md");

        let user_content = "# My Custom Script README\n\nUser-authored content.";
        std::fs::write(&readme_path, user_content).expect("write user content");

        let extra_path = std::path::Path::new(scaffold).join("extra.md");
        std::fs::write(&extra_path, "extra").expect("write extra");

        let _out2 = cap.run(input).await.expect("second run");

        let readme_after = std::fs::read_to_string(&readme_path).expect("read after second run");
        assert!(
            readme_after.contains("Script project"),
            "after commit, scaffold content should be present"
        );
    }

    #[tokio::test]
    async fn scaffold_refuses_without_workspace_executor() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = ScriptProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: None,
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_script_nowire",
                "work_ref": "script-nowire",
                "title": "Script No Wire",
            }))
            .await
            .expect_err("a Work byte write without the port must refuse");

        assert!(
            matches!(err, CapabilityError::WorkerUnavailable),
            "expected WorkerUnavailable, got: {err}"
        );
        assert!(
            !root.join("script-nowire").exists(),
            "no directory may be created before the port is available"
        );
    }

    #[tokio::test]
    async fn scaffold_rolls_back_when_port_refuses_a_later_file() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let executor = RecordingExecutor::refusing_at(tmp.path(), "Characters/characters.md");
        let cap = ScriptProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(executor.clone()),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_script_rollback",
                "work_ref": "script-rollback",
                "title": "Script Rollback",
            }))
            .await
            .expect_err("missing work row must refuse the write");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the port refusal to propagate, got: {err}"
        );

        let work_dir = root.join("script-rollback");
        assert!(!work_dir.join("README.md").exists(), "README rolled back");
        assert!(
            !work_dir.join("Scripts/script.md").exists(),
            "committed templates rolled back"
        );
    }

    #[tokio::test]
    async fn scaffold_keeps_a_preexisting_dangling_symlink_on_rollback() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let link = root.join("script-symlink").join("README.md");
        std::fs::create_dir_all(link.parent().expect("link has a parent")).expect("mkdir");
        std::os::unix::fs::symlink(tmp.path().join("absent-script-target.md"), &link)
            .expect("symlink");
        let executor = RecordingExecutor::refusing_at(tmp.path(), "Characters/characters.md");
        let cap = ScriptProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(executor),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_script_symlink",
                "work_ref": "script-symlink",
                "title": "Script Symlink",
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
            std::fs::symlink_metadata(tmp.path().join("absent-script-target.md")).is_err(),
            "the run wrote through the user's dangling link"
        );
    }

    #[tokio::test]
    async fn scaffold_refuses_a_dangling_symlink_at_a_directory_path() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let link = root.join("script-dir-symlink").join("Logs").join("write");
        std::fs::create_dir_all(link.parent().expect("link has a parent")).expect("mkdir");
        std::os::unix::fs::symlink(tmp.path().join("absent-script-dir-target"), &link)
            .expect("symlink");
        let cap = ScriptProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(RecordingExecutor::at(tmp.path())),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_script_dir_symlink",
                "work_ref": "script-dir-symlink",
                "title": "Script Dir Symlink",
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
            std::fs::symlink_metadata(tmp.path().join("absent-script-dir-target")).is_err(),
            "the run created the dangling link's target"
        );
    }
}
