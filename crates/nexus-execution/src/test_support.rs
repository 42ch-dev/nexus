//! Engine wiring shared by this crate's inline tests.
//!
//! The coordinator and prompt-executor suites both build the same engine:
//! the builtin capability registry, `GraphFlowEngine` over a SQLite session
//! store, and the per-session cancel map the executor and the coordinator
//! both read. Each suite then adds its own graph and drives it. Only the
//! wiring lives here; no test in this module asserts anything.
//!
//! # One provision path
//!
//! `initialized_home` is the only place that creates a test home and its
//! workspace DB. Both entry points delegate to it:
//!
//! - `workflow.rs`'s `fixture()` returns the home and DB path so a test can
//!   open its own pool (25 call sites);
//! - `test_stack()` opens the pool itself for the suites that want the
//!   storage handles directly.
//!
//! The provision keeps `fixture()`'s original semantics: open once to create
//! the schema, close, and release the retained writer guards, so the caller's
//! open starts clean. A suite that needs that intermediate release keeps
//! calling `fixture()`; a suite that wants the handles uses `test_stack()`.
//!
//! # What stays outside
//!
//! `workflow.rs` still spells the capability registry inline at twelve
//! places. The shapes the builders above do not cover:
//!
//! - seven pass a multi-line injected store (`BoundaryFaultStore::new(...)`)
//!   as the engine's store argument; handing that constructor to a builder
//!   would move the fault declaration away from the test that reads it;
//! - two bind the engine as `Arc<dyn OrchestrationEngine>`, so they need a
//!   trait-object return rather than the concrete engine;
//! - one builds over a different storage source entirely
//!   (`MissingRootStorage`), not the suite's own storage handle;
//! - two call `test_engine` but additionally keep a local capability holder
//!   for a later `admit_schedule`; those two are migrated as far as they can
//!   be, the remaining holder is what the registry count still shows.
//!
//! Seven plus two plus one plus two is twelve, matching the count.
//!
//! The first three shapes are a separate batch: each needs a per-site
//! decision about what the test is injecting, not a fifth parameter.
//!
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use graph_flow::SessionStorage;
use nexus_session_storage::run_state::WorkflowStateStore;
use tokio_util::sync::CancellationToken;

/// The per-session cancel map `GraphFlowEngine::set_prompt_executor` and
/// `WorkflowRunCoordinator` share.
pub type SessionCancels = Arc<RwLock<HashMap<String, CancellationToken>>>;

/// A started `GraphFlowEngine` over the given storage, plus its cancel map.
///
/// The engine is returned by value: the coordinator suite wraps it in `Arc`,
/// the prompt-executor suite needs it mutable for `set_prompt_executor`.
pub fn test_engine_and_cancels(
    storage: Arc<dyn SessionStorage>,
    store: Arc<dyn WorkflowStateStore>,
) -> (nexus_orchestration::GraphFlowEngine, SessionCancels) {
    let caps = nexus_capability::CapabilityRegistryHolder::with_registry(Arc::new(
        nexus_capability::CapabilityRegistry::with_builtins(),
    ));
    let engine = nexus_orchestration::GraphFlowEngine::new_with_storage_and_workflow_store(
        storage, store, caps,
    );
    (engine, Arc::new(RwLock::new(HashMap::new())))
}

/// The one workspace provision both entries share.
///
/// In production the home-layout init creates these directories; a test
/// fixture owns the same responsibility. `init_engine_pool` writes
/// `state.db.migration.lock` BESIDE `state.db`, so a missing parent aborts
/// with `NotFound` before any admission runs. The pool is opened once to
/// create the schema, then closed and its retained writer guards released, so
/// the caller's own open starts clean.
pub async fn initialized_home(
    creator: &str,
    slug: &str,
) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_home = tmp.path().to_path_buf();
    let nexus_home = user_home.join(".nexus42");
    std::fs::create_dir_all(&nexus_home).expect("nexus_home dir");
    std::fs::write(
        nexus_home.join("config.toml"),
        format!(
            "active_creator_id = \"{creator}\"\n\
[active_workspace_slug_by_creator]\n\
\"{creator}\" = \"{slug}\""
        ),
    )
    .expect("config.toml");
    std::fs::create_dir_all(nexus_home_layout::operational_workspace_dir(
        &user_home, creator, slug,
    ))
    .expect("operational workspace dir");
    let db_path = nexus_home_layout::workspace_state_db_path(&user_home, creator, slug);
    let guarded = nexus_local_db::init_engine_pool(&db_path)
        .await
        .expect("engine pool init");
    guarded.pool().close().await;
    nexus_local_db::writer_protocol::release_retained_writer_guards(&db_path);
    (tmp, nexus_home, db_path)
}

/// A `GraphFlowEngine` over the given storage, already behind `Arc`.
///
/// The callers differ in what they build around it: some start a session and
/// assert on engine state, others hand it to a `WorkflowRunCoordinator` or a
/// prompt executor. The store handle stays the caller's argument because
/// several callers wrap it to inject a boundary fault, a race or a walk.
pub fn test_engine(
    storage: Arc<dyn SessionStorage>,
    store: Arc<dyn WorkflowStateStore>,
) -> Arc<nexus_orchestration::GraphFlowEngine> {
    let caps = nexus_capability::CapabilityRegistryHolder::with_registry(Arc::new(
        nexus_capability::CapabilityRegistry::with_builtins(),
    ));
    Arc::new(
        nexus_orchestration::GraphFlowEngine::new_with_storage_and_workflow_store(
            storage, store, caps,
        ),
    )
}

/// A temp home with its engine pool and the three storage handles the
/// coordinator suites hand to the engine, the store and the SQLite reader.
///
/// The `_tmp` field keeps the home alive for the test's lifetime.
pub struct TestStack {
    pub _tmp: tempfile::TempDir,
    pub pool: Arc<sqlx::SqlitePool>,
    pub storage: Arc<dyn SessionStorage>,
    pub store: Arc<dyn WorkflowStateStore>,
}

/// Open a temp workspace DB and wrap it in the three storage handles.
pub async fn test_stack() -> TestStack {
    let (tmp, _nexus_home, db_path) = initialized_home("test_creator", "default").await;
    let guarded = nexus_local_db::init_engine_pool(&db_path)
        .await
        .expect("open pool");
    let pool = Arc::new(guarded.clone_pool());
    let sqlite =
        Arc::new(nexus_session_storage::storage::sqlite::SqliteSessionStorage::new(pool.clone()));
    TestStack {
        _tmp: tmp,
        pool,
        storage: sqlite.clone(),
        store: sqlite,
    }
}
