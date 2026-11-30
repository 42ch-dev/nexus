//! Engine wiring shared by this crate's inline tests.
//!
//! The coordinator and prompt-executor suites both build the same engine:
//! the builtin capability registry, `GraphFlowEngine` over a SQLite session
//! store, and the per-session cancel map the executor and the coordinator
//! both read. Each suite then adds its own graph and drives it. Only the
//! wiring lives here; no test in this module asserts anything.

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

/// A temp home with its engine pool and the three storage handles the
/// coordinator suites hand to the engine, the store and the SQLite reader.
///
/// Replaces the ten-line open in each suite; the `_tmp` field keeps the home
/// alive for the test's lifetime.
pub struct TestStack {
    pub _tmp: tempfile::TempDir,
    pub pool: Arc<sqlx::SqlitePool>,
    pub storage: Arc<dyn SessionStorage>,
    pub store: Arc<dyn WorkflowStateStore>,
}

/// Open a temp workspace DB and wrap it in the three storage handles.
pub async fn test_stack() -> TestStack {
    let tmp = tempfile::tempdir().expect("tempdir");
    let user_home = tmp.path().to_path_buf();
    let nexus_home = user_home.join(".nexus42");
    std::fs::create_dir_all(&nexus_home).expect("nexus_home dir");
    std::fs::write(
        nexus_home.join("config.toml"),
        "active_creator_id = \"test_creator\"\n\
[active_workspace_slug_by_creator]\n\
\"test_creator\" = \"default\"",
    )
    .expect("config.toml");
    std::fs::create_dir_all(nexus_home_layout::operational_workspace_dir(
        &user_home,
        "test_creator",
        "default",
    ))
    .expect("operational dir");
    let db_path = nexus_home_layout::workspace_state_db_path(&user_home, "test_creator", "default");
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
