//! Black-box Write Lint enforcement tests for all 6 Core memory write entry points.
//!
//! Every entry point must reject secret leaks (without echoing the secret),
//! illegal control characters, blank/placeholder content, and oversized text
//! (>65,536 bytes for non-document fields) BEFORE writing any row or mutating
//! an existing row.

use nexus_contracts::daemon_api::characters::memory::capture_character_pending_review_request::CaptureCharacterPendingReviewRequest;
use nexus_contracts::daemon_api::memory::create_pending_review_request::CreatePendingReviewRequest;
use nexus_core::{CoreError, CoreService, Principal};
use nexus_local_db::kb_store::seed::{world_with, WorldSeed};
use nexus_local_db::{
    create_character_with_initial_binding, ensure_creator_row, CreateCharacterParams,
};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tempfile::TempDir;

mod common;

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WORLD: &str = "wld_write_lint";
const SESSION: &str = "ses_write_lint";
const SECRET_TOKEN: &str = "sk-liveSecretTokenValue9876543210";
const CONTROL_CHAR_TEXT: &str = "valid prefix\x07bad suffix";
const OVERSIZED_LEN: usize = 65_537;

struct Env {
    _tmp: TempDir,
    user_home: std::path::PathBuf,
    character_id: String,
    binding_id: String,
}

fn dto<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("wire-valid payload")
}

async fn seed_env() -> Env {
    let common::TestHome {
        _tmp: tmp,
        user_home,
        db_path,
    } = common::seed_home(CREATOR, "default");
    let (character_id, binding_id) = {
        let guarded = common::engine_pool(&db_path, CREATOR).await;
        let pool = guarded.clone_pool();
        ensure_creator_row(&pool, CREATOR, "Owner").await.unwrap();
        world_with(
            &pool,
            WorldSeed::new(WORLD, CREATOR, "Write Lint World", "write-lint-world")
                .with_workspace_id("wrk"),
        )
        .await;
        let created = create_character_with_initial_binding(
            &pool,
            CreateCharacterParams {
                owner_creator_id: CREATOR,
                display_name: "Ada",
                image_uri: None,
                persona_json: "{}",
                world_id: WORLD,
                world_sheet_entry_id: None,
            },
        )
        .await
        .unwrap();
        pool.close().await;
        (created.character.character_id, created.binding.binding_id)
    };
    Env {
        _tmp: tmp,
        user_home,
        character_id,
        binding_id,
    }
}

async fn open_core(env: &Env) -> (CoreService, Principal) {
    common::open_core(&env.user_home).await
}

async fn count_table(pool: &SqlitePool, table: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {table}");
    let (count,): (i64,) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_one(pool)
        .await
        .unwrap();
    count
}

fn assert_lint_rejected(err: CoreError, expected_rule: &str, secret_to_forbid: Option<&str>) {
    let display = err.to_string();
    let debug = format!("{err:?}");
    match err {
        CoreError::ActorInput(ref message) => {
            assert!(
                message.contains("WRITE_LINT_FAILED"),
                "expected WRITE_LINT_FAILED, got: {message}"
            );
            assert!(
                message.contains(expected_rule),
                "expected rule '{expected_rule}', got: {message}"
            );
        }
        other => panic!("expected CoreError::ActorInput with WRITE_LINT_FAILED, got: {other:?}"),
    }
    if let Some(secret) = secret_to_forbid {
        assert!(
            !display.contains(secret),
            "Display leaked secret: {display}"
        );
        assert!(!debug.contains(secret), "Debug leaked secret: {debug}");
    }
}

fn creator_capture(pending_id: &str, digest: &str) -> CreatePendingReviewRequest {
    dto(json!({
        "pending_id": pending_id,
        "session_id": SESSION,
        "creator_id": CREATOR,
        "world_id": WORLD,
        "task_kind": "chapter",
        "raw_digest": digest,
    }))
}

fn character_capture(
    pending_id: &str,
    binding_id: &str,
    digest: &str,
) -> CaptureCharacterPendingReviewRequest {
    dto(json!({
        "pending_id": pending_id,
        "session_id": SESSION,
        "binding_id": binding_id,
        "task_kind": "chapter",
        "raw_digest": digest,
    }))
}

#[tokio::test]
async fn create_pending_review_rejects_bad_content_without_writing() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let pool = core.pool().clone();

    let candidates_before = count_table(&pool, "memory_candidates").await;

    let err = core
        .create_pending_review(
            &principal,
            creator_capture("p_secret", &format!("token is {SECRET_TOKEN}")),
        )
        .await
        .expect_err("secret must be rejected");
    assert_lint_rejected(err, "secret_leak", Some(SECRET_TOKEN));

    let err = core
        .create_pending_review(&principal, creator_capture("p_ctrl", CONTROL_CHAR_TEXT))
        .await
        .expect_err("control char must be rejected");
    assert_lint_rejected(err, "illegal_control_char", None);

    let err = core
        .create_pending_review(&principal, creator_capture("p_blank", "   \n\t  "))
        .await
        .expect_err("blank content must be rejected");
    assert_lint_rejected(err, "blank_content", None);

    let err = core
        .create_pending_review(&principal, creator_capture("p_todo", "TODO TBD"))
        .await
        .expect_err("placeholder must be rejected");
    assert_lint_rejected(err, "placeholder_content", None);

    let err = core
        .create_pending_review(
            &principal,
            creator_capture("p_big", &"a".repeat(OVERSIZED_LEN)),
        )
        .await
        .expect_err("oversized digest must be rejected");
    // validate_capture_fields or lint_memory_write rejects >64KiB
    match err {
        CoreError::ActorInput(_) => {}
        other => panic!("expected ActorInput for oversized digest, got: {other:?}"),
    }

    assert_eq!(
        count_table(&pool, "memory_candidates").await,
        candidates_before,
        "rejected creator captures must write zero candidate rows"
    );
}

#[tokio::test]
async fn capture_character_pending_review_rejects_bad_content_without_writing() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let pool = core.pool().clone();

    let candidates_before = count_table(&pool, "memory_candidates").await;

    let err = core
        .capture_character_pending_review(
            &principal,
            env.character_id.clone(),
            character_capture(
                "cp_secret",
                &env.binding_id,
                &format!("bearer {SECRET_TOKEN}"),
            ),
        )
        .await
        .expect_err("secret must be rejected");
    assert_lint_rejected(err, "secret_leak", Some(SECRET_TOKEN));

    let err = core
        .capture_character_pending_review(
            &principal,
            env.character_id.clone(),
            character_capture("cp_ctrl", &env.binding_id, CONTROL_CHAR_TEXT),
        )
        .await
        .expect_err("control char must be rejected");
    assert_lint_rejected(err, "illegal_control_char", None);

    let err = core
        .capture_character_pending_review(
            &principal,
            env.character_id.clone(),
            character_capture("cp_blank", &env.binding_id, "   "),
        )
        .await
        .expect_err("blank content must be rejected");
    assert_lint_rejected(err, "blank_content", None);

    let err = core
        .capture_character_pending_review(
            &principal,
            env.character_id.clone(),
            character_capture("cp_todo", &env.binding_id, "TODO"),
        )
        .await
        .expect_err("placeholder must be rejected");
    assert_lint_rejected(err, "placeholder_content", None);

    assert_eq!(
        count_table(&pool, "memory_candidates").await,
        candidates_before,
        "rejected character captures must write zero candidate rows"
    );
}

#[tokio::test]
async fn create_and_update_creator_memory_reject_bad_content_without_mutation() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let pool = core.pool().clone();
    let records_before = count_table(&pool, "memory_records").await;

    // Create rejects all invalid shapes with zero rows written.
    let err = core
        .create_creator_memory(
            &principal,
            "lint-secret",
            "custom",
            &format!("api_key={SECRET_TOKEN}"),
        )
        .await
        .expect_err("secret must be rejected");
    assert_lint_rejected(err, "secret_leak", Some(SECRET_TOKEN));

    let err = core
        .create_creator_memory(&principal, "lint-ctrl", "custom", CONTROL_CHAR_TEXT)
        .await
        .expect_err("control char must be rejected");
    assert_lint_rejected(err, "illegal_control_char", None);

    let err = core
        .create_creator_memory(&principal, "lint-blank", "custom", "   ")
        .await
        .expect_err("blank content must be rejected");
    assert_lint_rejected(err, "blank_content", None);

    let err = core
        .create_creator_memory(&principal, "lint-todo", "custom", "TBD.")
        .await
        .expect_err("placeholder must be rejected");
    assert_lint_rejected(err, "placeholder_content", None);

    let err = core
        .create_creator_memory(&principal, "lint-big", "custom", &"x".repeat(OVERSIZED_LEN))
        .await
        .expect_err("oversized body must be rejected");
    assert_lint_rejected(err, "text_too_long", None);

    assert_eq!(
        count_table(&pool, "memory_records").await,
        records_before,
        "rejected creates must write zero rows"
    );

    // Seed one valid record, then assert update rejects bad content and leaves row unchanged.
    assert!(core
        .create_creator_memory(&principal, "clean-note", "custom", "Original clean memory.")
        .await
        .expect("clean create"));
    let original = core
        .get_creator_memory(&principal, "clean-note")
        .await
        .unwrap()
        .expect("created record");
    let original_json = serde_json::to_value(&original).unwrap();

    let err = core
        .update_creator_memory(
            &principal,
            "clean-note",
            &format!("leaked {SECRET_TOKEN}"),
            None,
        )
        .await
        .expect_err("secret update must be rejected");
    assert_lint_rejected(err, "secret_leak", Some(SECRET_TOKEN));

    let err = core
        .update_creator_memory(&principal, "clean-note", CONTROL_CHAR_TEXT, None)
        .await
        .expect_err("control char update must be rejected");
    assert_lint_rejected(err, "illegal_control_char", None);

    let err = core
        .update_creator_memory(&principal, "clean-note", "", None)
        .await
        .expect_err("blank update must be rejected");
    assert_lint_rejected(err, "blank_content", None);

    let err = core
        .update_creator_memory(&principal, "clean-note", "TODO", None)
        .await
        .expect_err("placeholder update must be rejected");
    assert_lint_rejected(err, "placeholder_content", None);

    let err = core
        .update_creator_memory(&principal, "clean-note", &"y".repeat(OVERSIZED_LEN), None)
        .await
        .expect_err("oversized update must be rejected");
    assert_lint_rejected(err, "text_too_long", None);

    let after = core
        .get_creator_memory(&principal, "clean-note")
        .await
        .unwrap()
        .expect("record still exists");
    assert_eq!(
        serde_json::to_value(&after).unwrap(),
        original_json,
        "rejected updates must leave existing row untouched"
    );
}

#[tokio::test]
async fn set_creator_soul_and_push_personality_reject_bad_content_without_mutation() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let pool = core.pool().clone();

    let profiles_before = count_table(&pool, "memory_profiles").await;
    let records_before = count_table(&pool, "memory_records").await;

    // SOUL rejections
    let err = core
        .set_creator_soul(&principal, &format!("secret {SECRET_TOKEN}"), None)
        .await
        .expect_err("secret soul must be rejected");
    assert_lint_rejected(err, "secret_leak", Some(SECRET_TOKEN));

    let err = core
        .set_creator_soul(&principal, CONTROL_CHAR_TEXT, None)
        .await
        .expect_err("control char soul must be rejected");
    assert_lint_rejected(err, "illegal_control_char", None);

    let err = core
        .set_creator_soul(&principal, "   ", None)
        .await
        .expect_err("blank soul must be rejected");
    assert_lint_rejected(err, "blank_content", None);

    let err = core
        .set_creator_soul(&principal, "TODO", None)
        .await
        .expect_err("placeholder soul must be rejected");
    assert_lint_rejected(err, "placeholder_content", None);

    let err = core
        .set_creator_soul(&principal, &"s".repeat(OVERSIZED_LEN), None)
        .await
        .expect_err("oversized soul must be rejected");
    assert_lint_rejected(err, "text_too_long", None);

    assert_eq!(
        count_table(&pool, "memory_profiles").await,
        profiles_before,
        "rejected soul writes must write zero profile rows"
    );

    // Personality push rejections
    let err = core
        .push_creator_personality(&principal, &format!("secret {SECRET_TOKEN}"))
        .await
        .expect_err("secret personality must be rejected");
    assert_lint_rejected(err, "secret_leak", Some(SECRET_TOKEN));

    let err = core
        .push_creator_personality(&principal, CONTROL_CHAR_TEXT)
        .await
        .expect_err("control char personality must be rejected");
    assert_lint_rejected(err, "illegal_control_char", None);

    let err = core
        .push_creator_personality(&principal, "   ")
        .await
        .expect_err("blank personality must be rejected");
    assert_lint_rejected(err, "blank_content", None);

    let err = core
        .push_creator_personality(&principal, "TBD")
        .await
        .expect_err("placeholder personality must be rejected");
    assert_lint_rejected(err, "placeholder_content", None);

    let err = core
        .push_creator_personality(&principal, &"p".repeat(OVERSIZED_LEN))
        .await
        .expect_err("oversized personality must be rejected");
    assert_lint_rejected(err, "text_too_long", None);

    assert_eq!(
        count_table(&pool, "memory_records").await,
        records_before,
        "rejected personality pushes must write zero record rows"
    );
}
