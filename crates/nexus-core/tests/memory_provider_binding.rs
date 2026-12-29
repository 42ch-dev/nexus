//! The open's pinned `MindCore` memory port and its open/close lifecycle.
//!
//! The port is crate-private, so these regressions drive it through the public
//! open surface: the local default serves memory, close is idempotent, and a
//! confirmed close releases every admission the open took.

use std::fs;
use std::path::PathBuf;

use nexus_core::{CoreAccess, CoreError, CoreOpenOptions, CoreService};
use nexus_creator_memory::mindcore::LOCAL_SPACE_ID;
use nexus_local_db::writer_protocol::{join_live_engine_pool, GuardedPoolOptions};
use serde_json::json;
use spoke_operations::{spoke_schemas, SpokeResult};
use tempfile::TempDir;

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Env {
    _tmp: TempDir,
    user_home: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().expect("temp home");
        let user_home = tmp.path().to_path_buf();
        fs::create_dir_all(user_home.join(".nexus42")).expect("nexus home");
        fs::create_dir_all(nexus_home_layout::operational_workspace_dir(
            &user_home, CREATOR, "default",
        ))
        .expect("workspace dir");
        fs::write(
            user_home.join(".nexus42").join("config.toml"),
            format!(
                "active_creator_id = \"{CREATOR}\"\n\
                 [active_workspace_slug_by_creator]\n\
                 \"{CREATOR}\" = \"default\"\n"
            ),
        )
        .expect("seed config");
        Self {
            _tmp: tmp,
            user_home,
        }
    }

    fn options(&self, access: CoreAccess) -> CoreOpenOptions {
        CoreOpenOptions {
            user_home: self.user_home.clone(),
            access,
        }
    }

    fn db_path(&self) -> PathBuf {
        nexus_home_layout::workspace_state_db_path(&self.user_home, CREATOR, "default")
    }
}

fn spoke_principal() -> spoke_schemas::Principal {
    serde_json::from_value(json!({ "principal_id": CREATOR, "extensions": {} }))
        .expect("wire-valid principal")
}

/// The space the pinned port serves: `describe` answers on the pinned port and
/// the workspace holds the single provisioned local default space.
async fn pinned_space_id(core: &CoreService) -> String {
    match core
        .memory_port_for_test()
        .expect("pinned port")
        .describe(
            &spoke_principal(),
            serde_json::from_value(json!({})).expect("wire-valid request"),
        )
        .await
    {
        SpokeResult::Ok(_) => {}
        SpokeResult::Reject(reject) => {
            panic!(
                "describe refused: {}: {}",
                reject.code.as_str(),
                reject.message
            )
        }
    }
    sqlx::query_scalar("SELECT space_id FROM memory_spaces ORDER BY space_id LIMIT 1")
        .fetch_one(core.pool())
        .await
        .expect("the local default space is provisioned")
}

/// Probe a write through the pinned port: `Ok` proves the port is writable, a
/// refusal proves it is read-only.
async fn probe_write(
    core: &CoreService,
) -> SpokeResult<spoke_schemas::MemorySubjectsEnsureResponse> {
    core.memory_port_for_test()
        .expect("pinned port")
        .ensure_subject(
            &spoke_principal(),
            serde_json::from_value(json!({
                "space_id": LOCAL_SPACE_ID,
                "subject_id": "sbj_write_probe",
            }))
            .expect("wire-valid request"),
        )
        .await
}

/// The local default opens and really serves the memory family.
#[tokio::test]
async fn open_pins_the_local_default_and_serves_memory() {
    let env = Env::new();
    let core = CoreService::open(env.options(CoreAccess::EngineOwner))
        .await
        .expect("local default");
    let principal = core.active_principal().await.expect("principal");

    assert_eq!(pinned_space_id(&core).await, LOCAL_SPACE_ID);
    assert!(
        matches!(probe_write(&core).await, SpokeResult::Ok(_)),
        "an engine owner pins a writable port"
    );
    assert_eq!(
        core.count_pending_reviews(&principal)
            .await
            .expect("provider read")
            .count,
        0
    );

    let report = core.close().await.expect("close");
    assert!(report.cleanup_confirmed);
}

/// Close is idempotent: every caller observes the ONE settled report, memory
/// access refuses through the closing barrier, and the home opens again.
#[tokio::test]
async fn close_is_idempotent_and_releases_the_binding() {
    let env = Env::new();
    let core = CoreService::open(env.options(CoreAccess::EngineOwner))
        .await
        .expect("local default");

    let first = core.close().await.expect("first close");
    let second = core.close().await.expect("second close");
    assert_eq!(first.state, second.state);
    assert_eq!(first.cleanup_confirmed, second.cleanup_confirmed);
    assert!(first.cleanup_confirmed, "the drain settled");
    assert!(matches!(
        core.memory_port_for_test(),
        Err(CoreError::Closing)
    ));

    let reopened = CoreService::open(env.options(CoreAccess::EngineOwner))
        .await
        .expect("a closed service released its home");
    assert_eq!(pinned_space_id(&reopened).await, LOCAL_SPACE_ID);
    reopened.close().await.expect("close");
}

/// A confirmed close must release its direct admission: no shared writer lock
/// may survive the close, and repeated opens must not accumulate admissions.
#[tokio::test]
async fn confirmed_close_releases_the_local_providers_direct_admission() {
    let env = Env::new();
    for _ in 0..3 {
        let core = CoreService::open(env.options(CoreAccess::EngineOwner))
            .await
            .expect("local default");
        let principal = core.active_principal().await.expect("principal");
        assert_eq!(
            core.count_pending_reviews(&principal)
                .await
                .expect("read")
                .count,
            0
        );
        assert!(core.close().await.expect("close").cleanup_confirmed);

        let fence = nexus_local_db::writer_protocol::acquire_store_reset_fence(&env.db_path())
            .expect("a confirmed close releases every writer admission it opened");
        drop(fence);
    }
}

/// A normal close settles the provider's own pool, so a genuinely pending
/// guarded migration runs afterwards instead of waiting on a pool no one can
/// use.
#[tokio::test]
async fn pending_guarded_migration_runs_after_a_normal_provider_close() {
    let env = Env::new();
    let core = CoreService::open(env.options(CoreAccess::EngineOwner))
        .await
        .expect("local default");
    let principal = core.active_principal().await.expect("principal");
    assert_eq!(
        core.count_pending_reviews(&principal)
            .await
            .expect("read")
            .count,
        0
    );
    assert!(core.close().await.expect("close").cleanup_confirmed);

    let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}?mode=rwc", env.db_path().display()))
        .await
        .expect("raw pool");
    let dropped = sqlx::query("DELETE FROM _sqlx_migrations WHERE version = ?")
        .bind(20_260_914_000_001_i64)
        .execute(&pool)
        .await
        .expect("drop the applied row")
        .rows_affected();
    assert_eq!(dropped, 1, "the pinned idempotent migration is applied");
    pool.close().await;

    nexus_local_db::writer_protocol::run_guarded_migrations(&env.db_path())
        .await
        .expect("a pending guarded migration runs after the provider closed");
}

/// A confirmed `DirectWriter` close ends only that open's claim: the live
/// `EngineOwner`'s retained admission (and a later creator join) survives.
#[tokio::test]
async fn successful_direct_writer_close_keeps_a_live_engine_owner_joinable() {
    let env = Env::new();
    let engine = CoreService::open(env.options(CoreAccess::EngineOwner))
        .await
        .expect("live engine owner");
    let principal = engine.active_principal().await.expect("principal");
    assert_eq!(
        engine
            .count_pending_reviews(&principal)
            .await
            .expect("read")
            .count,
        0
    );

    let direct = CoreService::open(env.options(CoreAccess::DirectWriter))
        .await
        .expect("a direct writer opens beside the engine owner");
    assert!(direct.close().await.expect("close").cleanup_confirmed);

    let joined = CoreService::open(env.options(CoreAccess::EngineOwner))
        .await
        .expect("a confirmed direct close must not erase the live engine admission");
    let joined_principal = joined.active_principal().await.expect("principal");
    assert_eq!(
        joined
            .count_pending_reviews(&joined_principal)
            .await
            .expect("read")
            .count,
        0
    );
    assert!(joined.close().await.expect("close").cleanup_confirmed);
    assert_eq!(
        engine
            .count_pending_reviews(&principal)
            .await
            .expect("read")
            .count,
        0,
        "the live engine owner still serves memory after the direct close"
    );
    assert!(engine.close().await.expect("close").cleanup_confirmed);
}

/// An engine creator that goes away after another open joined must leave that
/// adopter's admission — and further joins — intact, and the last claim must
/// release the registry entry instead of leaking it.
#[tokio::test]
async fn creator_close_keeps_a_joined_adopter_and_a_third_join() {
    let env = Env::new();
    let creator = CoreService::open(env.options(CoreAccess::EngineOwner))
        .await
        .expect("engine creator");
    let adopter = CoreService::open(env.options(CoreAccess::EngineOwner))
        .await
        .expect("a second engine open joins the live admission");
    let adopter_principal = adopter.active_principal().await.expect("principal");
    assert_eq!(
        adopter
            .count_pending_reviews(&adopter_principal)
            .await
            .expect("read")
            .count,
        0
    );

    assert!(creator.close().await.expect("close").cleanup_confirmed);

    let third = CoreService::open(env.options(CoreAccess::EngineOwner))
        .await
        .expect("a third open still joins the surviving admission");
    let third_principal = third.active_principal().await.expect("principal");
    assert_eq!(
        third
            .count_pending_reviews(&third_principal)
            .await
            .expect("read")
            .count,
        0
    );

    assert!(third.close().await.expect("close").cleanup_confirmed);
    assert!(adopter.close().await.expect("close").cleanup_confirmed);
    assert!(
        join_live_engine_pool(&env.db_path(), GuardedPoolOptions::default())
            .await
            .expect("retained guard probe")
            .is_none(),
        "the last claim released the retained admission"
    );
    let reopened = CoreService::open(env.options(CoreAccess::EngineOwner))
        .await
        .expect("a later open takes a fresh admission");
    assert!(reopened.close().await.expect("close").cleanup_confirmed);
}
