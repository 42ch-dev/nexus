//! Shared bootstrap for `nexus-core` integration tests.
//!
//! Two shapes were copied per suite until they drifted: the hermetic `$HOME`
//! (`.nexus42`, `config.toml`, workspace DB path) and the pool opened on it.
//! Each helper below owns one shape; a suite that needs a different one keeps
//! its own function.
//!
//! Every call creates its own tempdir and pool — there is no global pool,
//! cache, or shared mutable state.

#![allow(dead_code)] // one binary per test file; each uses a subset

use std::path::{Path, PathBuf};

use nexus_core::{CoreAccess, CoreOpenOptions, CoreService, Principal};
use nexus_local_db::writer_protocol::{
    init_engine_pool, join_live_engine_pool, GuardedPool, GuardedPoolOptions,
};
use serde::Serialize;
use serde_json::{json, Value};
use spoke_operations::SpokeResult;
use sqlx::SqlitePool;
use tempfile::TempDir;

/// A fresh `$HOME` with the workspace DB path `nexus_home_layout` derives.
pub struct TestHome {
    /// Keeps the tempdir alive for the fixture's lifetime.
    pub _tmp: TempDir,
    /// The `$HOME` handed to `CoreOpenOptions`.
    pub user_home: PathBuf,
    /// The workspace state DB inside `user_home`.
    pub db_path: PathBuf,
}

/// Create the `.nexus42` home, the operational workspace dir and `config.toml`
/// for `creator`'s `workspace_slug`, as a real `nexus42` install would.
pub fn seed_home(creator: &str, workspace_slug: &str) -> TestHome {
    let tmp = TempDir::new().unwrap();
    let user_home = tmp.path().to_path_buf();
    let nexus_home = user_home.join(".nexus42");
    std::fs::create_dir_all(&nexus_home).unwrap();
    std::fs::create_dir_all(nexus_home_layout::operational_workspace_dir(
        &user_home,
        creator,
        workspace_slug,
    ))
    .unwrap();
    std::fs::write(
        nexus_home.join("config.toml"),
        format!(
            "active_creator_id = \"{creator}\"\n\
             [active_workspace_slug_by_creator]\n\
             \"{creator}\" = \"{workspace_slug}\""
        ),
    )
    .unwrap();
    let db_path = nexus_home_layout::workspace_state_db_path(&user_home, creator, workspace_slug);
    TestHome {
        _tmp: tmp,
        user_home,
        db_path,
    }
}

/// The engine-mode pool guarded by `creator`, as a daemon boot opens it.
///
/// The caller keeps the guard: dropping it is what releases the writer
/// admission, so the fixture decides when that happens.
pub async fn engine_pool(db_path: &Path, creator: &str) -> GuardedPool {
    init_engine_pool(db_path, creator, GuardedPoolOptions::default())
        .await
        .unwrap()
}

/// A plain pool over an initialized workspace DB.
pub async fn plain_pool(db_path: &Path) -> SqlitePool {
    nexus_local_db::open_pool(db_path).await.unwrap()
}

/// A read-only pool over `creator`'s `workspace_slug` workspace DB.
pub async fn read_only_pool(user_home: &Path, creator: &str, workspace_slug: &str) -> SqlitePool {
    let db_path = nexus_home_layout::workspace_state_db_path(user_home, creator, workspace_slug);
    nexus_local_db::open_pool_read_only(&db_path)
        .await
        .expect("open read-only pool")
}

/// Join the live engine admission a booted core already holds.
pub async fn live_write_pool(db_path: &Path) -> (GuardedPool, SqlitePool) {
    let engine = join_live_engine_pool(db_path, GuardedPoolOptions::default())
        .await
        .unwrap()
        .expect("live engine pool");
    let pool = engine.clone_pool();
    (engine, pool)
}

/// Open a core as the engine owner and resolve its active principal.
///
/// Every suite that seeds actors or memory opens through this shape; the
/// `Env` each one keeps differs, but the access class and the principal
/// handshake do not.
pub async fn open_core(user_home: &Path) -> (CoreService, Principal) {
    let core = CoreService::open(CoreOpenOptions {
        user_home: user_home.to_path_buf(),
        access: CoreAccess::EngineOwner,
        memory: None,
    })
    .await
    .unwrap();
    let principal = core.active_principal().await.unwrap();
    (core, principal)
}

/// The `work_locked:<work_id>:<holder>` resource a runtime lock reports.
///
/// Content and Work mutations refuse through the same shape, so one assertion
/// owns it rather than one per owner suite.
pub fn assert_lock_conflict(resource: &str, work_id: &str, holder: &str) {
    assert!(
        resource.starts_with("work_locked:"),
        "lock conflict class: {resource}"
    );
    assert!(
        resource.contains(work_id),
        "lock conflict must name the Work: {resource}"
    );
    assert!(
        resource.contains(holder),
        "lock conflict must name the current holder: {resource}"
    );
}

/// Project a port result onto ONE assertion shape: the success payload, or the
/// refusal as the wire carries it. Refusals must arrive as `SpokeResult::Reject`
/// (§14.1), so both channels are readable here without encoding either as a
/// success.
pub fn wire<T: Serialize>(result: &SpokeResult<T>) -> Value {
    match result {
        SpokeResult::Ok(value) => serde_json::to_value(value).expect("serializable response"),
        SpokeResult::Reject(reject) => json!({
            "error": {
                "code": reject.code.as_str(),
                "details": reject
                    .details
                    .clone()
                    .map_or(Value::Null, Value::Object),
                "message": reject.message,
            }
        }),
    }
}

// The memory wire's two assertion primitives. Every memory suite reads a
// port result through `wire` (success payload or refusal), so these read the
// refusal's `code`/`details` and a committed receipt the same way.

/// The refusal code of a wire-shaped memory error.
pub fn error_code(body: &Value) -> &str {
    body["error"]["code"]
        .as_str()
        .unwrap_or_else(|| panic!("expected a memory error, got {body}"))
}

/// The refusal details of a wire-shaped memory error.
pub fn error_details(body: &Value) -> &Value {
    &body["error"]["details"]
}

/// The `retry_class` inside a memory refusal's details.
pub fn retry_class(body: &Value) -> &str {
    error_details(body)["retry_class"]
        .as_str()
        .unwrap_or_else(|| panic!("expected details.retry_class, got {body}"))
}

/// A committed receipt, as the wire sees it (§6.10).
pub fn receipt(body: &Value) -> &Value {
    assert_eq!(
        body["status"], "committed",
        "expected a committed receipt, got {body}"
    );
    body
}
