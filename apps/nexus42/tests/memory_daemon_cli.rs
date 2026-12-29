//! Creator memory review family against the direct-core fixture (v1.193
//! P0-T12).
//!
//! `creator memory capture|review|fragments|pending-list|pending count|
//! pending-show|pending-dismiss` run the REAL `nexus42` binary against a
//! hermetic direct-core home — no daemon fixture, no HTTP client. The capture
//! case takes the command's default timestamp path (no `--created-at`), so the
//! request construction, the queued candidate and its rendering are exercised;
//! the remaining queue rows are seeded through the pinned memory port and every
//! read is the typed core's own bearer operation. `pending-show` walks list
//! pagination (PR #230 Greptile P1) so an ID past the first 50-row page is still
//! found.

#[path = "common/cli_support.rs"]
mod cli_support;
#[path = "common/direct.rs"]
mod direct;
#[path = "common/direct_actor.rs"]
mod direct_actor;

use assert_cmd::cargo::CommandCargoExt;
use cli_support::{stderr, stdout};
use direct::DirectFixture;
use direct_actor::fixture_creator_id;
use nexus_contracts::{CreatePendingReviewRequest, ReviewRequest};
use nexus_core::{CoreAccess, CoreOpenOptions, CoreService, Principal};
use nexus_home_layout::workspace_state_db_path;
use nexus_local_db::writer_protocol::release_retained_writer_guards;
use std::process::{Command, Output};

/// Workspace the fixture materializes and selects.
const WORKSPACE_SLUG: &str = "default";

/// A hermetic direct-core home with one active creator/workspace.
struct MemoryEnv {
    fixture: DirectFixture,
    creator_id: String,
}

impl MemoryEnv {
    /// Run the real `nexus42` binary against this fixture's hermetic `HOME`.
    ///
    /// Same program (`CommandCargoExt::cargo_bin`, runner included), args and
    /// `HOME`/`RUST_LOG` as [`DirectFixture::command`], but captured through
    /// `std::process::Command::output`: std returns an error when reading the
    /// child's output fails, while `assert_cmd`'s wrapper folds a reader
    /// failure into an empty `stdout` and keeps the child's status — which
    /// would surface as a `--json` contract violation instead of a harness
    /// failure. With this path, exit-0 empty stdout means the child really
    /// printed nothing.
    fn cli(&self, args: &[&str]) -> Output {
        Command::cargo_bin("nexus42")
            .expect("nexus42 binary")
            .env("HOME", self.fixture.home.path())
            .env("RUST_LOG", "off")
            .args(args)
            .output()
            .unwrap_or_else(|error| panic!("run nexus42 {args:?}: {error}"))
    }
}

async fn fresh_env() -> MemoryEnv {
    let fixture = DirectFixture::new().await;
    let creator_id = fixture_creator_id(fixture.home.path());
    MemoryEnv {
        fixture,
        creator_id,
    }
}

/// Open the direct-writer core over the fixture home for authorized seeding.
async fn open_seed_core(env: &MemoryEnv) -> (CoreService, Principal) {
    let core = CoreService::open(CoreOpenOptions {
        user_home: env.fixture.home.path().to_path_buf(),
        access: CoreAccess::DirectWriter,
    })
    .await
    .expect("seed core opens on the fixture home");
    let principal = core
        .active_principal()
        .await
        .expect("fixture registers an active principal");
    (core, principal)
}

/// Close the seed core and release its retained writer so the CLI child admits
/// its own workspace claim.
async fn close_seed_core(env: &MemoryEnv, core: CoreService) {
    core.close().await.expect("seed core closes");
    let db_path = workspace_state_db_path(env.fixture.home.path(), &env.creator_id, WORKSPACE_SLUG);
    release_retained_writer_guards(&db_path);
}

/// One research capture request for the fixture creator.
fn pending_capture(
    env: &MemoryEnv,
    index: usize,
    raw_digest: &str,
    created_at: Option<&str>,
) -> CreatePendingReviewRequest {
    serde_json::from_value(serde_json::json!({
        "pending_id": format!("pending_test_{index}"),
        "session_id": format!("sess_test_{index}"),
        "creator_id": env.creator_id.as_str(),
        "world_id": "wld_test_world",
        "task_kind": "research",
        "raw_digest": raw_digest,
        "created_at": created_at,
    }))
    .expect("wire-valid capture body")
}

/// Seed `n` pending-review rows for the fixture creator through the pinned
/// memory port (the same capture path the CLI uses).
async fn seed_pending(env: &MemoryEnv, n: usize) {
    let (core, principal) = open_seed_core(env).await;
    for i in 0..n {
        let digest = format!(
            "Research digest for pending review {i}: a sufficiently long body of \
             informational content that classifies as FragmentOnly for research tasks."
        );
        core.create_pending_review(&principal, pending_capture(env, i, &digest, None))
            .await
            .expect("seed pending review");
    }
    close_seed_core(env, core).await;
}

/// Seed `n` pending-review rows with strictly-decreasing `created_at` so the
/// core's `created_at DESC` page order is deterministic (row `0` newest).
async fn seed_pending_desc(env: &MemoryEnv, n: usize) {
    let (core, principal) = open_seed_core(env).await;
    let base = chrono::Utc::now();
    for i in 0..n {
        let minutes_back = i64::try_from(i).expect("seed count fits in i64");
        let digest = format!(
            "Research digest for pending review {i}: a sufficiently long body of \
             informational content that counts as FragmentOnly for research tasks."
        );
        let created_at = Some((base - chrono::Duration::minutes(minutes_back)).to_rfc3339());
        core.create_pending_review(
            &principal,
            pending_capture(env, i, &digest, created_at.as_deref()),
        )
        .await
        .expect("seed pending review");
    }
    close_seed_core(env, core).await;
}

/// Seed one port-backed memory fragment through capture + review and return
/// its digest (the rendered fragment summary).
async fn seed_port_fragment(env: &MemoryEnv) -> &'static str {
    const DIGEST: &str =
        "A test fragment summary: a sufficiently long research digest that fragments on review.";
    let (core, principal) = open_seed_core(env).await;
    core.create_pending_review(&principal, pending_capture(env, 1, DIGEST, None))
        .await
        .expect("seed pending review");
    let reviewed = core
        .review_memory(
            &principal,
            ReviewRequest {
                creator_id: env.creator_id.clone(),
            },
        )
        .await
        .expect("seed review");
    assert_eq!(reviewed.fragmented, 1, "seed digest must fragment");
    close_seed_core(env, core).await;
    DIGEST
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_count_reports_seeded_depth() {
    let env = fresh_env().await;
    seed_pending(&env, 3).await;

    let out = env.cli(&["creator", "memory", "pending", "count"]);
    assert!(out.status.success(), "count failed: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("3 pending review(s)"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_count_json_emits_dto_verbatim() {
    let env = fresh_env().await;
    seed_pending(&env, 2).await;

    let out = env.cli(&["creator", "memory", "pending", "count", "--json"]);
    assert!(out.status.success(), "count failed: {}", stderr(&out));
    let parsed: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    assert_eq!(parsed["count"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_count_zero_when_empty() {
    let env = fresh_env().await;
    let out = env.cli(&["creator", "memory", "pending", "count"]);
    assert!(out.status.success(), "count failed: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("0 pending review(s)"), "{text}");
}

/// `creator memory capture` runs through the real binary without `--created-at`,
/// and re-running it replays instead of failing (NXM-6 fix round 1, F4/F5).
///
/// The command is the Creator half of the explicit-capture contract: argument
/// parsing, the typed request, the provider candidate and the human rendering
/// are all exercised here, and the default timestamp path is the one the CLI
/// actually takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capture_defaults_timestamp_and_replays_on_retry() {
    let env = fresh_env().await;
    let args = [
        "creator",
        "memory",
        "capture",
        "--pending-id",
        "pend_cli_capture",
        "--session-id",
        "sess_cli_capture",
        "--task-kind",
        "chapter",
        "--digest",
        "The chapter pivots from betrayal to alliance, with causal consequences \
         for three factions.",
    ];

    let out = env.cli(&args);
    assert!(out.status.success(), "capture failed: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("pend_cli_capture"), "{text}");
    assert!(!text.trim_start().starts_with('{'));

    let out = env.cli(&args);
    assert!(
        out.status.success(),
        "capture retry failed: {}",
        stderr(&out)
    );

    let out = env.cli(&["creator", "memory", "pending", "count", "--json"]);
    assert!(out.status.success(), "count failed: {}", stderr(&out));
    let parsed: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    assert_eq!(parsed["count"], 1, "the retry queued nothing new");

    let out = env.cli(&["creator", "memory", "pending-list", "--json"]);
    assert!(
        out.status.success(),
        "pending-list failed: {}",
        stderr(&out)
    );
    let parsed: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    assert_eq!(parsed["items"][0]["pending_id"], "pend_cli_capture");
    assert_eq!(parsed["items"][0]["session_id"], "sess_cli_capture");
    assert_eq!(parsed["items"][0]["task_kind"], "chapter");
    assert!(
        !parsed["items"][0]["created_at"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "the defaulted timestamp renders on the pending row: {parsed}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_drains_small_queue() {
    let env = fresh_env().await;
    seed_pending(&env, 2).await;

    let out = env.cli(&["creator", "memory", "review"]);
    assert!(out.status.success(), "review failed: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("fragmented="), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_json_emits_cumulative_report() {
    let env = fresh_env().await;
    seed_pending(&env, 1).await;

    let out = env.cli(&["creator", "memory", "review", "--json"]);
    assert!(out.status.success(), "review failed: {}", stderr(&out));
    let parsed: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    assert!(parsed["fragmented"].as_i64().unwrap_or(0) >= 1);
    assert_eq!(parsed["has_more"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_empty_queue_prints_no_pending() {
    let env = fresh_env().await;
    let out = env.cli(&["creator", "memory", "review"]);
    assert!(out.status.success(), "review failed: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("No pending memories"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_list_json_emits_dto_verbatim() {
    let env = fresh_env().await;
    seed_pending(&env, 1).await;

    let out = env.cli(&["creator", "memory", "pending-list", "--json"]);
    assert!(
        out.status.success(),
        "pending-list failed: {}",
        stderr(&out)
    );
    let parsed: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    let items = parsed["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["pending_id"], "pending_test_0");
}

// ── fragments --json (AR-83 #3: wire DTO verbatim) ───────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fragments_json_emits_wrapper_dto() {
    let env = fresh_env().await;
    let digest = seed_port_fragment(&env).await;

    let out = env.cli(&["creator", "memory", "fragments", "--json"]);
    assert!(out.status.success(), "fragments failed: {}", stderr(&out));
    let parsed: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    let fragments = parsed["fragments"]
        .as_array()
        .expect("fragments wrapper array");
    assert_eq!(fragments.len(), 1);
    assert!(
        fragments[0]["fragment_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "fragment_id must be present: {parsed}"
    );
    assert_eq!(fragments[0]["summary"], digest);
}

// ── pending-show pagination walk (PR #230 Greptile P1) ────────────────────

/// `pending-show` must find an ID past the first page (50-row default list
/// limit): the leaf walks `pagination.next_cursor` until the ID is found or
/// the pages are exhausted instead of reporting not-found from page 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_show_finds_id_beyond_first_page() {
    let env = fresh_env().await;
    seed_pending_desc(&env, 60).await;

    let out = env.cli(&["creator", "memory", "pending-show", "pending_test_55"]);
    assert!(
        out.status.success(),
        "pending-show failed: {}",
        stderr(&out)
    );
    let text = stdout(&out);
    assert!(text.contains("pending_id: pending_test_55"), "{text}");
    assert!(text.contains("sess_test_55"), "{text}");
}

/// The pagination walk must terminate with the not-found error when the ID
/// does not exist anywhere (bounded loop — no infinite page following).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_show_missing_id_past_first_page_fails_closed() {
    let env = fresh_env().await;
    seed_pending_desc(&env, 60).await;

    let out = env.cli(&[
        "creator",
        "memory",
        "pending-show",
        "pending_does_not_exist",
    ]);
    assert!(!out.status.success(), "missing pending-show must fail");
    let err = stderr(&out);
    assert!(
        err.contains("not found"),
        "stderr should surface not-found: {err}"
    );
}
