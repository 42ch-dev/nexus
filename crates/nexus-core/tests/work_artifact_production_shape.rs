//! Production-shape proof for the Work artifact seam (v235 P2 fix round).
//!
//! The production registry arms build every scaffold with the DEFAULT `Works`
//! root — a *relative* path — so the scaffold resolves it against the
//! executor's own workspace root, and a first scaffold starts with
//! `works.work_ref` NULL. Both facts are exercised here against the REAL port
//! (`WorkspaceCommitExecutor` → `FsWorkArtifactPort`), not a recording double:
//! the bytes must land under the executor's canonical workspace root while the
//! scaffold itself only knows `Works`.
//!
//! The process cwd is moved into a separate temp directory and never restored
//! until the guard drops: the scaffolds must resolve their `Works/` tree from
//! the executor, so a cwd-relative read, write or rollback shows up as a
//! leaked tree without the expected canonical bytes.

#![cfg(feature = "execution")]
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use nexus_capability::builtins::{
    EssayProjectScaffold, GameBibleProjectScaffold, NovelProjectScaffold, ScriptProjectScaffold,
};
use nexus_capability::{
    Capability, CapabilityError, WorkArtifactBatchError, WorkArtifactBatchInput, WorkspaceExecutor,
};
use nexus_contracts::local::orchestration::{
    WorkArtifactCommitInput, WorkArtifactCommitOutput, WorkspaceCommitInput, WorkspaceCommitOutput,
    WorkspaceOpenInput, WorkspaceOpenOutput,
};
use nexus_core::owner::executor::WorkspaceCommitExecutor;
use nexus_execution::session::WorkspaceSessionManager;
use nexus_local_db::works::{self, WorkRecord};
use serde_json::json;
use sqlx::SqlitePool;

const CREATOR: &str = "ctr_prod_shape";
const WORKSPACE: &str = "default";

/// Restores the process cwd on drop, so a panicking assertion cannot leak the
/// temp directory (deleted on drop) into the other tests.
struct CwdGuard {
    previous: PathBuf,
}

impl CwdGuard {
    fn enter(dir: &Path) -> Self {
        let previous = std::env::current_dir().expect("cwd");
        std::env::set_current_dir(dir).expect("chdir");
        Self { previous }
    }
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        if let Err(err) = std::env::set_current_dir(&self.previous) {
            eprintln!("cwd restore failed: {err}");
        }
    }
}

/// The real executor, refusing one named artifact after the earlier ones
/// landed — the failure a later port commit produces.
struct FailOnChild {
    inner: Arc<dyn WorkspaceExecutor>,
    fail_on: &'static str,
}

#[async_trait]
impl WorkspaceExecutor for FailOnChild {
    fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
        self.inner.workspace_root()
    }

    async fn validate_work_boundary(
        &self,
        work_root: &Path,
        target: &Path,
    ) -> Result<(), CapabilityError> {
        self.inner.validate_work_boundary(work_root, target).await
    }

    async fn open(
        &self,
        input: WorkspaceOpenInput,
    ) -> Result<WorkspaceOpenOutput, CapabilityError> {
        self.inner.open(input).await
    }

    async fn commit(
        &self,
        input: WorkspaceCommitInput,
    ) -> Result<WorkspaceCommitOutput, CapabilityError> {
        self.inner.commit(input).await
    }

    async fn commit_work_artifact(
        &self,
        input: WorkArtifactCommitInput,
    ) -> Result<WorkArtifactCommitOutput, CapabilityError> {
        if input.rel_child == self.fail_on {
            return Err(CapabilityError::Forbidden(format!(
                "injected refusal for {}",
                input.rel_child
            )));
        }
        self.inner.commit_work_artifact(input).await
    }

    /// The same refusal inside a batch: the artifacts before the named one land
    /// as one real batch (one lock cycle), then the batch fails — the partial
    /// write the scaffold's rollback has to undo.
    async fn commit_work_artifact_batch(
        &self,
        batch: WorkArtifactBatchInput,
    ) -> Result<usize, WorkArtifactBatchError> {
        let Some(index) = batch
            .artifacts
            .iter()
            .position(|artifact| artifact.rel_child == self.fail_on)
        else {
            return self.inner.commit_work_artifact_batch(batch).await;
        };
        let mut prefix = batch;
        prefix.artifacts.truncate(index);
        let landed = if prefix.artifacts.is_empty() {
            0
        } else {
            self.inner.commit_work_artifact_batch(prefix).await?
        };
        Err(WorkArtifactBatchError {
            landed,
            error: CapabilityError::Forbidden(format!("injected refusal for {}", self.fail_on)),
        })
    }
}

/// The real executor, counting how many Work batches a scaffold commits: the
/// seam exists so a run asks for ONE batch instead of one commit per file, and
/// a regression to per-file writes shows up as more than one.
struct BatchCalls {
    inner: Arc<dyn WorkspaceExecutor>,
    batches: AtomicUsize,
}

impl BatchCalls {
    fn new(inner: Arc<dyn WorkspaceExecutor>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            batches: AtomicUsize::new(0),
        })
    }

    fn count(&self) -> usize {
        self.batches.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl WorkspaceExecutor for BatchCalls {
    fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
        self.inner.workspace_root()
    }

    async fn validate_work_boundary(
        &self,
        work_root: &Path,
        target: &Path,
    ) -> Result<(), CapabilityError> {
        self.inner.validate_work_boundary(work_root, target).await
    }

    fn records_work_artifacts(&self) -> bool {
        self.inner.records_work_artifacts()
    }

    async fn open(
        &self,
        input: WorkspaceOpenInput,
    ) -> Result<WorkspaceOpenOutput, CapabilityError> {
        self.inner.open(input).await
    }

    async fn commit(
        &self,
        input: WorkspaceCommitInput,
    ) -> Result<WorkspaceCommitOutput, CapabilityError> {
        self.inner.commit(input).await
    }

    async fn commit_work_artifact(
        &self,
        input: WorkArtifactCommitInput,
    ) -> Result<WorkArtifactCommitOutput, CapabilityError> {
        self.inner.commit_work_artifact(input).await
    }

    async fn commit_work_artifact_batch(
        &self,
        batch: WorkArtifactBatchInput,
    ) -> Result<usize, WorkArtifactBatchError> {
        self.batches.fetch_add(1, Ordering::SeqCst);
        self.inner.commit_work_artifact_batch(batch).await
    }
}

/// The real executor, interrupted between artifacts: it commits the first
/// artifact as a real one-artifact batch (real port, real lock, real receipt),
/// signals, then suspends forever. Dropping the scaffold future here is a flush
/// cancelled after its first write published, so only the shared landed receipt
/// can tell the rollback what to undo.
struct InterruptedBatch {
    inner: Arc<dyn WorkspaceExecutor>,
    reached: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl WorkspaceExecutor for InterruptedBatch {
    fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
        self.inner.workspace_root()
    }

    async fn validate_work_boundary(
        &self,
        work_root: &Path,
        target: &Path,
    ) -> Result<(), CapabilityError> {
        self.inner.validate_work_boundary(work_root, target).await
    }

    fn records_work_artifacts(&self) -> bool {
        self.inner.records_work_artifacts()
    }

    async fn open(
        &self,
        input: WorkspaceOpenInput,
    ) -> Result<WorkspaceOpenOutput, CapabilityError> {
        self.inner.open(input).await
    }

    async fn commit(
        &self,
        input: WorkspaceCommitInput,
    ) -> Result<WorkspaceCommitOutput, CapabilityError> {
        self.inner.commit(input).await
    }

    async fn commit_work_artifact(
        &self,
        input: WorkArtifactCommitInput,
    ) -> Result<WorkArtifactCommitOutput, CapabilityError> {
        self.inner.commit_work_artifact(input).await
    }

    async fn commit_work_artifact_batch(
        &self,
        batch: WorkArtifactBatchInput,
    ) -> Result<usize, WorkArtifactBatchError> {
        let WorkArtifactBatchInput {
            workspace_root,
            work_ref,
            mut artifacts,
            progress,
            trusted_holder,
        } = batch;
        let first = artifacts.remove(0);
        self.inner
            .commit_work_artifact_batch(WorkArtifactBatchInput {
                workspace_root,
                work_ref,
                artifacts: vec![first],
                progress,
                trusted_holder,
            })
            .await?;
        self.reached.notify_one();
        std::future::pending::<()>().await;
        Ok(1)
    }
}

/// The real executor, creating a target after the scaffold staged it and before
/// the batch reaches the port — the race the no-replace policy closes.
struct AppearsBeforeFlush {
    inner: Arc<dyn WorkspaceExecutor>,
    target: PathBuf,
    bytes: &'static str,
}

#[async_trait]
impl WorkspaceExecutor for AppearsBeforeFlush {
    fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
        self.inner.workspace_root()
    }

    async fn validate_work_boundary(
        &self,
        work_root: &Path,
        target: &Path,
    ) -> Result<(), CapabilityError> {
        self.inner.validate_work_boundary(work_root, target).await
    }

    fn records_work_artifacts(&self) -> bool {
        self.inner.records_work_artifacts()
    }

    async fn open(
        &self,
        input: WorkspaceOpenInput,
    ) -> Result<WorkspaceOpenOutput, CapabilityError> {
        self.inner.open(input).await
    }

    async fn commit(
        &self,
        input: WorkspaceCommitInput,
    ) -> Result<WorkspaceCommitOutput, CapabilityError> {
        self.inner.commit(input).await
    }

    async fn commit_work_artifact(
        &self,
        input: WorkArtifactCommitInput,
    ) -> Result<WorkArtifactCommitOutput, CapabilityError> {
        self.inner.commit_work_artifact(input).await
    }

    async fn commit_work_artifact_batch(
        &self,
        batch: WorkArtifactBatchInput,
    ) -> Result<usize, WorkArtifactBatchError> {
        if let Some(parent) = self.target.parent() {
            std::fs::create_dir_all(parent).expect("appearing target dir");
        }
        std::fs::write(&self.target, self.bytes).expect("appearing target");
        self.inner.commit_work_artifact_batch(batch).await
    }
}

/// The pieces one production-shaped run needs: the CLI home the port resolves
/// the active creator/workspace from, the canonical workspace root the executor
/// was built for, the unrelated cwd, and the engine pool both halves share.
struct Fixture {
    pool: Arc<SqlitePool>,
    _home: tempfile::TempDir,
    cwd: tempfile::TempDir,
    root: tempfile::TempDir,
    executor: Arc<dyn WorkspaceExecutor>,
    batches: Arc<BatchCalls>,
}

async fn fixture() -> Fixture {
    let (home, pool) = home_and_pool().await;
    let cwd = tempfile::tempdir().expect("temp cwd");
    let root = tempfile::tempdir().expect("temp workspace");
    let batches = BatchCalls::new(Arc::new(
        WorkspaceCommitExecutor::new(
            Arc::new(WorkspaceSessionManager::new(Arc::clone(&pool))),
            root.path().to_string_lossy().into_owned(),
        )
        .with_work_artifact_home(home.path().to_path_buf()),
    ));
    Fixture {
        _home: home,
        cwd,
        root,
        pool,
        executor: Arc::clone(&batches) as Arc<dyn WorkspaceExecutor>,
        batches,
    }
}

/// The CLI home with the active creator/workspace selection, plus the engine
/// pool holding the creator row the scaffold's World creation is FK-bound to.
async fn home_and_pool() -> (tempfile::TempDir, Arc<SqlitePool>) {
    let home = tempfile::tempdir().expect("temp home");
    let config = format!(
        "active_creator_id = \"{CREATOR}\"\n\
         active_workspace_slug_by_creator = {{ {CREATOR} = \"{WORKSPACE}\" }}\n"
    );
    std::fs::write(home.path().join("config.toml"), config).expect("cli config");
    let pool = Arc::new(
        nexus_local_db::init_engine_pool(&home.path().join("state.db"))
            .await
            .expect("engine pool")
            .clone_pool(),
    );
    nexus_local_db::creators::ensure_creator_row(&pool, CREATOR, "Production Shape")
        .await
        .expect("creator row");
    record_lock_transitions(&pool).await;
    (home, pool)
}

/// The same fixture with the executor a dry run uses: recording Work writes
/// instead of landing them, with a home attached (a simulated executor must
/// stay recording even then).
struct SimFixture {
    pool: Arc<SqlitePool>,
    _home: tempfile::TempDir,
    cwd: tempfile::TempDir,
    root: tempfile::TempDir,
    executor: Arc<WorkspaceCommitExecutor>,
}

async fn simulated_fixture() -> SimFixture {
    let (home, pool) = home_and_pool().await;
    let cwd = tempfile::tempdir().expect("temp cwd");
    let root = tempfile::tempdir().expect("temp workspace");
    let executor = Arc::new(
        WorkspaceCommitExecutor::new_simulated(
            Arc::new(WorkspaceSessionManager::new(Arc::clone(&pool))),
            root.path().to_string_lossy().into_owned(),
        )
        .with_work_artifact_home(home.path().to_path_buf()),
    );
    SimFixture {
        _home: home,
        cwd,
        root,
        pool,
        executor,
    }
}

fn work_record(work_id: &str) -> WorkRecord {
    WorkRecord {
        work_id: work_id.to_string(),
        creator_id: CREATOR.to_string(),
        workspace_slug: WORKSPACE.to_string(),
        status: "draft".to_string(),
        title: "Production Shape".to_string(),
        long_term_goal: "Prove the production shape".to_string(),
        initial_idea: "A seam".to_string(),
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
        work_profile: None,
        work_ref: None,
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

fn work_record_with_ref(work_id: &str, work_ref: &str) -> WorkRecord {
    WorkRecord {
        work_ref: Some(work_ref.to_string()),
        ..work_record(work_id)
    }
}

async fn stored_work_ref(pool: &SqlitePool, work_id: &str) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>("SELECT work_ref FROM works WHERE work_id = ?")
        .bind(work_id)
        .fetch_one(pool)
        .await
        .expect("read works row")
}

async fn stored_holder(pool: &SqlitePool, work_id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT runtime_lock_holder FROM works WHERE work_id = ?")
        .bind(work_id)
        .fetch_one(pool)
        .await
        .expect("read lock holder")
}

/// Record every `works.runtime_lock_holder` transition this fixture's isolated
/// database makes, so a batch test observes the real acquire/release sequence
/// instead of a counter in the seam under test. Test-only table and trigger; no
/// production schema or writer-protocol change.
async fn record_lock_transitions(pool: &SqlitePool) {
    for sql in [
        "CREATE TABLE lock_transitions (
             seq INTEGER PRIMARY KEY AUTOINCREMENT,
             work_id TEXT NOT NULL,
             old_holder TEXT,
             new_holder TEXT
         )",
        "CREATE TRIGGER record_lock_transition
         AFTER UPDATE OF runtime_lock_holder ON works
         WHEN OLD.runtime_lock_holder IS NOT NEW.runtime_lock_holder
         BEGIN
             INSERT INTO lock_transitions (work_id, old_holder, new_holder)
             VALUES (NEW.work_id, OLD.runtime_lock_holder, NEW.runtime_lock_holder);
         END",
    ] {
        sqlx::query(sql)
            .execute(pool)
            .await
            .expect("lock transition recorder");
    }
}

async fn lock_transitions(
    pool: &SqlitePool,
    work_id: &str,
) -> Vec<(Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT old_holder, new_holder FROM lock_transitions WHERE work_id = ? ORDER BY seq",
    )
    .bind(work_id)
    .fetch_all(pool)
    .await
    .expect("lock transitions")
}

/// Exactly one acquire (`NULL → holder`) followed by one release
/// (`holder → NULL`) of that same holder.
fn assert_one_lock_cycle(transitions: &[(Option<String>, Option<String>)]) {
    assert_eq!(
        transitions.len(),
        2,
        "exactly one acquire and one release: {transitions:?}"
    );
    let (old, new) = &transitions[0];
    assert!(old.is_none(), "the cycle starts unheld: {transitions:?}");
    let holder = new.as_deref().expect("the first transition takes a holder");
    assert!(
        holder.starts_with("cli:tool:fs_write:"),
        "the batch's own holder: {holder}"
    );
    assert_eq!(
        transitions[1],
        (Some(holder.to_string()), None),
        "the release clears the holder the batch acquired"
    );
}

/// Land one first scaffold and prove the bytes went through the port.
async fn assert_first_scaffold_lands(
    fixture: &Fixture,
    cap: &dyn Capability,
    input: serde_json::Value,
    work_id: &str,
    work_ref: &str,
    rel_child: &str,
) {
    let batches_before = fixture.batches.count();
    assert_eq!(
        stored_work_ref(&fixture.pool, work_id).await,
        None,
        "{work_id} must start with a NULL work_ref — a first scaffold"
    );

    cap.run(input).await.expect("scaffold runs on a first Work");

    let landed = fixture
        .root
        .path()
        .join("Works")
        .join(work_ref)
        .join(rel_child);
    assert!(
        landed.is_file(),
        "bytes must land under the canonical root: {}",
        landed.display()
    );
    let leaked = fixture
        .cwd
        .path()
        .join("Works")
        .join(work_ref)
        .join(rel_child);
    assert!(
        !leaked.exists(),
        "the port owns the bytes, not a cwd-relative path: {}",
        leaked.display()
    );
    assert_eq!(
        stored_work_ref(&fixture.pool, work_id).await.as_deref(),
        Some(work_ref),
        "the scaffold leaves the work_ref it wrote under"
    );

    // The seam's whole point: one batch, one real lock cycle, per run.
    assert_eq!(
        fixture.batches.count(),
        batches_before + 1,
        "{work_id}: the scaffold must flush exactly ONE Work batch"
    );
    assert_one_lock_cycle(&lock_transitions(&fixture.pool, work_id).await);
}

/// Every entry under `root`, relative and ordered: `None` for a directory,
/// `Some(bytes)` for a file.
///
/// A whole-tree snapshot is the only shape that catches an entry the run added
/// or rewrote, so a single-file assertion cannot see a second file land.
fn tree_snapshot(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
            .map(|entry| entry.expect("directory entry").path())
            .collect();
        entries.sort();
        for path in entries {
            let relative = path
                .strip_prefix(base)
                .expect("entry below the snapshot root")
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                out.insert(format!("{relative}/"), None);
                walk(&path, base, out);
            } else {
                out.insert(relative, Some(std::fs::read(&path).expect("entry bytes")));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn first_scaffolds_land_bytes_through_the_real_port() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let essay_id = "wrk_prod_essay";
    let script_id = "wrk_prod_script";
    let bible_id = "wrk_prod_bible";
    let novel_id = "wrk_prod_novel";
    for id in [essay_id, script_id, bible_id, novel_id] {
        works::create_work(&fx.pool, &work_record(id))
            .await
            .expect("works row");
    }

    let essay = EssayProjectScaffold::with_pool((*fx.pool).clone())
        .with_workspace_executor(Some(Arc::clone(&fx.executor)));
    assert_first_scaffold_lands(
        &fx,
        &essay,
        json!({
            "creator_id": CREATOR,
            "work_id": essay_id,
            "work_ref": "prod-essay",
            "title": "Production Essay",
        }),
        essay_id,
        "prod-essay",
        "Drafts/draft.md",
    )
    .await;

    let script = ScriptProjectScaffold::with_pool((*fx.pool).clone())
        .with_workspace_executor(Some(Arc::clone(&fx.executor)));
    assert_first_scaffold_lands(
        &fx,
        &script,
        json!({
            "creator_id": CREATOR,
            "work_id": script_id,
            "work_ref": "prod-script",
            "title": "Production Script",
        }),
        script_id,
        "prod-script",
        "Scripts/script.md",
    )
    .await;

    let bible = GameBibleProjectScaffold::with_pool((*fx.pool).clone())
        .with_workspace_executor(Some(Arc::clone(&fx.executor)));
    assert_first_scaffold_lands(
        &fx,
        &bible,
        json!({
            "creator_id": CREATOR,
            "work_id": bible_id,
            "work_ref": "prod-bible",
            "title": "Production Bible",
        }),
        bible_id,
        "prod-bible",
        "Design/pillars.md",
    )
    .await;

    let novel = NovelProjectScaffold::with_pool((*fx.pool).clone())
        .with_workspace_executor(Some(Arc::clone(&fx.executor)));
    assert_first_scaffold_lands(
        &fx,
        &novel,
        json!({
            "creator_id": CREATOR,
            "work_id": novel_id,
            "work_ref": "prod-novel",
            "title": "Production Novel",
            "create_world": true,
            "world_title": "Production World",
            "total_planned_chapters": 3,
        }),
        novel_id,
        "prod-novel",
        "README.md",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_reinit_preserves_an_existing_canonical_novel_file() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let work_id = "wrk_prod_novel_keep";
    works::create_work(&fx.pool, &work_record(work_id))
        .await
        .expect("works row");

    let work_dir = fx.root.path().join("Works").join("prod-novel-keep");
    std::fs::create_dir_all(&work_dir).expect("work dir");
    std::fs::write(work_dir.join("README.md"), "# user edits\n").expect("user readme");

    let novel = NovelProjectScaffold::with_pool((*fx.pool).clone())
        .with_workspace_executor(Some(Arc::clone(&fx.executor)));
    novel
        .run(json!({
            "creator_id": CREATOR,
            "work_id": work_id,
            "work_ref": "prod-novel-keep",
            "title": "Production Novel",
            "create_world": true,
            "world_title": "Production World",
            "total_planned_chapters": 2,
        }))
        .await
        .expect("re-init over an existing canonical Work");

    assert_eq!(
        std::fs::read_to_string(work_dir.join("README.md")).expect("canonical readme"),
        "# user edits\n",
        "the idempotency check must protect the canonical file"
    );
    assert!(
        !fx.cwd.path().join("Works").join("prod-novel-keep").exists(),
        "no cwd-relative tree may appear"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_later_port_refusal_restores_the_canonical_tree() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let work_id = "wrk_prod_essay_rollback";
    works::create_work(&fx.pool, &work_record(work_id))
        .await
        .expect("works row");

    let work_dir = fx.root.path().join("Works").join("prod-essay-rollback");
    std::fs::create_dir_all(&work_dir).expect("work dir");
    std::fs::write(work_dir.join("README.md"), "ORIGINAL\n").expect("original readme");

    let executor: Arc<dyn WorkspaceExecutor> = Arc::new(FailOnChild {
        inner: Arc::clone(&fx.executor),
        fail_on: "Outlines/outline.md",
    });
    let essay =
        EssayProjectScaffold::with_pool((*fx.pool).clone()).with_workspace_executor(Some(executor));

    let err = essay
        .run(json!({
            "creator_id": CREATOR,
            "work_id": work_id,
            "work_ref": "prod-essay-rollback",
            "title": "Production Essay",
        }))
        .await
        .expect_err("the later commit refuses");
    assert!(
        matches!(err, CapabilityError::Forbidden(_)),
        "expected the port refusal to propagate, got: {err}"
    );

    assert_eq!(
        std::fs::read_to_string(work_dir.join("README.md")).expect("restored readme"),
        "ORIGINAL\n",
        "rollback must restore the overwritten canonical file"
    );
    assert!(
        !work_dir.join("Outlines").exists() && !work_dir.join("Drafts").exists(),
        "rollback must remove the canonical directories this run created"
    );
    assert!(
        !fx.cwd
            .path()
            .join("Works")
            .join("prod-essay-rollback")
            .exists(),
        "nothing may land in the cwd tree"
    );
    assert_eq!(
        stored_work_ref(&fx.pool, work_id).await,
        None,
        "the failed scaffold restores the claimed work_ref"
    );
    assert_eq!(
        stored_holder(&fx.pool, work_id).await,
        None,
        "the failed batch must release the Work lock"
    );
    assert_one_lock_cycle(&lock_transitions(&fx.pool, work_id).await);
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_refused_escape_rolls_back_only_the_landed_prefix() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    // Per scaffold: the artifacts the batch lands before the refusal, the path
    // that escapes the Work as a symlink, and a normal file that exists after
    // it but is never attempted.
    let cases: [(&str, &str, &[&str], &str, &str); 3] = [
        (
            "wrk_prefix_essay",
            "prefix-essay",
            &["README.md"],
            "Outlines/outline.md",
            "Drafts/draft.md",
        ),
        (
            "wrk_prefix_bible",
            "prefix-bible",
            &["README.md", "Design/overview.md"],
            "Design/pillars.md",
            "Design/mechanics.md",
        ),
        (
            "wrk_prefix_script",
            "prefix-script",
            &["README.md", "Scripts/script.md"],
            "Beats/beat-sheet.md",
            "Characters/characters.md",
        ),
    ];

    for (index, (work_id, work_ref, landed, refused, unattempted)) in cases.into_iter().enumerate()
    {
        works::create_work(&fx.pool, &work_record(work_id))
            .await
            .expect("works row");

        // The refused link points at a readable and writable file outside the
        // Work: a rollback that "restores" it would rewrite those bytes and
        // move their mtime.
        let outside = tempfile::tempdir().expect("outside dir");
        let outside_target = outside.path().join("target.md");
        std::fs::write(&outside_target, format!("outside {index}\n")).expect("outside bytes");
        let outside_before = std::fs::metadata(&outside_target)
            .expect("outside metadata")
            .modified()
            .expect("outside mtime");

        let work_dir = fx.root.path().join("Works").join(work_ref);
        let refused_path = work_dir.join(refused);
        std::fs::create_dir_all(refused_path.parent().expect("refused parent"))
            .expect("refused parent dir");
        std::os::unix::fs::symlink(&outside_target, &refused_path).expect("escaping symlink");

        // A normal file the batch never reaches: its snapshot must not be
        // restored either, so a same-bytes restore would still show in mtime.
        let unattempted_path = work_dir.join(unattempted);
        std::fs::create_dir_all(unattempted_path.parent().expect("unattempted parent"))
            .expect("unattempted parent dir");
        let user_bytes = format!("USER {index}\n");
        std::fs::write(&unattempted_path, &user_bytes).expect("user file");
        let unattempted_before = std::fs::metadata(&unattempted_path)
            .expect("user metadata")
            .modified()
            .expect("user mtime");

        let executor = Some(Arc::clone(&fx.executor));
        let cap: Arc<dyn Capability> = match index {
            0 => Arc::new(
                EssayProjectScaffold::with_pool((*fx.pool).clone())
                    .with_workspace_executor(executor),
            ),
            1 => Arc::new(
                GameBibleProjectScaffold::with_pool((*fx.pool).clone())
                    .with_workspace_executor(executor),
            ),
            _ => Arc::new(
                ScriptProjectScaffold::with_pool((*fx.pool).clone())
                    .with_workspace_executor(executor),
            ),
        };

        let err = cap
            .run(json!({
                "creator_id": CREATOR,
                "work_id": work_id,
                "work_ref": work_ref,
                "title": format!("Prefix {index}"),
            }))
            .await
            .expect_err("the port refuses the escaping link");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "{work_id}: expected the boundary refusal, got: {err}"
        );

        for rel in landed {
            assert!(
                !work_dir.join(rel).exists(),
                "{work_id}: the landed prefix file {rel} must be rolled back"
            );
        }
        let link = std::fs::symlink_metadata(&refused_path)
            .expect("the refused link must survive the rollback");
        assert!(
            link.file_type().is_symlink(),
            "{work_id}: the refused path must not be replaced by a file"
        );
        assert_eq!(
            std::fs::read_link(&refused_path).expect("link target"),
            outside_target,
            "{work_id}: the refused link still points outside"
        );
        assert_eq!(
            std::fs::read_to_string(&outside_target).expect("outside read"),
            format!("outside {index}\n"),
            "{work_id}: no rollback write may land through the refused link"
        );
        assert_eq!(
            std::fs::metadata(&outside_target)
                .expect("outside metadata after")
                .modified()
                .expect("outside mtime after"),
            outside_before,
            "{work_id}: the outside file's mtime must not change"
        );
        assert_eq!(
            std::fs::read_to_string(&unattempted_path).expect("user file after"),
            user_bytes,
            "{work_id}: an unattempted file's bytes must not be rewritten"
        );
        assert_eq!(
            std::fs::metadata(&unattempted_path)
                .expect("user metadata after")
                .modified()
                .expect("user mtime after"),
            unattempted_before,
            "{work_id}: an unattempted overwrite snapshot must not be restored"
        );
        assert_eq!(
            stored_work_ref(&fx.pool, work_id).await,
            None,
            "{work_id}: the failed scaffold restores the claimed work_ref"
        );
        assert_eq!(
            stored_holder(&fx.pool, work_id).await,
            None,
            "{work_id}: the refused batch releases the Work lock"
        );
        assert_one_lock_cycle(&lock_transitions(&fx.pool, work_id).await);
    }
}

/// A staging failure before the flush must roll back no file at all. The run
/// snapshots `README.md` — here a link to a writable file outside the Work — and
/// then fails staging a later path, so the port is never called: nothing changed
/// in the tree, and a rollback write would land outside the Work.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_pre_flush_failure_arms_no_file_rollback() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    // Per scaffold: the path staged as an existing directory (so its "original"
    // read fails) and a directory this run creates, to prove directory rollback
    // still works.
    let cases: [(&str, &str, &str, &str); 3] = [
        (
            "wrk_preflush_essay",
            "preflush-essay",
            "Outlines/outline.md",
            "Logs",
        ),
        (
            "wrk_preflush_bible",
            "preflush-bible",
            "Design/overview.md",
            "Logs",
        ),
        (
            "wrk_preflush_script",
            "preflush-script",
            "Scripts/script.md",
            "Logs",
        ),
    ];

    for (index, (work_id, work_ref, blocking, created_dir)) in cases.into_iter().enumerate() {
        works::create_work(&fx.pool, &work_record(work_id))
            .await
            .expect("works row");

        let outside = tempfile::tempdir().expect("outside dir");
        let outside_target = outside.path().join("target.md");
        std::fs::write(&outside_target, format!("outside {index}\n")).expect("outside bytes");
        let outside_before = std::fs::metadata(&outside_target)
            .expect("outside metadata")
            .modified()
            .expect("outside mtime");

        let work_dir = fx.root.path().join("Works").join(work_ref);
        let readme = work_dir.join("README.md");
        std::fs::create_dir_all(&work_dir).expect("work dir");
        std::os::unix::fs::symlink(&outside_target, &readme).expect("escaping symlink");

        // The scaffold reads the existing "original" of a later target before
        // staging it; a directory cannot be read as file content, so staging
        // fails before any flush.
        std::fs::create_dir_all(work_dir.join(blocking)).expect("blocking directory");

        let batches_before = fx.batches.count();
        let executor = Some(Arc::clone(&fx.executor));
        let cap: Arc<dyn Capability> = match index {
            0 => Arc::new(
                EssayProjectScaffold::with_pool((*fx.pool).clone())
                    .with_workspace_executor(executor),
            ),
            1 => Arc::new(
                GameBibleProjectScaffold::with_pool((*fx.pool).clone())
                    .with_workspace_executor(executor),
            ),
            _ => Arc::new(
                ScriptProjectScaffold::with_pool((*fx.pool).clone())
                    .with_workspace_executor(executor),
            ),
        };

        let err = cap
            .run(json!({
                "creator_id": CREATOR,
                "work_id": work_id,
                "work_ref": work_ref,
                "title": format!("Pre-flush {index}"),
            }))
            .await
            .expect_err("staging the blocked path fails");
        assert!(
            matches!(err, CapabilityError::Internal(_)),
            "{work_id}: expected the staging refusal, got: {err}"
        );

        assert_eq!(
            fx.batches.count(),
            batches_before,
            "{work_id}: no batch may reach the port"
        );
        assert!(
            lock_transitions(&fx.pool, work_id).await.is_empty(),
            "{work_id}: no Work lock is taken for a run that never flushed"
        );
        assert_eq!(
            std::fs::read_to_string(&outside_target).expect("outside read"),
            format!("outside {index}\n"),
            "{work_id}: nothing may be written through the staged README link"
        );
        assert_eq!(
            std::fs::metadata(&outside_target)
                .expect("outside metadata after")
                .modified()
                .expect("outside mtime after"),
            outside_before,
            "{work_id}: the outside file's mtime must not change"
        );
        let link = std::fs::symlink_metadata(&readme)
            .expect("the staged README link must survive the rollback");
        assert!(
            link.file_type().is_symlink(),
            "{work_id}: the staged link must not be replaced by a file"
        );
        assert_eq!(
            std::fs::read_link(&readme).expect("link target"),
            outside_target,
            "{work_id}: the staged link still points outside"
        );
        assert!(
            !work_dir.join(created_dir).exists(),
            "{work_id}: a directory this run created is still rolled back"
        );
        assert_eq!(
            stored_work_ref(&fx.pool, work_id).await,
            None,
            "{work_id}: the failed run restores the claimed work_ref"
        );
    }
}

/// F-001: a flush cancelled after its first artifact published must roll that
/// prefix back. The batch future is dropped before it can return a count, so the
/// transaction's `Drop` reads the shared landed receipt instead.
///
/// The abort lands after the interior one-artifact batch returned, so that
/// batch's `lock.release()` completed; a cancellation while the batch still
/// holds its lock is not repaired here — the runtime-lock TTL is the explicit
/// guarantee for that window, and no cancellation-safe release is claimed.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_cancelled_flush_rolls_back_the_published_prefix() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let work_id = "wrk_cancel_essay";
    works::create_work(&fx.pool, &work_record(work_id))
        .await
        .expect("works row");

    let work_dir = fx.root.path().join("Works").join("cancel-essay");
    std::fs::create_dir_all(&work_dir).expect("work dir");
    std::fs::write(work_dir.join("README.md"), "ORIGINAL\n").expect("seed readme");
    // A path the interrupted batch never reaches.
    let later = work_dir.join("Outlines/outline.md");
    std::fs::create_dir_all(later.parent().expect("outline parent")).expect("outlines dir");
    std::fs::write(&later, "USER OUTLINE\n").expect("seed user outline");

    let reached = Arc::new(tokio::sync::Notify::new());
    let executor: Arc<dyn WorkspaceExecutor> = Arc::new(InterruptedBatch {
        inner: Arc::clone(&fx.executor),
        reached: Arc::clone(&reached),
    });
    let essay = Arc::new(
        EssayProjectScaffold::with_pool((*fx.pool).clone()).with_workspace_executor(Some(executor)),
    );
    let batches_before = fx.batches.count();
    let handle = tokio::spawn(async move {
        essay
            .run(json!({
                "creator_id": CREATOR,
                "work_id": work_id,
                "work_ref": "cancel-essay",
                "title": "Cancelled Essay",
            }))
            .await
    });

    // Bounded: a batch path that never publishes (or a scaffold that fails
    // before its flush) must fail the test instead of hanging it.
    if tokio::time::timeout(std::time::Duration::from_secs(10), reached.notified())
        .await
        .is_err()
    {
        handle.abort();
        let _ = handle.await;
        panic!("the interrupted batch never published its first artifact");
    }
    handle.abort();
    match handle.await {
        Err(join) if join.is_cancelled() => {}
        Err(join) => panic!("the interrupted scaffold task failed: {join}"),
        Ok(result) => panic!("the interrupted batch returned instead of suspending: {result:?}"),
    }

    assert_eq!(
        std::fs::read_to_string(work_dir.join("README.md")).expect("read readme"),
        "ORIGINAL\n",
        "the published overwrite is restored from the receipt's landed prefix"
    );
    assert_eq!(
        std::fs::read_to_string(&later).expect("read user outline"),
        "USER OUTLINE\n",
        "a path the batch never reached keeps the user's bytes"
    );
    assert!(
        !work_dir.join("Logs").exists(),
        "directories this run created are still removed"
    );
    assert_eq!(
        fx.batches.count(),
        batches_before + 1,
        "one real batch call reached the port before the interruption"
    );
    assert_eq!(
        stored_holder(&fx.pool, work_id).await,
        None,
        "the completed interior batch released the Work lock"
    );
    assert_one_lock_cycle(&lock_transitions(&fx.pool, work_id).await);

    // The cancelled `WorkRefClaim` reverts from its own `Drop`, on a spawned
    // task, so give that task a bounded window.
    let mut restored = false;
    for _ in 0..200 {
        if stored_work_ref(&fx.pool, work_id).await.is_none() {
            restored = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(restored, "the cancelled run restores the claimed work_ref");
}

/// Novel stages an idempotent write, the target appears before the flush, and
/// the port must refuse rather than replace it: the file is the user's by then.
/// A fixed child directory that is a symlink out of the Work is refused by the
/// preflight, before any directory of the run is created.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_symlinked_child_directory_refuses_before_creating_directories() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let work_id = "wrk_child_novel";
    works::create_work(&fx.pool, &work_record(work_id))
        .await
        .expect("works row");
    let outside = tempfile::tempdir().expect("outside dir");
    let work_dir = fx.root.path().join("Works").join("child-novel");
    std::fs::create_dir_all(&work_dir).expect("work dir");
    std::os::unix::fs::symlink(outside.path(), work_dir.join("Logs")).expect("child symlink");
    let outside_before = std::fs::metadata(outside.path())
        .expect("outside metadata")
        .modified()
        .expect("outside mtime");

    let novel = NovelProjectScaffold::with_pool((*fx.pool).clone())
        .with_workspace_executor(Some(Arc::clone(&fx.executor)));
    let err = novel
        .run(json!({
            "creator_id": CREATOR,
            "work_id": work_id,
            "work_ref": "child-novel",
            "title": "Child Novel",
            "create_world": true,
            "world_title": "Child World",
            "total_planned_chapters": 1,
        }))
        .await
        .expect_err("a symlinked child directory is refused");
    assert!(
        matches!(err, CapabilityError::Forbidden(_)),
        "expected the boundary refusal, got: {err}"
    );

    let leaked: Vec<String> = std::fs::read_dir(outside.path())
        .expect("outside dir readable")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(
        leaked.is_empty(),
        "no directory of the run is created through the child symlink: {leaked:?}"
    );
    assert_eq!(
        std::fs::metadata(outside.path())
            .expect("outside metadata after")
            .modified()
            .expect("outside mtime after"),
        outside_before,
        "the outside directory's mtime is unchanged"
    );
    assert!(
        !work_dir.join("Outlines").exists(),
        "the preflight refuses before creating any fixed directory"
    );
    assert_eq!(
        stored_work_ref(&fx.pool, work_id).await,
        None,
        "the boundary refusal restores the claimed work_ref before run returns"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_target_that_appears_before_the_flush_is_refused_by_novel() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let work_id = "wrk_race_novel";
    works::create_work(&fx.pool, &work_record(work_id))
        .await
        .expect("works row");
    let work_dir = fx.root.path().join("Works").join("race-novel");
    let readme = work_dir.join("README.md");

    let executor: Arc<dyn WorkspaceExecutor> = Arc::new(AppearsBeforeFlush {
        inner: Arc::clone(&fx.executor),
        target: readme.clone(),
        bytes: "USER README\n",
    });
    let novel =
        NovelProjectScaffold::with_pool((*fx.pool).clone()).with_workspace_executor(Some(executor));

    let err = novel
        .run(json!({
            "creator_id": CREATOR,
            "work_id": work_id,
            "work_ref": "race-novel",
            "title": "Race Novel",
            "create_world": true,
            "world_title": "Race World",
            "total_planned_chapters": 1,
        }))
        .await
        .expect_err("the appeared target must be refused, not replaced");
    assert!(
        matches!(err, CapabilityError::Forbidden(_)),
        "expected the no-replace refusal, got: {err}"
    );

    assert_eq!(
        std::fs::read_to_string(&readme).expect("read the appeared target"),
        "USER README\n",
        "the file that appeared after staging is not overwritten"
    );
    assert!(
        !work_dir.join("Outlines").exists() && !work_dir.join("Logs").exists(),
        "nothing the refused write would have followed is created"
    );
    assert_eq!(
        stored_work_ref(&fx.pool, work_id).await,
        None,
        "the failed scaffold restores the claimed work_ref"
    );
    assert_eq!(
        stored_holder(&fx.pool, work_id).await,
        None,
        "the refused batch releases the lock"
    );
    assert_one_lock_cycle(&lock_transitions(&fx.pool, work_id).await);
}

/// Essay too refuses a target that appeared after staging: the README was
/// classified as a create, so the late file keeps its bytes instead of being
/// overwritten and then deleted by rollback.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_target_that_appears_before_the_flush_is_refused_by_essay() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let work_id = "wrk_race_essay";
    works::create_work(&fx.pool, &work_record(work_id))
        .await
        .expect("works row");
    let work_dir = fx.root.path().join("Works").join("race-essay");
    let readme = work_dir.join("README.md");

    let executor: Arc<dyn WorkspaceExecutor> = Arc::new(AppearsBeforeFlush {
        inner: Arc::clone(&fx.executor),
        target: readme.clone(),
        bytes: "USER README\n",
    });
    let essay =
        EssayProjectScaffold::with_pool((*fx.pool).clone()).with_workspace_executor(Some(executor));

    let err = essay
        .run(json!({
            "creator_id": CREATOR,
            "work_id": work_id,
            "work_ref": "race-essay",
            "title": "Race Essay",
        }))
        .await
        .expect_err("the appeared target must be refused, not replaced");
    assert!(
        matches!(err, CapabilityError::Forbidden(_)),
        "expected the target-exists refusal, got: {err}"
    );

    assert_eq!(
        std::fs::read_to_string(&readme).expect("read the appeared target"),
        "USER README\n",
        "the file that appeared after staging is neither overwritten nor deleted"
    );
    assert_eq!(
        stored_work_ref(&fx.pool, work_id).await,
        None,
        "the failed scaffold restores the claimed work_ref"
    );
}

/// A Work root that is a symlink out of the tree is refused before the scaffold
/// creates any directory: nothing outside the Work is touched.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_work_root_symlink_refuses_before_creating_directories() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let work_id = "wrk_boundary_novel";
    works::create_work(&fx.pool, &work_record(work_id))
        .await
        .expect("works row");
    let outside = tempfile::tempdir().expect("outside dir");
    let works_dir = fx.root.path().join("Works");
    std::fs::create_dir_all(&works_dir).expect("works dir");
    let root_link = works_dir.join("boundary-novel");
    std::os::unix::fs::symlink(outside.path(), &root_link).expect("work root symlink");
    let outside_before = std::fs::metadata(outside.path())
        .expect("outside metadata")
        .modified()
        .expect("outside mtime");

    let novel = NovelProjectScaffold::with_pool((*fx.pool).clone())
        .with_workspace_executor(Some(Arc::clone(&fx.executor)));
    let err = novel
        .run(json!({
            "creator_id": CREATOR,
            "work_id": work_id,
            "work_ref": "boundary-novel",
            "title": "Boundary Novel",
            "create_world": true,
            "world_title": "Boundary World",
            "total_planned_chapters": 1,
        }))
        .await
        .expect_err("a Work root outside the tree is refused");
    assert!(
        matches!(err, CapabilityError::Forbidden(_)),
        "expected the boundary refusal, got: {err}"
    );

    let leaked: Vec<String> = std::fs::read_dir(outside.path())
        .expect("outside dir readable")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(
        leaked.is_empty(),
        "the scaffold creates nothing outside the Work: {leaked:?}"
    );
    assert_eq!(
        std::fs::metadata(outside.path())
            .expect("outside metadata after")
            .modified()
            .expect("outside mtime after"),
        outside_before,
        "the outside directory's mtime is unchanged"
    );

    assert_eq!(
        stored_work_ref(&fx.pool, work_id).await,
        None,
        "the boundary refusal restores the claimed work_ref before run returns"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_partial_reinit_uses_the_stored_ref_through_the_real_port() {
    let fx = fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let work_id = "wrk_prod_novel_partial";
    works::create_work(&fx.pool, &work_record_with_ref(work_id, "prod-keep-ref"))
        .await
        .expect("works row with a stored ref");

    let novel = NovelProjectScaffold::with_pool((*fx.pool).clone())
        .with_workspace_executor(Some(Arc::clone(&fx.executor)));
    novel
        .run(json!({
            "creator_id": CREATOR,
            "work_id": work_id,
            "work_ref": "prod-other-ref",
            "title": "Renamed Production Novel",
            "create_world": true,
            "world_title": "Production World",
            "total_planned_chapters": 1,
            "fields_changed": ["title"],
        }))
        .await
        .expect("a partial re-init excluding work_ref succeeds through the real port");

    let stored = fx.root.path().join("Works").join("prod-keep-ref");
    assert!(
        stored.join("README.md").is_file(),
        "the scaffold must write under the stored ref: {}",
        stored.display()
    );
    assert!(
        !fx.root.path().join("Works").join("prod-other-ref").exists(),
        "the unselected requested ref must not become a second tree"
    );
    assert!(
        !fx.cwd.path().join("Works").join("prod-keep-ref").exists(),
        "nothing may land in the cwd tree"
    );
    assert_eq!(
        stored_work_ref(&fx.pool, work_id).await.as_deref(),
        Some("prod-keep-ref"),
        "a selection without work_ref keeps the stored ref"
    );
}

/// The produce-side dry run: the REAL `NovelProjectScaffold` driven through the
/// `WorkspaceExecutor` capability surface over a Work that already holds real
/// chapter bytes. Every Work write it intends is recorded; nothing lands.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn simulated_scaffold_records_without_touching_work_tree() {
    let fx = simulated_fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let work_id = "wrk_sim_novel";
    works::create_work(&fx.pool, &work_record_with_ref(work_id, "sim-novel"))
        .await
        .expect("works row with a stored ref");

    let work_dir = fx.root.path().join("Works").join("sim-novel");
    let chapter = work_dir.join("Stories/chapter-01.md");
    std::fs::create_dir_all(chapter.parent().expect("chapter dir")).expect("chapter dir");
    std::fs::write(&chapter, "# the existing chapter\n").expect("chapter bytes");

    let before = tree_snapshot(fx.root.path());

    let novel = NovelProjectScaffold::with_pool((*fx.pool).clone())
        .with_workspace_executor(Some(Arc::clone(&fx.executor) as Arc<dyn WorkspaceExecutor>));
    novel
        .run(json!({
            "creator_id": CREATOR,
            "work_id": work_id,
            "work_ref": "sim-novel",
            "title": "Simulated Novel",
            "create_world": true,
            "world_title": "Simulated World",
            "total_planned_chapters": 1,
        }))
        .await
        .expect("the simulated scaffold runs on a real workspace");

    assert_eq!(
        tree_snapshot(fx.root.path()),
        before,
        "a simulated scaffold must leave the whole Work tree as it found it"
    );
    assert_eq!(
        std::fs::read(&chapter).expect("chapter still readable"),
        b"# the existing chapter\n",
        "the existing chapter bytes are untouched"
    );

    let recorded = fx
        .executor
        .recorded_work_artifact_mutations()
        .expect("a simulated executor records its Work writes");
    let writes: Vec<(String, String)> = recorded
        .iter()
        .map(|mutation| (mutation.work_ref.clone(), mutation.rel_child.clone()))
        .collect();
    assert_eq!(
        writes,
        vec![
            ("sim-novel".to_string(), "README.md".to_string()),
            (
                "sim-novel".to_string(),
                "Outlines/volume-outline.md".to_string()
            ),
            (
                "sim-novel".to_string(),
                "Outlines/foreshadowing.md".to_string()
            ),
            (
                "sim-novel".to_string(),
                "Outlines/event-index.md".to_string()
            ),
            ("sim-novel".to_string(), "AGENTS.md".to_string()),
        ],
        "the dry run records every intended Work write, in order"
    );
    assert!(
        fx.executor.records_work_artifacts(),
        "the executor stays recording even with a Work artifact home attached"
    );
    assert!(
        lock_transitions(&fx.pool, work_id).await.is_empty(),
        "a dry run takes no Work lock"
    );
}

/// A recording executor whose port refuses the last Work write, so a dry run
/// fails after it recorded the earlier ones. A dry run now runs no database
/// step, so the failure has to come from the port itself.
struct RecordingThenRefusal {
    inner: Arc<WorkspaceCommitExecutor>,
}

#[async_trait]
impl WorkspaceExecutor for RecordingThenRefusal {
    fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
        self.inner.workspace_root()
    }

    async fn validate_work_boundary(
        &self,
        work_root: &Path,
        target: &Path,
    ) -> Result<(), CapabilityError> {
        self.inner.validate_work_boundary(work_root, target).await
    }

    async fn open(
        &self,
        input: WorkspaceOpenInput,
    ) -> Result<WorkspaceOpenOutput, CapabilityError> {
        self.inner.open(input).await
    }

    async fn commit(
        &self,
        input: WorkspaceCommitInput,
    ) -> Result<WorkspaceCommitOutput, CapabilityError> {
        self.inner.commit(input).await
    }

    fn records_work_artifacts(&self) -> bool {
        self.inner.records_work_artifacts()
    }

    async fn commit_work_artifact(
        &self,
        input: WorkArtifactCommitInput,
    ) -> Result<WorkArtifactCommitOutput, CapabilityError> {
        if input.rel_child == "AGENTS.md" {
            return Err(CapabilityError::Forbidden(format!(
                "work '{}' has no works row in the active workspace",
                input.work_ref
            )));
        }
        self.inner.commit_work_artifact(input).await
    }
}

/// A dangling `README.md` at the Work root belongs to the user. A dry run must
/// read that entry as occupied — the scaffold checks `symlink_metadata`, not
/// `Path::exists` — so it records no write for it and does not unlink it when
/// the run fails later.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_failed_simulated_scaffold_leaves_the_work_tree_alone() {
    let fx = simulated_fixture().await;
    let _cwd = CwdGuard::enter(fx.cwd.path());

    let work_id = "wrk_sim_fail_novel";
    works::create_work(&fx.pool, &work_record_with_ref(work_id, "sim-fail-novel"))
        .await
        .expect("works row with a stored ref");

    let work_dir = fx.root.path().join("Works").join("sim-fail-novel");
    std::fs::create_dir_all(&work_dir).expect("work dir");
    let readme = work_dir.join("README.md");
    std::os::unix::fs::symlink("never-written.md", &readme).expect("dangling symlink");
    assert!(!readme.exists(), "the seeded link must dangle");

    let executor: Arc<dyn WorkspaceExecutor> = Arc::new(RecordingThenRefusal {
        inner: Arc::clone(&fx.executor),
    });
    let novel =
        NovelProjectScaffold::with_pool((*fx.pool).clone()).with_workspace_executor(Some(executor));

    let err = novel
        .run(json!({
            "creator_id": CREATOR,
            "work_id": work_id,
            "work_ref": "sim-fail-novel",
            "title": "Failed Simulated Novel",
            "create_world": true,
            "world_title": "Failed Simulated World",
            "total_planned_chapters": 1,
        }))
        .await
        .expect_err("the port refusal behind the recorded writes must fail the dry run");
    assert!(
        matches!(err, CapabilityError::Forbidden(_)),
        "expected the port refusal to propagate, got: {err}"
    );

    let link = std::fs::symlink_metadata(&readme)
        .expect("a failed dry run must leave the pre-existing entry in place");
    assert!(
        link.file_type().is_symlink(),
        "the pre-existing symlink must survive the failed dry run"
    );
    assert_eq!(
        std::fs::read_link(&readme).expect("link target"),
        Path::new("never-written.md"),
        "the link target is untouched"
    );
    // The recording executor lands no bytes, so a materialized `never-written.md`
    // could never appear. What a regressed occupancy check would do instead is
    // treat the dangling link as a free name and record a write for it, which
    // the recorder observes.
    let recorded: Vec<String> = fx
        .executor
        .recorded_work_artifact_mutations()
        .expect("a simulated executor records its Work writes")
        .iter()
        .map(|mutation| mutation.rel_child.clone())
        .collect();
    assert!(
        !recorded.is_empty(),
        "the recorder must have observed the writes after the skipped entry: {recorded:?}"
    );
    assert!(
        recorded.iter().all(|rel_child| rel_child != "README.md"),
        "a dangling entry must be read as occupied, never recorded as a write: {recorded:?}"
    );
    let mut entries: Vec<String> = std::fs::read_dir(&work_dir)
        .expect("work dir readable")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    entries.sort();
    assert_eq!(
        entries,
        vec!["README.md".to_string()],
        "a failed dry run must not add or remove entries in the Work tree"
    );
}
