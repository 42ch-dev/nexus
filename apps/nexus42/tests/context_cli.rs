//! `platform context assemble-moment` Stage-0 fragment keywords.
//!
//! The command runs against the direct core with no HTTP service: stored
//! fragment keywords must enter the assembled prompt in-process.

#[path = "common/direct.rs"]
mod direct;
#[path = "common/direct_actor.rs"]
mod direct_actor;

use direct::DirectFixture;
use direct_actor::fixture_creator_id;
use nexus_home_layout::{operational_workspace_dir, workspace_state_db_path};
use nexus_local_db::writer_protocol::release_retained_writer_guards;
use std::path::Path;

/// Insert one creator fragment and release the seed writer before the CLI runs.
async fn seed_fragment(home: &Path, creator_id: &str, keyword: &str) {
    let db_path = workspace_state_db_path(home, creator_id, "default");
    let pool = nexus_local_db::init_engine_pool(&db_path)
        .await
        .expect("workspace pool")
        .clone_pool();
    let keywords = serde_json::json!([keyword]).to_string();
    sqlx::query(
        "INSERT INTO memory_fragments \
         (fragment_id, session_id, creator_id, keywords, summary, created_at, ttl) \
         VALUES ('frag_ctx_1', 'sess_ctx_1', ?, ?, 'Seeded context fragment', \
                 datetime('now'), NULL)",
    )
    .bind(creator_id)
    .bind(keywords)
    .execute(&pool)
    .await
    .expect("seed memory fragment");
    pool.close().await;
    release_retained_writer_guards(&db_path);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn assemble_moment_reads_stored_fragment_keywords_in_process() {
    let fixture = DirectFixture::new().await;
    let creator_id = fixture_creator_id(fixture.home.path());
    let workspace = operational_workspace_dir(fixture.home.path(), &creator_id, "default");

    fixture
        .command()
        .args(["creator", "soul", "init"])
        .current_dir(&workspace)
        .assert()
        .success();

    let world = fixture
        .command()
        .args(["creator", "world", "create", "--title", "Context Keywords"])
        .current_dir(&workspace)
        .output()
        .expect("world create");
    assert!(
        world.status.success(),
        "world create failed: {}",
        String::from_utf8_lossy(&world.stderr)
    );
    let world_id = String::from_utf8_lossy(&world.stdout)
        .split("World created: ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .expect("created world id")
        .to_string();

    seed_fragment(fixture.home.path(), &creator_id, "ctxkeyword").await;

    let assembled = fixture
        .command()
        .args([
            "platform",
            "context",
            "assemble-moment",
            "--world-id",
            &world_id,
        ])
        .current_dir(&workspace)
        .output()
        .expect("assemble-moment");
    assert!(
        assembled.status.success(),
        "assemble-moment failed: {}",
        String::from_utf8_lossy(&assembled.stderr)
    );
    let text = String::from_utf8_lossy(&assembled.stdout);
    assert!(
        text.contains("### Fragment keywords"),
        "missing fragment section: {text}"
    );
    assert!(
        text.contains("ctxkeyword"),
        "missing fragment keyword: {text}"
    );
}
