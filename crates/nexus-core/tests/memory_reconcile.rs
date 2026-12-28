//! §5.2/D-10 SQL+file reconciliation (C-113): both crash windows, staged
//! publish, bounded recovery, quarantine, and the journal migration.
//!
//! Every scenario runs on a temp nexus home. The crash windows are injected
//! through the provider's `test-hooks` seams — the same shape the round-A
//! commit-boundary proof uses — so they are deterministic, never timing-based:
//!
//! * `inject_commit_fault(false)` stops the effect transaction *before* its
//!   COMMIT (the journal never exists);
//! * `inject_commit_fault(true)` stops it *after* COMMIT (the journal intent is
//!   committed, no file effect ran);
//! * `inject_file_fault(false)` stops after the hidden staged write, before the
//!   publish rename;
//! * `inject_file_fault(true)` stops after the publish rename, before the
//!   journal is settled;
//! * `inject_settle_fault(..)` fails the post-commit settlement itself.
//!
//! A crash is simulated by dropping the provider and reopening it; `provision`
//! runs the bounded recovery pass on every open. Until that pass settles an
//! intent, the receipt of the crashed operation stays `pending`: both the
//! same-key replay and `memory.receipts.get` report the pending state.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nexus_memory_provider::LocalMemoryProvider;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use spoke_operations::spoke_schemas as schemas;
use spoke_operations::MemoryPort;
use tempfile::TempDir;

mod common;

use common::{error_code, error_details, receipt, retry_class, wire};

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SPACE: &str = "spc_local_default";
const SUBJECT: &str = "sbj_mira";
const KIND: &str = "nexus.custom";
const TEXT: &str = "Mira promised to return before the northern gate opens at dawn.";
const UPDATED: &str = "Mira promised to return before the western gate opens at dusk.";
const THIRD: &str = "Mira promised nothing; the northern route stayed closed all winter.";
const OTHER: &str = "ctr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// The workspace publication lock file at the projection root. Spelled here
/// because the provider keeps it private; a rename surfaces as a broken
/// [`files_under`] expectation, not as a silently skipped file.
const PUBLISH_LOCK_FILE: &str = ".memory-publish.lock";
/// Marks the re-executed child of the cross-process flock regression.
const FLOCK_CHILD_ENV: &str = "NEXUS_MEMORY_PUBLISH_FLOCK_CHILD";
/// The cross-process test's name, for the child's exact filter and the parent's
/// wait on the child's handshake.
const FLOCK_CHILD_TEST: &str = "another_process_holding_the_workspace_flock_blocks_publication";

struct Env {
    _tmp: TempDir,
    user_home: PathBuf,
    db_path: PathBuf,
}

fn seed_env() -> Env {
    let tmp = TempDir::new().unwrap();
    let user_home = tmp.path().to_path_buf();
    std::fs::create_dir_all(user_home.join(".nexus42")).unwrap();
    let db_path = nexus_home_layout::workspace_state_db_path(&user_home, CREATOR, "default");
    Env {
        _tmp: tmp,
        user_home,
        db_path,
    }
}

async fn open_provider(env: &Env) -> LocalMemoryProvider {
    LocalMemoryProvider::open(env.user_home.clone(), CREATOR, "default")
        .await
        .expect("provider open")
}

fn principal(id: &str) -> schemas::Principal {
    dto(json!({ "principal_id": id, "extensions": {} }))
}

fn admin() -> schemas::Principal {
    principal(CREATOR)
}

fn dto<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("wire-valid payload")
}

async fn ensure(provider: &LocalMemoryProvider) {
    wire(
        &provider
            .ensure_subject(
                &admin(),
                dto(json!({ "space_id": SPACE, "subject_id": SUBJECT })),
            )
            .await,
    );
}

fn record_create_request(key: &str, text: &str) -> schemas::MemoryRecordsCreateRequest {
    dto(json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "kind": KIND,
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
    }))
}

fn record_get_request(record_id: &str) -> schemas::MemoryRecordsGetRequest {
    dto(json!({ "space_id": SPACE, "record_id": record_id }))
}

fn records_list_request() -> schemas::MemoryRecordsListRequest {
    dto(json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
    }))
}

fn recall_request(max_items: u64) -> schemas::MemoryRecallRequest {
    dto(json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
        "budget": { "max_items": max_items },
    }))
}

fn capture_request(key: &str) -> schemas::MemoryCaptureRequest {
    dto(json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "content": { "text": TEXT },
        "capture_scope": { "visibility": "shared" },
        "source_context_ids": [],
        "idempotency_key": key,
    }))
}

fn review_request(key: &str, candidate_id: &str) -> schemas::MemoryCandidatesReviewRequest {
    dto(json!({
        "space_id": SPACE,
        "candidate_id": candidate_id,
        "expected_revision": 1,
        "decision": { "action": "promote" },
        "idempotency_key": key,
    }))
}

fn dismiss_request(key: &str, candidate_id: &str) -> schemas::MemoryCandidatesDismissRequest {
    dto(json!({
        "space_id": SPACE,
        "candidate_id": candidate_id,
        "expected_revision": 1,
        "reason": "superseded",
        "idempotency_key": key,
    }))
}

fn profile_update_request(key: &str, body: &str) -> schemas::MemoryProfileUpdateRequest {
    dto(json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "profile_kind": "personality",
        "expected_revision": null,
        "document": { "format": "markdown", "body": body },
        "idempotency_key": key,
    }))
}

fn profile_revise_request(key: &str, body: &str) -> schemas::MemoryProfileUpdateRequest {
    dto(json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "profile_kind": "personality",
        "expected_revision": 1,
        "document": { "format": "markdown", "body": body },
        "idempotency_key": key,
    }))
}

fn update_request(
    key: &str,
    record_id: &str,
    revision: u64,
    text: &str,
) -> schemas::MemoryRecordsUpdateRequest {
    dto(json!({
        "space_id": SPACE,
        "record_id": record_id,
        "expected_revision": revision,
        "content": { "text": text },
        "idempotency_key": key,
    }))
}

fn delete_request(
    key: &str,
    record_id: &str,
    revision: u64,
) -> schemas::MemoryRecordsDeleteRequest {
    dto(json!({
        "space_id": SPACE,
        "record_id": record_id,
        "expected_revision": revision,
        "reason": "superseded",
        "idempotency_key": key,
    }))
}

fn candidate_get_request(candidate_id: &str) -> schemas::MemoryCandidatesGetRequest {
    dto(json!({ "space_id": SPACE, "candidate_id": candidate_id }))
}

fn receipts_get_request(receipt_id: &str) -> schemas::MemoryReceiptsGetRequest {
    dto(json!({ "space_id": SPACE, "receipt_id": receipt_id }))
}

/// Every regular file under the provider's projection root, as sorted paths
/// relative to it. A missing root is the honest-empty case. The workspace
/// publication lock is infrastructure, not a projection, so it is not listed.
fn files_under(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    collect(root, root, &mut files);
    files.sort();
    files
}

fn collect(root: &Path, dir: &Path, files: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(root, &path, files);
        } else if path.file_name().and_then(|name| name.to_str()) != Some(PUBLISH_LOCK_FILE) {
            files.push(
                path.strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
}

fn record_id_of(body: &Value) -> String {
    body["result"]["record_id"]
        .as_str()
        .or_else(|| body["result"]["record_ids"][0].as_str())
        .unwrap_or_else(|| panic!("expected a record id, got {body}"))
        .to_string()
}

fn candidate_id_of(body: &Value) -> String {
    body["result"]["candidate_ids"][0]
        .as_str()
        .unwrap_or_else(|| panic!("expected a candidate id, got {body}"))
        .to_string()
}

fn read_receipt(body: &Value) -> &Value {
    &body["receipt"]
}

fn stranger() -> schemas::Principal {
    principal(OTHER)
}

async fn store_pool(env: &Env) -> sqlx::SqlitePool {
    common::plain_pool(&env.db_path).await
}

/// The receipt id a crashed caller never saw, straight from the store.
async fn receipt_id_of_key(env: &Env, key: &str) -> String {
    let pool = store_pool(env).await;
    let (receipt_id,): (String,) =
        sqlx::query_as("SELECT receipt_id FROM memory_receipts WHERE idempotency_key = ?")
            .bind(key)
            .fetch_one(&pool)
            .await
            .unwrap();
    receipt_id
}

/// The only record id in the space, for fixtures that crashed before the caller
/// learned it.
async fn only_record_id(env: &Env) -> String {
    let pool = store_pool(env).await;
    let (record_id,): (String,) = sqlx::query_as("SELECT record_id FROM memory_records")
        .fetch_one(&pool)
        .await
        .unwrap();
    record_id
}

async fn any_record_id(env: &Env) -> String {
    let pool = store_pool(env).await;
    let (record_id,): (String,) =
        sqlx::query_as("SELECT record_id FROM memory_records ORDER BY record_id LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    record_id
}

/// Every journal intent state of the space, in settlement order.
async fn journal_states(env: &Env) -> Vec<String> {
    let pool = store_pool(env).await;
    let rows: Vec<(String,)> = sqlx::query_as("SELECT state FROM memory_journal ORDER BY seq")
        .fetch_all(&pool)
        .await
        .unwrap();
    rows.into_iter().map(|(state,)| state).collect()
}

/// The persisted journal payloads of the space, in settlement order.
async fn journal_targets(env: &Env) -> Vec<String> {
    let pool = store_pool(env).await;
    let rows: Vec<(String,)> =
        sqlx::query_as("SELECT targets_json FROM memory_journal ORDER BY seq")
            .fetch_all(&pool)
            .await
            .unwrap();
    rows.into_iter().map(|(targets,)| targets).collect()
}

/// The last file target an intent journalled — the path whose projection the
/// intent owes.
fn journalled_target(targets_json: &str) -> String {
    let effects: Vec<Value> = serde_json::from_str(targets_json).unwrap();
    effects
        .last()
        .and_then(|effect| effect["path"].as_str())
        .unwrap_or_else(|| panic!("an intent journals at least one target: {targets_json}"))
        .to_string()
}

/// Every content seam produces its projection: record create/promote, candidate
/// consumption (the content-free audit shell) and profile authoring.
#[tokio::test]
async fn all_three_seams_publish_their_projections() {
    let env = seed_env();
    let provider = open_provider(&env).await;
    ensure(&provider).await;
    let root = provider.file_root();

    let captured = wire(
        &provider
            .capture(&admin(), capture_request("k-capture"))
            .await,
    );
    let candidate_id = candidate_id_of(receipt(&captured));
    let reviewed = wire(
        &provider
            .review_candidate(&admin(), review_request("k-review", &candidate_id))
            .await,
    );
    let record_id = record_id_of(receipt(&reviewed));
    let mut expected = vec![
        format!("candidates/{candidate_id}.md"),
        format!("records/{record_id}.md"),
    ];
    expected.sort();
    assert_eq!(files_under(&root), expected);
    let record_file =
        std::fs::read_to_string(root.join(format!("records/{record_id}.md"))).unwrap();
    assert!(record_file.contains(TEXT));
    let shell_file =
        std::fs::read_to_string(root.join(format!("candidates/{candidate_id}.md"))).unwrap();
    assert!(shell_file.contains("status: consumed"));
    assert!(
        !shell_file.contains(TEXT),
        "the consumed shell is content-free: {shell_file}"
    );

    wire(
        &provider
            .update_profile(
                &admin(),
                profile_update_request("k-profile", "# Soul\n\nSteady."),
            )
            .await,
    );
    let files = files_under(&root);
    let profiles: Vec<&String> = files
        .iter()
        .filter(|path| path.starts_with("profiles/"))
        .collect();
    assert_eq!(profiles.len(), 1, "one profile projection: {files:?}");
    let profile_file = std::fs::read_to_string(root.join(profiles[0])).unwrap();
    assert!(profile_file.contains("profile_kind: personality"));
    assert!(profile_file.contains("Steady."));

    let captured = wire(
        &provider
            .capture(&admin(), capture_request("k-capture-2"))
            .await,
    );
    let dismissed_id = candidate_id_of(receipt(&captured));
    wire(
        &provider
            .dismiss_candidate(&admin(), dismiss_request("k-dismiss", &dismissed_id))
            .await,
    );
    let files = files_under(&root);
    assert!(
        files.contains(&format!("candidates/{dismissed_id}.md")),
        "the dismissed shell is projected: {files:?}"
    );
    assert_eq!(
        files
            .iter()
            .filter(|path| path.starts_with("records/"))
            .count(),
        1,
        "a dismissal produces no record projection"
    );
}

/// The normal publish path refuses a target holding content the intent never
/// produced: the effect commit stands, the bytes stay, and recovery later
/// quarantines the subject rather than clobbering the target.
#[tokio::test]
async fn publish_never_overwrites_foreign_bytes_on_the_normal_path() {
    let env = seed_env();
    let provider = open_provider(&env).await;
    ensure(&provider).await;
    let root = provider.file_root();

    let created = wire(
        &provider
            .create_record(&admin(), record_create_request("k-foreign-create", TEXT))
            .await,
    );
    let record_id = record_id_of(receipt(&created));
    let target = root.join(format!("records/{record_id}.md"));
    let foreign = "bytes this provider never wrote";
    std::fs::write(&target, foreign).unwrap();

    let refused = wire(
        &provider
            .update_record(
                &admin(),
                update_request("k-foreign", &record_id, 1, UPDATED),
            )
            .await,
    );
    assert_eq!(error_code(&refused), "OUTCOME_UNCERTAIN");
    assert_eq!(retry_class(&refused), "uncertain");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        foreign,
        "the normal publish path never overwrites foreign content"
    );

    drop(provider);
    let provider = open_provider(&env).await;
    assert_eq!(std::fs::read_to_string(&target).unwrap(), foreign);
    assert_eq!(journal_states(&env).await, vec!["applied", "quarantined"]);
    let view = wire(
        &provider
            .get_record(&admin(), record_get_request(&record_id))
            .await,
    );
    assert_eq!(error_code(&view), "INTERNAL_ERROR");
    assert_eq!(retry_class(&view), "terminal");
}

/// A settled intent must not keep the body it published: after create →
/// delete — before and after a restart — the journal holds no record text, and
/// the outbox events carry ids only.
#[tokio::test]
async fn settled_intents_do_not_retain_projection_content() {
    let env = seed_env();
    let provider = open_provider(&env).await;
    ensure(&provider).await;
    let root = provider.file_root();

    let created = wire(
        &provider
            .create_record(&admin(), record_create_request("k-retain-create", TEXT))
            .await,
    );
    let record_id = record_id_of(receipt(&created));
    let deleted = wire(
        &provider
            .delete_record(&admin(), delete_request("k-retain-delete", &record_id, 1))
            .await,
    );
    assert_eq!(deleted["status"], "committed");

    assert!(
        journal_targets(&env)
            .await
            .iter()
            .all(|targets| targets == "[]"),
        "a settled intent keeps no projection payload"
    );
    let pool = store_pool(&env).await;
    let (leaked,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM memory_journal WHERE targets_json LIKE ?")
            .bind("%northern gate%")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(leaked, 0, "no journal row retains the deleted body");
    let (events,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM core_changes WHERE resource_kind = 'memory_journal'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(events > 0, "the journal publishes its change events");
    let (content_bearing,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM core_changes WHERE resource_kind = 'memory_journal' \
         AND resource_id NOT LIKE 'rcp_%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        content_bearing, 0,
        "outbox events carry receipt ids only, never content"
    );
    drop(pool);

    drop(provider);
    let provider = open_provider(&env).await;
    assert!(
        journal_targets(&env)
            .await
            .iter()
            .all(|targets| targets == "[]"),
        "a restart neither restores nor re-stages the scrubbed payload"
    );
    assert_eq!(journal_states(&env).await, vec!["applied", "applied"]);
    assert_eq!(
        wire(
            &provider
                .list_records(&admin(), records_list_request())
                .await
        )["total_authorized"],
        0
    );
    let published = std::fs::read_to_string(root.join(format!("records/{record_id}.md"))).unwrap();
    assert!(!published.contains(TEXT));
}

/// F-new-2 under **cancellation**: a caller cancelled while its workspace flock
/// acquisition is still waiting must not release the workspace gate. The blocking
/// task that runs the wait owns the gate, so however many callers are cancelled
/// mid-wait, at most one wait task per workspace exists — and with a two-worker
/// blocking pool that one waiter leaves a worker for the unrelated blocking work
/// the lock holder itself needs.
///
/// Three callers park behind a flock the test itself holds and are cancelled one
/// after another. Under the previous shape each cancellation dropped the gate
/// while its wait kept running, so the second caller started a second waiter —
/// the wait report fires again and two waiters fill the pool, starving the probe
/// below.
#[test]
fn cancelled_flock_waiters_never_stack_and_leave_the_pool_free() {
    let env = seed_env();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .expect("test runtime");
    runtime.block_on(async {
        let provider = Arc::new(open_provider(&env).await);
        ensure(&provider).await;
        let files_root = provider.file_root();

        let holder = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(files_root.join(PUBLISH_LOCK_FILE))
            .expect("the workspace lock file opens");
        holder
            .lock()
            .expect("the regression holds the workspace flock");

        let (report_tx, report_rx) = std::sync::mpsc::channel();
        provider.report_flock_waits(report_tx);

        for index in 0..3 {
            let caller = tokio::spawn({
                let provider = Arc::clone(&provider);
                async move {
                    wire(
                        &provider
                            .create_record(
                                &admin(),
                                record_create_request(&format!("k-cancel-{index}"), TEXT),
                            )
                            .await,
                    )
                }
            });
            if index == 0 {
                report_rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .expect("the first caller reaches the workspace flock wait");
            } else {
                assert!(
                    report_rx
                        .recv_timeout(std::time::Duration::from_millis(300))
                        .is_err(),
                    "a cancelled waiter released the gate and started a second waiter"
                );
            }
            caller.abort();
            assert!(
                matches!(caller.await, Err(error) if error.is_cancelled()),
                "the caller's future is dropped"
            );
        }

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let probe = tokio::task::spawn_blocking(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        });
        started_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("unrelated blocking work still gets a worker beside the one waiter");
        release_tx.send(()).expect("the probe is released");
        probe.await.expect("the probe completes");

        let mut next = tokio::spawn({
            let provider = Arc::clone(&provider);
            async move {
                wire(
                    &provider
                        .create_record(&admin(), record_create_request("k-after-cancel", TEXT))
                        .await,
                )
            }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), &mut next)
                .await
                .is_err(),
            "a publication still waits while another process holds the flock"
        );
        drop(holder);
        let published = tokio::time::timeout(std::time::Duration::from_secs(30), next)
            .await
            .expect("the abandoned wait releases the gate once the flock is free")
            .expect("the publication completes");
        let record_id = record_id_of(receipt(&published));
        assert!(
            files_root.join(format!("records/{record_id}.md")).exists(),
            "the publication that followed the cancelled waiters landed its projection"
        );
        assert_eq!(
            journal_states(&env).await,
            vec!["applied"],
            "only the publication that was not cancelled reached its effect"
        );
    });
}

/// The same §5.2 step 2 guarantee across **processes**, not just instances:
/// while another OS process holds the workspace flock, this process's publication
/// cannot run — so it cannot be inside the displacement's link→unlink window and
/// delete a target that process replaced.
///
/// The second process is this test binary re-executed in child mode
/// ([`FLOCK_CHILD_ENV`]): it takes the same `<file root>/.memory-publish.lock`
/// lease and holds it until the release marker appears. The parent proves three
/// things: the lease excludes this process too (`try_lock` fails), a real record
/// publication stays unfinished while the child holds it, and that publication
/// completes, with its projection on disk, once the child lets go. Only the
/// OS-level lease is exercised here; the protocol's swap windows themselves are
/// covered by the in-process interleaving regressions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_process_holding_the_workspace_flock_blocks_publication() {
    if let Ok(files_root) = std::env::var(FLOCK_CHILD_ENV) {
        hold_workspace_flock(Path::new(&files_root));
        return;
    }
    let env = seed_env();
    let provider = Arc::new(open_provider(&env).await);
    ensure(&provider).await;
    let files_root = provider.file_root();
    let markers = files_root
        .parent()
        .expect("workspace directory")
        .to_path_buf();
    let held = markers.join("flock-child.held");
    let release = markers.join("flock-child.release");

    let mut child = ChildHolder(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", FLOCK_CHILD_TEST])
            .env(FLOCK_CHILD_ENV, &files_root)
            .spawn()
            .expect("the child test process starts"),
    );
    wait_for(|| held.exists(), "the child takes the workspace flock");

    let probe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(files_root.join(PUBLISH_LOCK_FILE))
        .unwrap();
    assert!(
        probe.try_lock().is_err(),
        "the child's flock excludes this process"
    );
    drop(probe);

    let mut publish = tokio::spawn({
        let provider = Arc::clone(&provider);
        async move {
            wire(
                &provider
                    .create_record(&admin(), record_create_request("k-flock-child", TEXT))
                    .await,
            )
        }
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(500), &mut publish)
            .await
            .is_err(),
        "a publication waits for another process's workspace flock"
    );
    std::fs::write(&release, b"").unwrap();
    let published = tokio::time::timeout(std::time::Duration::from_secs(30), publish)
        .await
        .expect("the publication completes once the flock is released")
        .unwrap();
    let record_id = record_id_of(receipt(&published));
    assert!(
        files_root.join(format!("records/{record_id}.md")).exists(),
        "the waiting publication's projection is on disk"
    );
    assert!(
        child.0.wait().unwrap().success(),
        "the child holder exits cleanly after the release"
    );
}

/// Kills the child holder on every exit path, so a failed assertion never leaves
/// a stray process holding the workspace flock through the rest of the run.
struct ChildHolder(std::process::Child);

impl Drop for ChildHolder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Child mode: take the workspace flock, tell the parent, and hold the lease
/// until the parent's release marker. [`wait_for`]'s deadline keeps a failed
/// parent from leaving the child behind.
fn hold_workspace_flock(files_root: &Path) {
    let markers = files_root.parent().expect("workspace directory");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(files_root.join(PUBLISH_LOCK_FILE))
        .unwrap();
    file.lock().unwrap();
    std::fs::write(markers.join("flock-child.held"), b"").unwrap();
    wait_for(
        || markers.join("flock-child.release").exists(),
        "the parent releases the workspace flock",
    );
    drop(file);
}

/// Poll `ready` until it holds, or fail once the deadline expires.
fn wait_for(ready: impl Fn() -> bool, what: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !ready() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The journal migration applies once and the `DB_SCHEMA_VERSION` line advanced
/// with it. Its writer admission and outbox behaviour are asserted where the
/// behaviour happens: the per-table fence probe in `local_memory_provider.rs`
/// and [`settled_intents_do_not_retain_projection_content`].
#[tokio::test]
async fn journal_migration_applies_once_and_advances_the_version_line() {
    let env = seed_env();
    let provider = open_provider(&env).await;
    let pool = nexus_local_db::open_pool(&env.db_path).await.unwrap();

    let (applied,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM _sqlx_migrations WHERE description LIKE '%memory_journal%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(applied, 1, "the journal migration applies exactly once");

    let (found,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?")
            .bind("memory_journal")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(found, 1, "memory_journal exists");

    let versions = nexus_local_db::read_versions(&pool).await.unwrap();
    assert_eq!(
        versions.db_schema_version,
        nexus_local_db::DB_SCHEMA_VERSION,
        "the seeded version line is current"
    );

    drop(pool);
    drop(provider);
    let reopened = open_provider(&env).await;
    let spaces = wire(&reopened.list_spaces(&admin(), dto(json!({}))).await);
    assert_eq!(
        spaces["spaces"].as_array().unwrap().len(),
        1,
        "re-running the migration set neither duplicates nor drops the space"
    );
}

