//! Black-box contract tests for [`MindcoreMemoryPort`] (C1–C6, design note §5.3).
//!
//! Every case runs on a disposable Nexus workspace database migrated through
//! the guarded writer protocol; the port borrows that guarded pool and never
//! opens its own storage.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nexus_creator_memory::journal::EffectPublisher;
use nexus_creator_memory::mindcore::{MindcoreMemoryPort, LOCAL_SPACE_ID};
use nexus_creator_memory::MemoryError;
use nexus_local_db::writer_protocol::{open_admitted_pool, run_guarded_migrations, WriterMode};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use spoke_operations::{MemoryPort, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{
    MemoryCandidatesReviewRequest, MemoryCaptureRequest, MemoryExportsCreateRequest,
    MemoryProfileGetRequest, MemoryProfileUpdateRequest, MemoryRecordsCreateRequest,
    MemoryRecordsListRequest, MemorySubjectsEnsureRequest, Principal,
};
use sqlx::SqlitePool;
use tempfile::TempDir;

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SUBJECT: &str = "sbj_mira";
const TEXT: &str = "Mira promised to return before the northern gate opens at dawn.";

fn dto<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("wire-valid payload")
}

fn admin() -> Principal {
    dto(json!({ "principal_id": CREATOR, "extensions": {} }))
}

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn reject<T: std::fmt::Debug>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(value) => panic!("expected refusal, got {value:?}"),
    }
}

/// A fresh Nexus-migrated workspace opened through the guarded writer protocol.
async fn guarded_pool(dir: &TempDir) -> (PathBuf, SqlitePool) {
    let db_path = dir.path().join("state.db");
    run_guarded_migrations(&db_path)
        .await
        .expect("guarded migrations");
    let pool = open_admitted_pool(&db_path, CREATOR, WriterMode::Direct)
        .await
        .expect("admitted pool");
    (db_path, pool)
}

fn ensure_request(subject: &str) -> MemorySubjectsEnsureRequest {
    dto(json!({ "space_id": LOCAL_SPACE_ID, "subject_id": subject }))
}

fn capture_request(key: &str, text: &str) -> MemoryCaptureRequest {
    dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "content": { "text": text },
        "capture_scope": { "visibility": "shared" },
        "source_context_ids": [],
        "extensions": {
            "mindcore": {
                "provenance_kind": "manual_note",
                "author_id": CREATOR,
                "note": "contract test capture",
            }
        },
        "idempotency_key": key,
    }))
}

fn review_request(key: &str, candidate_id: &str) -> MemoryCandidatesReviewRequest {
    dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "candidate_id": candidate_id,
        "expected_revision": 1,
        "decision": { "action": "promote" },
        "idempotency_key": key,
    }))
}

fn create_record_request(key: &str, text: &str) -> MemoryRecordsCreateRequest {
    dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "kind": "nexus.custom",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
    }))
}

fn records_list_request() -> MemoryRecordsListRequest {
    dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
    }))
}

fn profile_update_request(
    key: &str,
    revision: Option<u64>,
    body: &str,
) -> MemoryProfileUpdateRequest {
    dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "profile_kind": "personality",
        "expected_revision": revision,
        "document": { "format": "markdown", "body": body },
        "idempotency_key": key,
    }))
}

fn profile_get_request() -> MemoryProfileGetRequest {
    dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "profile_kinds": ["personality"],
    }))
}

/// Fails the first publication only, then behaves like a healthy publisher.
struct FailOncePublisher {
    failed: AtomicBool,
}

#[async_trait]
impl EffectPublisher for FailOncePublisher {
    async fn publish(&self, _receipt_id: &str, _effects: &[Value]) -> Result<(), MemoryError> {
        if self.failed.swap(true, Ordering::SeqCst) {
            Ok(())
        } else {
            Err(MemoryError::Journal(
                "simulated transient publish failure".to_string(),
            ))
        }
    }

    async fn recover(&self, _receipt_id: &str, _effects: &[Value]) -> Result<(), MemoryError> {
        Ok(())
    }
}

/// Records every published effect set and, at publish time (before settlement
/// scrubs them), compares it with the targets tx1 staged in the journal.
struct RecordingPublisher {
    calls: Mutex<Vec<(String, Vec<Value>)>>,
    pool: SqlitePool,
}

#[async_trait]
impl EffectPublisher for RecordingPublisher {
    async fn publish(&self, receipt_id: &str, effects: &[Value]) -> Result<(), MemoryError> {
        let stored: Option<String> =
            sqlx::query_scalar("SELECT targets_json FROM memory_journal WHERE receipt_id = ?")
                .bind(receipt_id)
                .fetch_optional(&self.pool)
                .await
                .expect("journal lookup");
        let stored = stored.expect("staged intent exists before publication");
        let stored: Value = serde_json::from_str(&stored).expect("targets json");
        assert_eq!(
            stored,
            Value::Array(effects.to_vec()),
            "publisher must receive exactly the targets staged in tx1"
        );
        self.calls
            .lock()
            .expect("publisher lock")
            .push((receipt_id.to_string(), effects.to_vec()));
        Ok(())
    }

    async fn recover(&self, _receipt_id: &str, _effects: &[Value]) -> Result<(), MemoryError> {
        Ok(())
    }
}

/// Fails every publication, simulating a crash between tx1 commit and publish.
struct FailingPublisher;

/// Fails publication and recovery while `failing` is true, then behaves like a
/// healthy publisher so a backlog of unsettled intents can drain across passes.
struct TogglePublisher {
    failing: AtomicBool,
}

#[async_trait]
impl EffectPublisher for TogglePublisher {
    async fn publish(&self, _receipt_id: &str, _effects: &[Value]) -> Result<(), MemoryError> {
        if self.failing.load(Ordering::SeqCst) {
            Err(MemoryError::Journal(
                "simulated publication failure".to_string(),
            ))
        } else {
            Ok(())
        }
    }

    async fn recover(&self, _receipt_id: &str, _effects: &[Value]) -> Result<(), MemoryError> {
        if self.failing.load(Ordering::SeqCst) {
            Err(MemoryError::Journal(
                "simulated recovery failure".to_string(),
            ))
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl EffectPublisher for FailingPublisher {
    async fn publish(&self, _receipt_id: &str, _effects: &[Value]) -> Result<(), MemoryError> {
        Err(MemoryError::Journal(
            "simulated crash before publish".to_string(),
        ))
    }

    async fn recover(&self, _receipt_id: &str, _effects: &[Value]) -> Result<(), MemoryError> {
        Ok(())
    }
}

/// C1: every write borrows the caller's guarded transaction — the port's own
/// write commits through the registered writer, while a raw connection on the
/// same file is fenced.
#[tokio::test]
async fn c1_write_ops_borrow_the_guarded_transaction() {
    let tmp = TempDir::new().unwrap();
    let (db_path, pool) = guarded_pool(&tmp).await;
    let port = MindcoreMemoryPort::open(pool, CREATOR, tmp.path().join("memory-store"), true)
        .await
        .expect("open");
    let admin = admin();
    ok(port.ensure_subject(&admin, ensure_request(SUBJECT)).await);
    ok(port
        .create_record(&admin, create_record_request("k-c1", TEXT))
        .await);

    let raw = SqlitePool::connect(&format!("sqlite://{}?mode=rwc", db_path.display()))
        .await
        .expect("raw pool");
    let (records,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM memory_records")
        .fetch_one(&raw)
        .await
        .expect("raw read");
    assert_eq!(
        records, 1,
        "create_record committed through the guarded pool"
    );

    let err = sqlx::query(
        "INSERT INTO memory_records (record_id, space_id, subject_id, kind, content_json, \
         scope_visibility, provenance_json, revision, created_at, updated_at) \
         VALUES ('rec_fenced', 'spc_local_default', 'sbj_mira', 'note', '{\"text\":\"x\"}', \
         'shared', '{}', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
    )
    .execute(&raw)
    .await
    .expect_err("an unregistered connection must be fenced");
    let message = err.to_string();
    assert!(
        message.contains("WRITER_FENCED") || message.contains("no such function: nexus_writer"),
        "expected WRITER_FENCED, got: {message}"
    );
}

/// C2: a journal-staged write publishes exactly the staged targets and then
/// settles the intent and receipt.
#[tokio::test]
async fn c2_journal_staged_write_publishes_then_settles() {
    let tmp = TempDir::new().unwrap();
    let (_db_path, pool) = guarded_pool(&tmp).await;
    let publisher = Arc::new(RecordingPublisher {
        calls: Mutex::new(Vec::new()),
        pool: pool.clone(),
    });
    let port =
        MindcoreMemoryPort::open_with_publisher(pool.clone(), CREATOR, publisher.clone(), true)
            .await
            .expect("open");
    let admin = admin();
    ok(port.ensure_subject(&admin, ensure_request(SUBJECT)).await);

    let captured = ok(port
        .capture(&admin, capture_request("k-c2-capture", TEXT))
        .await);
    let captured = serde_json::to_value(&captured).expect("capture wire");
    assert_eq!(captured["status"], "committed");
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();

    let reviewed = ok(port
        .review_candidate(&admin, review_request("k-c2-review", &candidate_id))
        .await);
    let reviewed = serde_json::to_value(&reviewed).expect("review wire");
    assert_eq!(reviewed["status"], "committed");
    let receipt_id = reviewed["receipt_id"]
        .as_str()
        .expect("receipt id")
        .to_string();

    let (state, targets): (String, String) =
        sqlx::query_as("SELECT state, targets_json FROM memory_journal WHERE receipt_id = ?")
            .bind(&receipt_id)
            .fetch_one(&pool)
            .await
            .expect("journal row");
    assert_eq!(state, "applied");
    assert_eq!(targets, "[]");

    let staged = publisher
        .calls
        .lock()
        .expect("publisher lock")
        .iter()
        .find(|(id, _)| id == &receipt_id)
        .is_some_and(|(_, effects)| !effects.is_empty());
    assert!(staged, "review staged at least one file effect");

    let listed = ok(port.list_records(&admin, records_list_request()).await);
    let listed = serde_json::to_value(&listed).expect("records wire");
    assert!(
        listed.to_string().contains(TEXT),
        "settled record is listed: {listed}"
    );
}

/// C3: a pending intent left by a failed publication is published and settled
/// by the next `open`, after which the record is readable.
#[tokio::test]
async fn c3_reopen_settles_an_interrupted_intent() {
    let tmp = TempDir::new().unwrap();
    let (_db_path, pool) = guarded_pool(&tmp).await;
    let file_root = tmp.path().join("memory-store");
    let admin = admin();
    {
        let port = MindcoreMemoryPort::open_with_publisher(
            pool.clone(),
            CREATOR,
            Arc::new(FailingPublisher),
            true,
        )
        .await
        .expect("open");
        ok(port.ensure_subject(&admin, ensure_request(SUBJECT)).await);
        let refused = reject(
            port.create_record(&admin, create_record_request("k-c3", TEXT))
                .await,
        );
        assert_eq!(
            refused.code,
            SpokeRejectCode::OutcomeUncertain,
            "a failed publication leaves the caller uncertain"
        );
    }

    let reopened = MindcoreMemoryPort::open(pool, CREATOR, file_root, true)
        .await
        .expect("reopen");
    let listed = ok(reopened.list_records(&admin, records_list_request()).await);
    let listed = serde_json::to_value(&listed).expect("records wire");
    assert!(
        listed.to_string().contains(TEXT),
        "recovered record is listed: {listed}"
    );
}

/// C4: the ten shared memory tables carry exactly the mindcore 0.4.0 column
/// list (including `extensions_json`) on a Nexus-migrated database.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn c4_schema_parity_for_shared_memory_tables() {
    let tmp = TempDir::new().unwrap();
    let (_db_path, pool) = guarded_pool(&tmp).await;
    let expected: [(&str, &[&str]); 10] = [
        (
            "memory_spaces",
            &[
                "space_id",
                "display_name",
                "authority_host_id",
                "authority_generation",
                "status",
                "revision",
                "created_at",
            ],
        ),
        (
            "memory_subjects",
            &[
                "space_id",
                "subject_id",
                "kind_ns",
                "kind_id",
                "status",
                "fenced_contexts_json",
                "revision",
                "created_at",
            ],
        ),
        (
            "memory_grants",
            &[
                "grant_id",
                "space_id",
                "subject_id",
                "principal_id",
                "capabilities_json",
                "context_ids_json",
                "shared_access",
                "expires_at",
                "revoked_at",
                "revision",
                "created_at",
            ],
        ),
        (
            "memory_receipts",
            &[
                "receipt_id",
                "space_id",
                "requester_principal_id",
                "op",
                "idempotency_key",
                "payload_digest",
                "status",
                "result_json",
                "error_json",
                "created_at",
                "completed_at",
                "owner_id",
                "lease_expires_at",
            ],
        ),
        (
            "memory_profiles",
            &[
                "space_id",
                "subject_id",
                "profile_kind",
                "document_json",
                "updated_by",
                "revision",
                "created_at",
                "updated_at",
            ],
        ),
        ("memory_provider_meta", &["key", "value", "updated_at"]),
        (
            "memory_journal",
            &[
                "seq",
                "receipt_id",
                "space_id",
                "subject_id",
                "requester_principal_id",
                "op",
                "idempotency_key",
                "state",
                "targets_json",
                "result_json",
                "created_at",
                "updated_at",
            ],
        ),
        (
            "memory_reflections",
            &[
                "seq",
                "reflection_id",
                "space_id",
                "subject_id",
                "requester_principal_id",
                "selection_json",
                "filter_json",
                "cognition_filter_json",
                "basis_json",
                "engine_policy_version",
                "model",
                "schema_version",
                "revision",
                "extensions_json",
                "created_at",
                "body_text",
                "body_format",
                "cost_unit_kind",
                "cost_units",
                "stale_cache",
            ],
        ),
        (
            "memory_candidates",
            &[
                "candidate_id",
                "space_id",
                "subject_id",
                "capture_visibility",
                "capture_context_id",
                "kind",
                "content_json",
                "provenance_json",
                "classification_json",
                "status",
                "consumed_by_json",
                "content_digest",
                "occurred_at",
                "expires_at",
                "revision",
                "created_at",
                "extensions_json",
            ],
        ),
        (
            "memory_records",
            &[
                "record_id",
                "space_id",
                "subject_id",
                "kind",
                "content_json",
                "scope_visibility",
                "scope_context_id",
                "provenance_json",
                "import_ref_json",
                "occurred_at",
                "tombstone_json",
                "revision",
                "created_at",
                "updated_at",
                "extensions_json",
            ],
        ),
    ];
    for (table, columns) in expected {
        let actual: Vec<String> = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
            "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
        )))
        .fetch_all(&pool)
        .await
        .expect("table info");
        let actual: Vec<&str> = actual.iter().map(String::as_str).collect();
        assert_eq!(actual, columns, "column parity for {table}");
    }
}

/// C5: transfer operations refuse `CAPABILITY_PORT_MISSING` without creating
/// any transfer table.
#[tokio::test]
async fn c5_transfer_ops_refuse_without_writing() {
    let tmp = TempDir::new().unwrap();
    let (_db_path, pool) = guarded_pool(&tmp).await;
    let port =
        MindcoreMemoryPort::open(pool.clone(), CREATOR, tmp.path().join("memory-store"), true)
            .await
            .expect("open");
    let request: MemoryExportsCreateRequest =
        dto(json!({ "space_id": LOCAL_SPACE_ID, "idempotency_key": "k-export" }));
    let refused = reject(port.create_export(&admin(), request).await);
    assert_eq!(refused.code, SpokeRejectCode::CapabilityPortMissing);

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'memory_export%' OR name LIKE 'memory_import%'",
    )
    .fetch_all(&pool)
    .await
    .expect("sqlite_master");
    assert!(tables.is_empty(), "no transfer tables: {tables:?}");
}

/// W-3: a transient publication failure does not wedge the subject for the
/// lifetime of the port; the next operation re-drives recovery and the
/// same-key retry returns the committed result.
#[tokio::test]
async fn w3_transient_publish_failure_recovers_on_next_op() {
    let tmp = TempDir::new().unwrap();
    let (_db_path, pool) = guarded_pool(&tmp).await;
    let publisher = Arc::new(FailOncePublisher {
        failed: AtomicBool::new(false),
    });
    let port = MindcoreMemoryPort::open_with_publisher(pool, CREATOR, publisher, true)
        .await
        .expect("open");
    let admin = admin();
    ok(port.ensure_subject(&admin, ensure_request(SUBJECT)).await);

    let refused = reject(
        port.create_record(&admin, create_record_request("k-w3", TEXT))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::OutcomeUncertain);

    let created = ok(port
        .create_record(&admin, create_record_request("k-w3", TEXT))
        .await);
    let created = serde_json::to_value(&created).expect("create wire");
    assert_eq!(created["status"], "committed");

    let listed = ok(port.list_records(&admin, records_list_request()).await);
    let listed = serde_json::to_value(&listed).expect("records wire");
    assert!(
        listed.to_string().contains(TEXT),
        "recovered record is listed: {listed}"
    );
}

/// More unsettled intents than one recovery page: the first recovery pass
/// settles its bounded page but must report work remaining so a later
/// operation drains the tail instead of clearing `recovery_needed` early.
#[tokio::test]
async fn recovery_continues_until_no_unsettled_intents_remain() {
    let tmp = TempDir::new().unwrap();
    let (_db_path, pool) = guarded_pool(&tmp).await;
    let publisher = Arc::new(TogglePublisher {
        failing: AtomicBool::new(true),
    });
    let port =
        MindcoreMemoryPort::open_with_publisher(pool.clone(), CREATOR, publisher.clone(), true)
            .await
            .expect("open");
    let admin = admin();
    ok(port.ensure_subject(&admin, ensure_request(SUBJECT)).await);

    let total = usize::try_from(nexus_creator_memory::journal::RECOVERY_BOUND).unwrap() + 1;
    for index in 0..total {
        let key = format!("k-many-{index}");
        let refused = reject(
            port.create_record(
                &admin,
                create_record_request(&key, &format!("{TEXT} {index}")),
            )
            .await,
        );
        assert_eq!(refused.code, SpokeRejectCode::OutcomeUncertain);
    }
    let unsettled: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal WHERE state NOT IN ('applied', 'quarantined')",
    )
    .fetch_one(&pool)
    .await
    .expect("unsettled count");
    assert_eq!(unsettled, i64::try_from(total).unwrap());

    publisher.failing.store(false, Ordering::SeqCst);
    let _ = port.list_records(&admin, records_list_request()).await;
    let listed = ok(port.list_records(&admin, records_list_request()).await);
    let listed = serde_json::to_value(&listed).expect("records wire");
    assert_eq!(
        listed["records"].as_array().map_or(0, Vec::len),
        total,
        "every recovered record is listed: {listed}"
    );
    let unsettled: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal WHERE state NOT IN ('applied', 'quarantined')",
    )
    .fetch_one(&pool)
    .await
    .expect("unsettled count");
    assert_eq!(unsettled, 0, "recovery drained every unsettled intent");
}

/// W-2: a second profile update persists its predecessor digest in the journal
/// row's `targets_json`; after a failed publication, reopen recovery publishes
/// over the recorded predecessor and settles the intent.
#[tokio::test]
async fn w2_profile_update_persists_prior_and_recovers() {
    let tmp = TempDir::new().unwrap();
    let (_db_path, pool) = guarded_pool(&tmp).await;
    let file_root = tmp.path().join("memory-store");
    let admin = admin();
    {
        let port = MindcoreMemoryPort::open(pool.clone(), CREATOR, file_root.clone(), true)
            .await
            .expect("open");
        ok(port.ensure_subject(&admin, ensure_request(SUBJECT)).await);
        ok(port
            .update_profile(&admin, profile_update_request("k-w2-1", None, "first"))
            .await);
    }
    {
        let port = MindcoreMemoryPort::open_with_publisher(
            pool.clone(),
            CREATOR,
            Arc::new(FailingPublisher),
            true,
        )
        .await
        .expect("open failing");
        let refused = reject(
            port.update_profile(&admin, profile_update_request("k-w2-2", Some(1), "second"))
                .await,
        );
        assert_eq!(refused.code, SpokeRejectCode::OutcomeUncertain);
    }

    let (state, targets): (String, String) = sqlx::query_as(
        "SELECT state, targets_json FROM memory_journal \
         WHERE op = 'memory.profile.update' ORDER BY seq DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("journal row");
    assert_eq!(state, "pending");
    let targets: Vec<Value> = serde_json::from_str(&targets).expect("targets json");
    assert!(
        targets
            .iter()
            .any(|target| target.get("prior").and_then(Value::as_str).is_some()),
        "the predecessor digest is persisted in targets_json: {targets:?}"
    );

    let reopened = MindcoreMemoryPort::open(pool, CREATOR, file_root, true)
        .await
        .expect("reopen");
    let profile = ok(reopened.get_profile(&admin, profile_get_request()).await);
    let profile = serde_json::to_value(&profile).expect("profile wire");
    assert!(
        profile.to_string().contains("second"),
        "recovered profile carries the second body: {profile}"
    );
}

/// S-1: a read-only port refuses every write before opening a transaction.
#[tokio::test]
async fn s1_read_only_port_refuses_writes() {
    let tmp = TempDir::new().unwrap();
    let (_db_path, pool) = guarded_pool(&tmp).await;
    let port = MindcoreMemoryPort::open(pool, CREATOR, tmp.path().join("memory-store"), false)
        .await
        .expect("open");
    let refused = reject(
        port.create_record(&admin(), create_record_request("k-s1", TEXT))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized);
    assert!(
        refused.message.contains("read-only"),
        "got {}",
        refused.message
    );
}

/// C6: the adapter never constructs a pool, opens its own store or migrates.
#[test]
fn c6_no_pool_no_mindstore() {
    let source = include_str!("../src/mindcore.rs");
    for forbidden in [
        "PoolOptions",
        "MindStore::open",
        "sqlx::migrate",
        "MemoryWorkflowBinding",
        "MindcoreServe",
    ] {
        assert!(
            !source.contains(forbidden),
            "src/mindcore.rs must not contain {forbidden}"
        );
    }
}
