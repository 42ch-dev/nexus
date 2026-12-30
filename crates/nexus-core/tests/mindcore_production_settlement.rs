//! CP2 acceptance tests for the production `MindCore` settlement driver:
//! per-leg short transactions, controlled `cognition_append`, scoped
//! `kb_key_blocks` recall / `MindFrame.fact_knowledge`, and vector eviction.
// End-to-end CP2 settlement scenarios exercise multi-step lifecycles in one test body.
#![allow(clippy::too_many_lines)]

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nexus_core::{
    CognitionAppendRequest, CoreAccess, CoreError, CoreOpenOptions, CoreService,
    MindFrameAssemblyInput,
};
use nexus_creator_memory::journal::FILES_DIR;
use nexus_creator_memory::mindcore::LOCAL_SPACE_ID;
use nexus_creator_memory::workflows::{
    carrier_records, snapshot_fact, vectors, AbsorbCandidateOutcome, ChannelReadiness, CitedRecord,
    CognitionReference, Embedder, EmbeddingIdentity, EmbeddingProvider, FrameItem, HostServices,
    KnowledgeReadPlan, MemoryCaptureRequest, MemoryRecallRequest, MindCapabilities,
    NexusEmbeddingIdentity, NexusNoEmbeddings, PolicyDecision, PolicyHook, Principal, Reasoner,
    RecordFill, RetrievalReadiness, SettledRecord, SettlementDraft, SpiError,
    StructuredReasonRequest, WorkflowBinding, WRITE_LINT_FAILED,
};
use nexus_knowledge::world_kb::knowledge_entry::KnowledgeOwnerRef;
use nexus_knowledge::world_kb::store::KnowledgeReadScope;
use nexus_local_db::kb_store::get_knowledge_entry_in_tx;
use nexus_local_db::kb_store::seed::{world_with, WorldSeed};
use nexus_local_db::writer_protocol::GuardedPool;
use nexus_spoke_adapter::conversion::knowledge_record_to_spoke;
use serde_json::{json, Value};
use spoke_operations::SpokeRejectCode;
use sqlx::SqlitePool;
use tempfile::TempDir;
use tokio::sync::Notify;

mod common;

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LIMITED: &str = "ctr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER_CREATOR: &str = "ctr_cccccccccccccccccccccccccccccccc";
const SUBJECT: &str = "sbj_mindcore_prod_settlement";
const WORLD: &str = "wld_mindcore_prod";
const WORLD_FOREIGN: &str = "wld_mindcore_foreign";
const CARRIER: &str = "kb_prod_carrier";
const HOLDER_SELF: &str = "hld_prod_self";
const HOLDER_OTHER: &str = "hld_prod_other";
const PROVIDER: &str = "nexus-test";
const MODEL: &str = "fixed-hash";
const VERSION: &str = "1";
const DIM: usize = 2;

fn dto<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("wire-valid payload")
}

fn admin() -> Principal {
    dto(json!({ "principal_id": CREATOR, "extensions": {} }))
}

fn limited() -> Principal {
    dto(json!({ "principal_id": LIMITED, "extensions": {} }))
}

fn stranger() -> Principal {
    dto(json!({ "principal_id": OTHER_CREATOR, "extensions": {} }))
}

fn carrier_ref(id: &str) -> CognitionReference {
    dto(json!({
        "kind": "knowledge_entry",
        "id": id,
        "namespace": "mindcore",
    }))
}

fn test_identity() -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: PROVIDER.to_owned(),
        model_id: MODEL.to_owned(),
        model_version: VERSION.to_owned(),
        dim: DIM,
    }
}

fn nexus_identity(version: &str) -> NexusEmbeddingIdentity {
    NexusEmbeddingIdentity {
        provider_id: PROVIDER.to_owned(),
        model_id: MODEL.to_owned(),
        model_version: version.to_owned(),
        dim: DIM,
    }
}

struct Env {
    _tmp: TempDir,
    user_home: PathBuf,
    db_path: PathBuf,
    _guard: GuardedPool,
    pool: SqlitePool,
    core: CoreService,
    admin: Principal,
}

async fn seed_grant(pool: &SqlitePool, principal_id: &str, capabilities: &[&str]) {
    let caps = serde_json::to_string(capabilities).expect("capabilities json");
    let created_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, ?, '[]', 1, NULL, NULL, 1, ?)",
    )
    .bind(format!("grt_prod_test_{principal_id}"))
    .bind(LOCAL_SPACE_ID)
    .bind(principal_id)
    .bind(&caps)
    .bind(&created_at)
    .execute(pool)
    .await
    .expect("seed memory grant");
}

async fn setup() -> Env {
    let common::TestHome {
        _tmp: tmp,
        user_home,
        db_path,
    } = common::seed_home(CREATOR, "default");
    let (core, _active) = common::open_core(&user_home).await;
    let (guard, pool) = common::live_write_pool(&db_path).await;
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    sqlx::query(
        "INSERT OR IGNORE INTO memory_spaces \
         (space_id, display_name, authority_host_id, authority_generation, status, revision, created_at) \
         VALUES (?, 'Local Space', 'local', 1, 'active', 1, ?)",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&now)
    .execute(&pool)
    .await
    .expect("seed memory space");
    sqlx::query(
        "INSERT INTO memory_subjects \
         (space_id, subject_id, kind_ns, kind_id, status, fenced_contexts_json, revision, created_at) \
         VALUES (?, ?, NULL, NULL, 'active', '[]', 1, ?)",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(SUBJECT)
    .bind(&now)
    .execute(&pool)
    .await
    .expect("seed memory subject");
    seed_grant(
        &pool,
        CREATOR,
        &[
            "recall",
            "capture",
            "review",
            "knowledge_read",
            "knowledge_write",
        ],
    )
    .await;
    seed_grant(&pool, LIMITED, &["recall", "knowledge_read"]).await;
    Env {
        _tmp: tmp,
        user_home,
        db_path,
        _guard: guard,
        pool,
        core,
        admin: admin(),
    }
}

async fn seed_world_and_carrier(pool: &SqlitePool) {
    world_with(
        pool,
        WorldSeed::new(WORLD, CREATOR, "MindCore Prod", "mindcore-prod"),
    )
    .await;
    sqlx::query(
        "INSERT OR IGNORE INTO creators (creator_id, display_name, status, cached_at, data) \
         VALUES (?, 'Other Creator', 'active', datetime('now'), '{}')",
    )
    .bind(OTHER_CREATOR)
    .execute(pool)
    .await
    .expect("seed other creator");
    sqlx::query(
        "INSERT OR IGNORE INTO knowledge_holders (holder_entry_id, creator_id, created_at) \
         VALUES (?, ?, datetime('now'))",
    )
    .bind(HOLDER_SELF)
    .bind(CREATOR)
    .execute(pool)
    .await
    .expect("seed self holder");
    sqlx::query(
        "INSERT OR IGNORE INTO knowledge_holders (holder_entry_id, creator_id, created_at) \
         VALUES (?, ?, datetime('now'))",
    )
    .bind(HOLDER_OTHER)
    .bind(OTHER_CREATOR)
    .execute(pool)
    .await
    .expect("seed other holder");
    let modules = json!({
        "cognition": { "records": [], "world_facts": [], "extensions": {} }
    });
    sqlx::query(
        "INSERT INTO kb_key_blocks \
         (key_block_id, owner_kind, world_id, block_type, canonical_name, status, revision, \
          body_json, created_at, modules_json, extensions_nexus_json) \
         VALUES (?, 'world', ?, 'item', 'Prod Carrier', 'confirmed', 1, \
                 '{\"summary\":\"cognition carrier\"}', datetime('now'), ?, '{}')",
    )
    .bind(CARRIER)
    .bind(WORLD)
    .bind(serde_json::to_string(&modules).expect("modules json"))
    .execute(pool)
    .await
    .expect("seed carrier");
}

async fn seed_kb_entry(
    pool: &SqlitePool,
    id: &str,
    name: &str,
    summary: &str,
    disclosure: Option<&str>,
    holder_entry_id: Option<&str>,
) {
    let body = json!({ "summary": summary });
    sqlx::query(
        "INSERT INTO kb_key_blocks \
         (key_block_id, owner_kind, world_id, holder_entry_id, disclosure, block_type, \
          canonical_name, status, revision, body_json, created_at, extensions_nexus_json) \
         VALUES (?, 'world', ?, ?, ?, 'item', ?, 'confirmed', 1, ?, datetime('now'), '{}')",
    )
    .bind(id)
    .bind(WORLD)
    .bind(holder_entry_id)
    .bind(disclosure)
    .bind(name)
    .bind(serde_json::to_string(&body).expect("body json"))
    .execute(pool)
    .await
    .expect("seed kb entry");
}

async fn seed_memory_record(pool: &SqlitePool, record_id: &str, text: &str, revision: i64) {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let content = serde_json::to_string(&json!({ "text": text })).expect("content json");
    let provenance = serde_json::to_string(&json!({
        "anchors": [],
        "captured_at": now,
        "captured_by": CREATOR,
        "source_context_ids": [],
    }))
    .expect("provenance json");
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at, extensions_json) \
         VALUES (?, ?, ?, 'nexus.custom', ?, 'shared', NULL, ?, \
                 NULL, NULL, NULL, ?, ?, ?, '{}')",
    )
    .bind(record_id)
    .bind(LOCAL_SPACE_ID)
    .bind(SUBJECT)
    .bind(&content)
    .bind(&provenance)
    .bind(revision)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .expect("seed memory record");
}

fn recall_request(query: &str) -> MemoryRecallRequest {
    dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "query": query,
        "selection": { "mode": "subject_all" },
        "budget": { "max_items": 10 },
    }))
}

fn cognition_record(record_id: &str, note: &str, evidence: &Value) -> Value {
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": {
            "kind": "knowledge_entry",
            "id": CARRIER,
            "namespace": "mindcore",
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "id": "kb_public_cite",
                "namespace": "mindcore",
            },
            "target_id": note,
            "kind": "proposition",
        },
        "assessor": {
            "kind": "knowledge_entry",
            "id": CARRIER,
            "namespace": "mindcore",
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": evidence,
        },
        "assessment_context": { "context_id": "ctx_prod_gate" },
        "effective_at": "2026-12-31T10:00:00Z",
        "assessed_at": "2026-12-31T10:05:00Z",
        "view": "current",
        "q": {
            "value": 0.6,
            "assertion": "belief_attribution",
            "method": "single_self_report",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    })
}

struct SyncEmbedder {
    identity: EmbeddingIdentity,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    paused_once: AtomicBool,
}

#[async_trait]
impl Embedder for SyncEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        if !self.paused_once.swap(true, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
    }
}

struct SyncReasoner {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl Reasoner for SyncReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(json!({ "action": "promote", "evidence_ids": [] }))
    }
}

struct AutoSettlePolicy;

#[async_trait]
impl PolicyHook for AutoSettlePolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::AutoSettle)
    }
}

#[tokio::test]
async fn per_leg_recall_allows_concurrent_writer_and_revalidates() {
    let env = setup().await;
    seed_world_and_carrier(&env.pool).await;
    seed_memory_record(&env.pool, "mem_rec_1", "north gate opens at dawn", 1).await;
    seed_kb_entry(
        &env.pool,
        "kb_reval_1",
        "North Gate",
        "north gate guard schedule",
        None,
        None,
    )
    .await;

    // Case 1: concurrent writer commits while embed_batch is paused AND bumps
    // the recalled memory record's revision -> recall_context must report REVISION_CONFLICT.
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let embedder = SyncEmbedder {
        identity: test_identity(),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        paused_once: AtomicBool::new(false),
    };
    let driver = env.core.settlement_driver().expect("settlement driver");
    let engine = driver.workflows();
    let request = recall_request("north gate");
    let principal = env.admin.clone();

    let entered_wait = entered.notified();
    let mut recall_task = tokio::spawn(async move {
        let services = HostServices::single_threaded();
        let caps = MindCapabilities {
            embedder: Some(&embedder),
            reasoner: None,
            router: None,
            policy_hook: None,
            services: &services,
        };
        engine
            .recall_context(
                &principal,
                &request,
                NonZeroUsize::new(4096).expect("budget"),
                &caps,
            )
            .await
    });

    tokio::select! {
        () = entered_wait => {}
        res = &mut recall_task => {
            panic!("recall_task exited before embed_batch: {res:?}");
        }
        () = tokio::time::sleep(Duration::from_secs(2)) => {
            panic!("embed_batch entered timed out");
        }
    }

    let write_start = Instant::now();
    let mut tx = nexus_local_db::begin_immediate(&env.pool)
        .await
        .expect("concurrent writer must not hit SQLITE_BUSY");
    sqlx::query("UPDATE memory_records SET revision = revision + 1 WHERE record_id = 'mem_rec_1'")
        .execute(&mut *tx)
        .await
        .expect("bump memory revision");
    tx.commit().await.expect("concurrent commit");
    assert!(
        write_start.elapsed() < Duration::from_secs(2),
        "concurrent writer should commit promptly while embedder runs"
    );

    release.notify_one();
    let err = recall_task
        .await
        .expect("recall task joined")
        .expect_err("bumped memory revision must trigger REVISION_CONFLICT");
    assert!(
        matches!(
            err,
            SpiError::Settlement(ref r) if r.code == SpokeRejectCode::RevisionConflict
        ),
        "expected REVISION_CONFLICT for memory bump, got {err:?}"
    );

    // Case 2: concurrent writer bumps a scoped kb_key_blocks row while embedder runs ->
    // recall_context with settlement_driver_with_scope must return REVISION_CONFLICT.
    let scope = KnowledgeReadScope::actor_view(HOLDER_SELF, vec![KnowledgeOwnerRef::world(WORLD)])
        .expect("scope");
    let entered2 = Arc::new(Notify::new());
    let release2 = Arc::new(Notify::new());
    let embedder2 = SyncEmbedder {
        identity: test_identity(),
        entered: Arc::clone(&entered2),
        release: Arc::clone(&release2),
        paused_once: AtomicBool::new(false),
    };
    let scoped_driver = env
        .core
        .settlement_driver_with_scope(scope, Some(CARRIER.to_owned()))
        .expect("scoped driver");
    let scoped_engine = scoped_driver.workflows();
    let request2 = recall_request("north gate");
    let principal2 = env.admin.clone();

    let entered_wait2 = entered2.notified();
    let recall_task2 = tokio::spawn(async move {
        let services = HostServices::single_threaded();
        let caps = MindCapabilities {
            embedder: Some(&embedder2),
            reasoner: None,
            router: None,
            policy_hook: None,
            services: &services,
        };
        scoped_engine
            .recall_context(
                &principal2,
                &request2,
                NonZeroUsize::new(4096).expect("budget"),
                &caps,
            )
            .await
    });

    tokio::time::timeout(Duration::from_secs(2), entered_wait2)
        .await
        .expect("second embed_batch entered");

    let mut tx2 = nexus_local_db::begin_immediate(&env.pool)
        .await
        .expect("concurrent kb writer must not hit SQLITE_BUSY");
    sqlx::query(
        "UPDATE kb_key_blocks SET revision = revision + 1 WHERE key_block_id = 'kb_reval_1'",
    )
    .execute(&mut *tx2)
    .await
    .expect("bump kb revision");
    tx2.commit().await.expect("concurrent kb commit");

    release2.notify_one();
    let err2 = tokio::time::timeout(Duration::from_secs(5), recall_task2)
        .await
        .expect("second recall task finished in time")
        .expect("second recall task joined")
        .expect_err("bumped kb revision must trigger REVISION_CONFLICT");
    assert!(
        matches!(
            err2,
            SpiError::Settlement(ref r) if r.code == SpokeRejectCode::RevisionConflict
        ),
        "expected REVISION_CONFLICT for kb bump, got {err2:?}"
    );
}

#[tokio::test]
async fn per_leg_absorb_allows_concurrent_writer_during_reasoner() {
    let env = setup().await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let reasoner = SyncReasoner {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    };
    let policy = AutoSettlePolicy;
    let driver = env.core.settlement_driver().expect("settlement driver");
    let engine = driver.workflows();
    let principal = env.admin.clone();
    let request: MemoryCaptureRequest = dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "content": { "text": "The east watch rotates at midnight." },
        "capture_scope": { "visibility": "shared" },
        "idempotency_key": "k-prod-absorb-concurrent",
        "extensions": {
            "mindcore": {
                "provenance_kind": "manual_note",
                "author_id": CREATOR,
                "note": "prod settlement test",
            }
        },
    }));

    let entered_wait = entered.notified();
    let absorb_task = tokio::spawn(async move {
        let services = HostServices::single_threaded();
        let caps = MindCapabilities {
            embedder: None,
            reasoner: Some(&reasoner),
            router: None,
            policy_hook: Some(&policy),
            services: &services,
        };
        engine.absorb(&principal, &request, None, &caps).await
    });

    tokio::time::timeout(Duration::from_secs(2), entered_wait)
        .await
        .expect("reason_structured entered");

    let mut tx = nexus_local_db::begin_immediate(&env.pool)
        .await
        .expect("concurrent writer must not hit SQLITE_BUSY during reasoner");
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at, extensions_json) \
         VALUES ('mem_concurrent_side', ?, ?, 'nexus.custom', '{\"text\":\"side write\"}', \
                 'shared', NULL, '{\"anchors\":[]}', NULL, NULL, NULL, 1, datetime('now'), datetime('now'), '{}')",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(SUBJECT)
    .execute(&mut *tx)
    .await
    .expect("concurrent insert");
    tx.commit().await.expect("concurrent commit");

    release.notify_one();
    let outcomes = absorb_task
        .await
        .expect("absorb task joined")
        .expect("absorb succeeds");
    assert_eq!(outcomes.len(), 1);
    let settled_id = match &outcomes[0] {
        AbsorbCandidateOutcome::Settled { record_ids, .. } => record_ids[0].clone(),
        other => panic!("expected settled record outcome, got {other:?}"),
    };
    let journal_state: String =
        sqlx::query_scalar("SELECT state FROM memory_journal WHERE space_id = ? LIMIT 1")
            .bind(LOCAL_SPACE_ID)
            .fetch_one(&env.pool)
            .await
            .expect("journal row");
    assert_eq!(journal_state, "applied");
    let receipt_state: String = sqlx::query_scalar(
        "SELECT status FROM memory_receipts WHERE space_id = ? AND op = 'memory.candidates.review' LIMIT 1",
    )
    .bind(LOCAL_SPACE_ID)
    .fetch_one(&env.pool)
    .await
    .expect("review receipt row");
    assert_eq!(receipt_state, "committed");
    let live_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_records WHERE space_id = ? AND record_id = ? AND tombstone_json IS NULL",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&settled_id)
    .fetch_one(&env.pool)
    .await
    .expect("count live record");
    assert_eq!(live_count, 1);
}

#[tokio::test]
async fn production_cognition_append_enforces_lint_evidence_grants_and_cas() {
    let env = setup().await;
    seed_world_and_carrier(&env.pool).await;
    seed_memory_record(&env.pool, "mem_live_cite", "north gate watch log", 1).await;
    seed_kb_entry(
        &env.pool,
        "kb_public_cite",
        "Gate Charter",
        "public charter text",
        None,
        None,
    )
    .await;
    seed_kb_entry(
        &env.pool,
        "kb_private_other",
        "Secret Order",
        "private order for another holder",
        Some("owner-private"),
        Some(HOLDER_OTHER),
    )
    .await;
    let scope = KnowledgeReadScope::actor_view(HOLDER_SELF, vec![KnowledgeOwnerRef::world(WORLD)])
        .expect("scope");

    // 1. Valid record citing live memory_record AND admitted knowledge_entry succeeds atomically.
    let valid_record = cognition_record(
        "cog_prod_1",
        "Guard confirmed north gate watch.",
        &json!([
            { "kind": "memory_record", "id": "mem_live_cite", "namespace": "mindcore" },
            { "kind": "knowledge_entry", "id": "kb_public_cite", "namespace": "nexus" },
        ]),
    );
    let outcome = env
        .core
        .cognition_append(
            &env.admin,
            CognitionAppendRequest {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                holder: carrier_ref(CARRIER),
                expected_carrier_revision: 1,
                record: valid_record,
                cited: vec![CitedRecord {
                    record_id: "mem_live_cite".to_owned(),
                    revision: 1,
                }],
                knowledge_scope: Some(scope.clone()),
                timeout: Duration::from_secs(10),
            },
        )
        .await
        .expect("valid cognition_append");
    assert_eq!(outcome.record_id, "cog_prod_1");
    assert_eq!(outcome.carrier_revision, 2);

    let mut read_tx = env.pool.begin().await.expect("read tx");
    let stored = get_knowledge_entry_in_tx(&mut read_tx, CARRIER)
        .await
        .expect("carrier row");
    read_tx.rollback().await.ok();
    let spoke = knowledge_record_to_spoke(&stored);
    assert_eq!(carrier_records(&spoke).len(), 1);
    let head_seq: i64 = sqlx::query_scalar(
        "SELECT head_seq FROM cognition_carrier_heads WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(CARRIER)
    .fetch_one(&env.pool)
    .await
    .expect("head seq");
    assert_eq!(head_seq, 1);

    // 2. Secret leak in cognition record -> WRITE_LINT_FAILED, zero echo, zero writes.
    let secret = "sk-proj-1234567890abcdefghijklmnop";
    let secret_record = cognition_record(
        "cog_prod_secret",
        &format!("leaked key {secret}"),
        &json!([{ "kind": "memory_record", "id": "mem_live_cite", "namespace": "mindcore" }]),
    );
    let lint_err = env
        .core
        .cognition_append(
            &env.admin,
            CognitionAppendRequest {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                holder: carrier_ref(CARRIER),
                expected_carrier_revision: 2,
                record: secret_record,
                cited: vec![],
                knowledge_scope: Some(scope.clone()),
                timeout: Duration::from_secs(10),
            },
        )
        .await
        .expect_err("secret must be rejected");
    let display = format!("{lint_err}");
    let debug = format!("{lint_err:?}");
    assert!(
        display.contains(WRITE_LINT_FAILED),
        "expected WRITE_LINT_FAILED in Display"
    );
    assert!(
        display.contains("secret_leak"),
        "expected secret_leak rule in Display"
    );
    assert!(!display.contains(secret), "secret echoed in Display");
    assert!(!debug.contains(secret), "secret echoed in Debug");

    // 3. Missing memory_record in basis.evidence -> WRITE_LINT_FAILED (evidence_unavailable).
    let missing_mem = cognition_record(
        "cog_prod_missing_mem",
        "citing missing memory",
        &json!([{ "kind": "memory_record", "id": "mem_does_not_exist", "namespace": "mindcore" }]),
    );
    let err = env
        .core
        .cognition_append(
            &env.admin,
            CognitionAppendRequest {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                holder: carrier_ref(CARRIER),
                expected_carrier_revision: 2,
                record: missing_mem,
                cited: vec![],
                knowledge_scope: Some(scope.clone()),
                timeout: Duration::from_secs(10),
            },
        )
        .await
        .expect_err("missing memory evidence rejected");
    assert!(format!("{err}").contains(WRITE_LINT_FAILED), "got {err}");
    assert!(
        format!("{err}").contains("evidence_unavailable"),
        "got {err}"
    );

    // 4. Unauthorized private knowledge_entry in basis.evidence -> WRITE_LINT_FAILED (evidence_unavailable).
    let private_kb = cognition_record(
        "cog_prod_private_kb",
        "citing unauthorized private entry",
        &json!([{ "kind": "knowledge_entry", "id": "kb_private_other", "namespace": "nexus" }]),
    );
    let err = env
        .core
        .cognition_append(
            &env.admin,
            CognitionAppendRequest {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                holder: carrier_ref(CARRIER),
                expected_carrier_revision: 2,
                record: private_kb,
                cited: vec![],
                knowledge_scope: Some(scope.clone()),
                timeout: Duration::from_secs(10),
            },
        )
        .await
        .expect_err("private kb evidence rejected");
    assert!(format!("{err}").contains(WRITE_LINT_FAILED), "got {err}");
    assert!(
        format!("{err}").contains("evidence_unavailable"),
        "got {err}"
    );

    // 5. Principal without knowledge_write -> Forbidden, zero writes.
    let valid_limited = cognition_record(
        "cog_prod_limited",
        "limited principal attempt",
        &json!([{ "kind": "memory_record", "id": "mem_live_cite", "namespace": "mindcore" }]),
    );
    let err = env
        .core
        .cognition_append(
            &limited(),
            CognitionAppendRequest {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                holder: carrier_ref(CARRIER),
                expected_carrier_revision: 2,
                record: valid_limited,
                cited: vec![],
                knowledge_scope: Some(scope.clone()),
                timeout: Duration::from_secs(10),
            },
        )
        .await
        .expect_err("limited principal must be forbidden");
    assert!(
        matches!(err, CoreError::ForbiddenReason { .. }),
        "expected ForbiddenReason, got {err:?}"
    );

    // 6. Stale expected_carrier_revision -> version_mismatch, zero writes.
    let stale_rec = cognition_record(
        "cog_prod_stale",
        "stale carrier revision",
        &json!([{ "kind": "memory_record", "id": "mem_live_cite", "namespace": "mindcore" }]),
    );
    let err = env
        .core
        .cognition_append(
            &env.admin,
            CognitionAppendRequest {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                holder: carrier_ref(CARRIER),
                expected_carrier_revision: 1,
                record: stale_rec,
                cited: vec![],
                knowledge_scope: Some(scope),
                timeout: Duration::from_secs(10),
            },
        )
        .await
        .expect_err("stale revision must conflict");
    assert!(
        matches!(err, CoreError::ActorConflict { ref code, .. } if code == "version_mismatch"),
        "expected version_mismatch, got {err:?}"
    );

    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cognition_records WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(CARRIER)
    .fetch_one(&env.pool)
    .await
    .expect("count cognition records");
    assert_eq!(count, 1, "rejected appends must write zero rows");
    let _ = env.db_path;
}

#[tokio::test]
async fn scoped_kb_recall_and_mind_frame_rank_cjk_ascii_honestly() {
    let env = setup().await;
    seed_world_and_carrier(&env.pool).await;
    seed_memory_record(&env.pool, "mem_frame_1", "north gate briefing", 1).await;
    seed_kb_entry(
        &env.pool,
        "kb_a_unrelated",
        "South Market",
        "南方市场 south market trade",
        None,
        None,
    )
    .await;
    seed_kb_entry(
        &env.pool,
        "kb_b_match",
        "North Gate Guard",
        "北门守卫 north gate patrol",
        None,
        None,
    )
    .await;
    seed_kb_entry(
        &env.pool,
        "kb_c_private_other",
        "Private North Gate",
        "北门守卫 secret north gate plan",
        Some("owner-private"),
        Some(HOLDER_OTHER),
    )
    .await;

    let scope = KnowledgeReadScope::actor_view(HOLDER_SELF, vec![KnowledgeOwnerRef::world(WORLD)])
        .expect("scope");

    // Append one cognition record to the carrier so MindFrame.cognition is populated
    // and carrier revision (2) rises strictly above all packable KB entries (revision 1).
    let cognition_outcome = env
        .core
        .cognition_append(
            &env.admin,
            CognitionAppendRequest {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                holder: carrier_ref(CARRIER),
                expected_carrier_revision: 1,
                record: cognition_record(
                    "cog_frame_1",
                    "北门巡逻确认",
                    &json!([{ "kind": "memory_record", "id": "mem_frame_1", "namespace": "mindcore" }]),
                ),
                cited: vec![CitedRecord {
                    record_id: "mem_frame_1".to_owned(),
                    revision: 1,
                }],
                knowledge_scope: Some(scope.clone()),
                timeout: Duration::from_secs(10),
            },
        )
        .await
        .expect("seed carrier cognition");
    assert_eq!(cognition_outcome.carrier_revision, 2);

    // 1. recall_snapshot returns a 32-lowercase-hex KnowledgePin digest.
    let driver = env
        .core
        .settlement_driver_with_scope(scope.clone(), Some(CARRIER.to_owned()))
        .expect("scoped driver");
    let pin_binding = driver.per_leg_binding();
    let snap = pin_binding
        .recall_snapshot(
            &env.admin,
            &recall_request("北门 north gate"),
            &KnowledgeReadPlan::default(),
        )
        .await
        .expect("recall_snapshot");
    let digest = snap
        .knowledge
        .snapshot_digest
        .as_deref()
        .expect("scoped snapshot digest");
    assert_eq!(digest.len(), 32);
    assert!(
        digest
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "digest must be lowercase hex, got {digest}"
    );

    // 2. recall_context packs matching admitted entry first and never leaks private entry.
    let services = HostServices::single_threaded();
    let caps = MindCapabilities {
        embedder: None,
        reasoner: None,
        router: None,
        policy_hook: None,
        services: &services,
    };
    let pack = driver
        .workflows()
        .recall_context(
            &env.admin,
            &recall_request("北门 north gate"),
            NonZeroUsize::new(8192).expect("budget"),
            &caps,
        )
        .await
        .expect("scoped recall_context");
    let packed_ids: Vec<&str> = pack.knowledge.iter().map(|e| e.entry_id.as_str()).collect();
    assert_ne!(packed_ids, [] as [&str; 0]);
    assert_eq!(packed_ids[0], "kb_b_match");
    assert!(!packed_ids.contains(&"kb_c_private_other"));
    assert!(!packed_ids.contains(&CARRIER));

    // 3. assemble_mind_frame ranks CJK+ASCII query match first, excludes private/carrier rows,
    // populates cognition, and reports honest OSS RetrievalReadiness.
    let frame = env
        .core
        .assemble_mind_frame(
            &env.admin,
            MindFrameAssemblyInput {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                memory_request: Some(recall_request("北门 north gate")),
                query: "北门 north gate".to_owned(),
                knowledge_scope: scope.clone(),
                carrier_entry_id: Some(CARRIER.to_owned()),
                budget: 16_384,
                min_reserve: 512,
            },
        )
        .await
        .expect("assemble_mind_frame");
    let fact_ids: Vec<&str> = frame
        .fact_knowledge
        .iter()
        .filter_map(|item| match item {
            FrameItem::Knowledge { entry_id, .. } => Some(entry_id.as_str()),
            FrameItem::Memory { .. } => None,
        })
        .collect();
    assert_eq!(fact_ids, vec!["kb_b_match", "kb_a_unrelated"]);
    assert_eq!(
        frame.watermark.knowledge_rev, cognition_outcome.carrier_revision,
        "Watermark.knowledge_rev must reflect all admitted entries including bound carrier revision"
    );
    assert!(!frame
        .completeness_flags
        .truncated
        .iter()
        .any(|id| id == "kb_c_private_other"));
    let full_cognition = frame.cognition.as_ref().expect("cognition populated");
    assert!(
        frame.completeness_flags.token_meter.m2 <= 16_384 - 512,
        "token_meter must stay within usable budget"
    );
    let expected_full_bytes: usize = frame
        .m2
        .iter()
        .map(|item| serde_json::to_string(item).expect("m2 json").len())
        .sum::<usize>()
        + frame
            .fact_knowledge
            .iter()
            .map(|item| serde_json::to_string(item).expect("fact json").len())
            .sum::<usize>()
        + serde_json::to_string(full_cognition)
            .expect("cognition json")
            .len();
    assert_eq!(
        frame.completeness_flags.token_meter.m2, expected_full_bytes,
        "token_meter must account for m2, fact_knowledge, and cognition bytes"
    );
    assert_eq!(
        frame.completeness_flags.retrieval_readiness,
        Some(RetrievalReadiness {
            lexical: ChannelReadiness::Served,
            vector: ChannelReadiness::Unavailable,
            truncated: 0,
        })
    );

    // 4. Empty query orders deterministically by entry_id ASC.
    let empty_frame = env
        .core
        .assemble_mind_frame(
            &env.admin,
            MindFrameAssemblyInput {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: None,
                memory_request: None,
                query: String::new(),
                knowledge_scope: scope.clone(),
                carrier_entry_id: Some(CARRIER.to_owned()),
                budget: 16_384,
                min_reserve: 512,
            },
        )
        .await
        .expect("empty query assemble_mind_frame");
    let empty_ids: Vec<&str> = empty_frame
        .fact_knowledge
        .iter()
        .filter_map(|item| match item {
            FrameItem::Knowledge { entry_id, .. } => Some(entry_id.as_str()),
            FrameItem::Memory { .. } => None,
        })
        .collect();
    assert_eq!(empty_ids, vec!["kb_a_unrelated", "kb_b_match"]);

    // 5. Tight budget packs kb_b_match only, truncates kb_a_unrelated and the
    // overflowed cognition record, omits cognition when zero records fit, never
    // leaks private or carrier ids into truncated, and reports honest RetrievalReadiness.
    let first_item_bytes = serde_json::to_string(&frame.fact_knowledge[0])
        .expect("serialize first knowledge frame item")
        .len();
    let min_reserve = 64;
    let tight_budget = min_reserve + first_item_bytes;
    let tight_frame = env
        .core
        .assemble_mind_frame(
            &env.admin,
            MindFrameAssemblyInput {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: None,
                memory_request: None,
                query: "北门 north gate".to_owned(),
                knowledge_scope: scope.clone(),
                carrier_entry_id: Some(CARRIER.to_owned()),
                budget: tight_budget,
                min_reserve,
            },
        )
        .await
        .expect("tight-budget assemble_mind_frame");
    let tight_ids: Vec<&str> = tight_frame
        .fact_knowledge
        .iter()
        .filter_map(|item| match item {
            FrameItem::Knowledge { entry_id, .. } => Some(entry_id.as_str()),
            FrameItem::Memory { .. } => None,
        })
        .collect();
    assert_eq!(tight_ids, vec!["kb_b_match"]);
    assert_eq!(tight_frame.fact_knowledge.len(), 1);
    assert!(
        tight_frame.cognition.is_none(),
        "cognition must be omitted when zero records fit"
    );
    assert_eq!(
        tight_frame.completeness_flags.token_meter.m2, first_item_bytes,
        "omitted cognition must add zero wrapper bytes to token_meter"
    );
    assert!(
        tight_frame.completeness_flags.token_meter.m2 <= tight_budget.saturating_sub(min_reserve)
    );
    assert_eq!(
        tight_frame.completeness_flags.truncated,
        vec!["kb_a_unrelated", "cog_frame_1"]
    );
    assert!(!tight_frame
        .completeness_flags
        .truncated
        .iter()
        .any(|id| id == "kb_c_private_other" || id == CARRIER));
    let tight_readiness = tight_frame
        .completeness_flags
        .retrieval_readiness
        .as_ref()
        .expect("retrieval_readiness present");
    assert_eq!(tight_readiness.truncated, 2);
    assert_eq!(tight_readiness.vector, ChannelReadiness::Unavailable);
    assert_eq!(tight_readiness.lexical, ChannelReadiness::Served);

    // 6. Partial cognition trimming: append a second cognition record (bumping
    // carrier revision to 3) and size the budget to fit both fact_knowledge
    // entries plus only the first cognition record.
    let second_cognition = env
        .core
        .cognition_append(
            &env.admin,
            CognitionAppendRequest {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                holder: carrier_ref(CARRIER),
                expected_carrier_revision: 2,
                record: cognition_record(
                    "cog_frame_2",
                    "北门二次巡逻记录",
                    &json!([{ "kind": "memory_record", "id": "mem_frame_1", "namespace": "mindcore" }]),
                ),
                cited: vec![CitedRecord {
                    record_id: "mem_frame_1".to_owned(),
                    revision: 1,
                }],
                knowledge_scope: Some(scope.clone()),
                timeout: Duration::from_secs(10),
            },
        )
        .await
        .expect("append second carrier cognition");
    assert_eq!(second_cognition.carrier_revision, 3);

    let fact_total_bytes: usize = frame
        .fact_knowledge
        .iter()
        .map(|item| serde_json::to_string(item).expect("fact item json").len())
        .sum();
    let one_cog_wrapper = json!({
        "carrier_entry_id": CARRIER,
        "carrier_revision": second_cognition.carrier_revision,
        "records": [full_cognition["records"][0].clone()],
    });
    let one_cog_bytes = serde_json::to_string(&one_cog_wrapper)
        .expect("single cognition json")
        .len();
    let partial_usable = fact_total_bytes + one_cog_bytes;
    let partial_frame = env
        .core
        .assemble_mind_frame(
            &env.admin,
            MindFrameAssemblyInput {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: None,
                memory_request: None,
                query: "北门 north gate".to_owned(),
                knowledge_scope: scope,
                carrier_entry_id: Some(CARRIER.to_owned()),
                budget: min_reserve + partial_usable,
                min_reserve,
            },
        )
        .await
        .expect("partial-cognition assemble_mind_frame");
    assert_eq!(
        partial_frame.watermark.knowledge_rev,
        second_cognition.carrier_revision
    );
    assert_eq!(partial_frame.fact_knowledge.len(), 2);
    let partial_cog = partial_frame
        .cognition
        .as_ref()
        .expect("first cognition record fits");
    let partial_records = partial_cog["records"]
        .as_array()
        .expect("cognition records array");
    assert_eq!(partial_records.len(), 1);
    assert_eq!(partial_records[0]["record_id"], "cog_frame_1");
    assert_eq!(
        partial_frame.completeness_flags.truncated,
        vec!["cog_frame_2"]
    );
    assert_eq!(
        partial_frame
            .completeness_flags
            .retrieval_readiness
            .as_ref()
            .expect("readiness")
            .truncated,
        1
    );
    assert_eq!(
        partial_frame.completeness_flags.token_meter.m2,
        partial_usable
    );
    assert!(partial_frame.completeness_flags.token_meter.m2 <= partial_usable);
}

#[tokio::test]
async fn assemble_mind_frame_fails_closed_on_out_of_scope_carrier() {
    let env = setup().await;
    seed_world_and_carrier(&env.pool).await;
    world_with(
        &env.pool,
        WorldSeed::new(WORLD_FOREIGN, CREATOR, "Foreign World", "mindcore-foreign"),
    )
    .await;

    let modules = json!({
        "cognition": {
            "records": [{ "record_id": "cog_secret_leak", "kind": "belief" }],
            "world_facts": [],
            "extensions": {}
        }
    });
    let modules_json = serde_json::to_string(&modules).expect("modules json");

    // 1. Carrier in a second world outside scope.containers().
    sqlx::query(
        "INSERT INTO kb_key_blocks \
         (key_block_id, owner_kind, world_id, block_type, canonical_name, status, revision, \
          body_json, created_at, modules_json, extensions_nexus_json) \
         VALUES ('kb_foreign_carrier', 'world', ?, 'item', 'Foreign Carrier', 'confirmed', 1, \
                 '{\"summary\":\"foreign carrier\"}', datetime('now'), ?, '{}')",
    )
    .bind(WORLD_FOREIGN)
    .bind(&modules_json)
    .execute(&env.pool)
    .await
    .expect("seed foreign carrier");

    // 2. Owner-private carrier owned by HOLDER_OTHER inside WORLD.
    sqlx::query(
        "INSERT INTO kb_key_blocks \
         (key_block_id, owner_kind, world_id, holder_entry_id, disclosure, block_type, \
          canonical_name, status, revision, body_json, created_at, modules_json, \
          extensions_nexus_json) \
         VALUES ('kb_private_other_carrier', 'world', ?, ?, 'owner-private', 'item', \
                 'Private Other Carrier', 'confirmed', 1, \
                 '{\"summary\":\"private other carrier\"}', datetime('now'), ?, '{}')",
    )
    .bind(WORLD)
    .bind(HOLDER_OTHER)
    .bind(&modules_json)
    .execute(&env.pool)
    .await
    .expect("seed owner-private carrier");

    let scope = KnowledgeReadScope::actor_view(HOLDER_SELF, vec![KnowledgeOwnerRef::world(WORLD)])
        .expect("scope");

    let foreign_err = env
        .core
        .assemble_mind_frame(
            &env.admin,
            MindFrameAssemblyInput {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: None,
                memory_request: None,
                query: String::new(),
                knowledge_scope: scope.clone(),
                carrier_entry_id: Some("kb_foreign_carrier".to_owned()),
                budget: 8192,
                min_reserve: 256,
            },
        )
        .await
        .expect_err("foreign-world carrier must fail closed");
    assert!(
        matches!(foreign_err, CoreError::NotFound { .. }),
        "expected CoreError::NotFound for foreign-world carrier, got {foreign_err:?}"
    );

    let private_err = env
        .core
        .assemble_mind_frame(
            &env.admin,
            MindFrameAssemblyInput {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: None,
                memory_request: None,
                query: String::new(),
                knowledge_scope: scope,
                carrier_entry_id: Some("kb_private_other_carrier".to_owned()),
                budget: 8192,
                min_reserve: 256,
            },
        )
        .await
        .expect_err("other-holder owner-private carrier must fail closed");
    assert!(
        matches!(private_err, CoreError::NotFound { .. }),
        "expected CoreError::NotFound for other-holder owner-private carrier, got {private_err:?}"
    );
}

#[tokio::test]
async fn production_vector_eviction_methods_work_without_test_hooks() {
    let env = setup().await;
    seed_memory_record(&env.pool, "mem_evict_1", "alpha", 1).await;
    seed_memory_record(&env.pool, "mem_evict_2", "beta", 1).await;

    let id_v1 = nexus_identity("v1");
    let id_v2 = nexus_identity("v2");
    let h1 = match vectors::identity_hash(
        &id_v1.provider_id,
        &id_v1.model_id,
        &id_v1.model_version,
        id_v1.dim,
    ) {
        spoke_operations::SpokeResult::Ok(h) => h,
        spoke_operations::SpokeResult::Reject(r) => panic!("hash v1: {r:?}"),
    };
    let h2 = match vectors::identity_hash(
        &id_v2.provider_id,
        &id_v2.model_id,
        &id_v2.model_version,
        id_v2.dim,
    ) {
        spoke_operations::SpokeResult::Ok(h) => h,
        spoke_operations::SpokeResult::Reject(r) => panic!("hash v2: {r:?}"),
    };

    let mut tx = nexus_local_db::begin_immediate(&env.pool)
        .await
        .expect("seed vectors tx");
    let _ = vectors::upsert_record_vector(&mut *tx, "mem_evict_1", &h1, 1, &[1.0, 0.0]).await;
    let _ = vectors::upsert_record_vector(&mut *tx, "mem_evict_2", &h1, 1, &[0.0, 1.0]).await;
    let _ = vectors::upsert_record_vector(&mut *tx, "mem_evict_1", &h2, 1, &[0.5, 0.5]).await;
    let _ = vectors::upsert_record_vector(&mut *tx, "mem_evict_2", &h2, 1, &[0.2, 0.8]).await;
    tx.commit().await.expect("commit seeded vectors");

    let count_all_vectors = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_embedding_vectors")
            .fetch_one(&env.pool)
            .await
            .expect("count all vectors")
    };
    assert_eq!(count_all_vectors().await, 4);

    // 1. Read-only principal (recall + knowledge_read, no review grant) -> ForbiddenReason.
    let err = env
        .core
        .evict_embedding_identity(&limited(), LOCAL_SPACE_ID, &id_v1)
        .await
        .expect_err("limited principal cannot evict identity");
    assert!(
        matches!(err, CoreError::ForbiddenReason { .. }),
        "expected ForbiddenReason for limited principal identity eviction, got {err:?}"
    );
    let err = env
        .core
        .evict_record_vectors(&limited(), LOCAL_SPACE_ID, "mem_evict_1")
        .await
        .expect_err("limited principal cannot evict record vectors");
    assert!(
        matches!(err, CoreError::ForbiddenReason { .. }),
        "expected ForbiddenReason for limited principal record eviction, got {err:?}"
    );
    assert_eq!(count_all_vectors().await, 4);

    // 2. Ungranted stranger (OTHER_CREATOR) -> ForbiddenReason.
    let err = env
        .core
        .evict_embedding_identity(&stranger(), LOCAL_SPACE_ID, &id_v1)
        .await
        .expect_err("stranger cannot evict identity");
    assert!(
        matches!(err, CoreError::ForbiddenReason { .. }),
        "expected ForbiddenReason for stranger identity eviction, got {err:?}"
    );
    let err = env
        .core
        .evict_record_vectors(&stranger(), LOCAL_SPACE_ID, "mem_evict_1")
        .await
        .expect_err("stranger cannot evict record vectors");
    assert!(
        matches!(err, CoreError::ForbiddenReason { .. }),
        "expected ForbiddenReason for stranger record eviction, got {err:?}"
    );
    assert_eq!(count_all_vectors().await, 4);

    // 3. CoreAccess::ReadOnly core handle -> Forbidden.
    let ro_core = CoreService::open(CoreOpenOptions {
        user_home: env.user_home.clone(),
        access: CoreAccess::ReadOnly,
    })
    .await
    .expect("open read-only core");
    let err = ro_core
        .evict_embedding_identity(&env.admin, LOCAL_SPACE_ID, &id_v1)
        .await
        .expect_err("read-only core cannot evict identity");
    assert!(
        matches!(err, CoreError::Forbidden { .. }),
        "expected Forbidden for read-only core identity eviction, got {err:?}"
    );
    let err = ro_core
        .evict_record_vectors(&env.admin, LOCAL_SPACE_ID, "mem_evict_1")
        .await
        .expect_err("read-only core cannot evict record vectors");
    assert!(
        matches!(err, CoreError::Forbidden { .. }),
        "expected Forbidden for read-only core record eviction, got {err:?}"
    );
    ro_core.close().await.expect("close read-only core");
    assert_eq!(count_all_vectors().await, 4);

    // 4. Unconfigured NexusEmbeddingIdentity -> ActorInput.
    let unconfigured = EmbeddingProvider::identity(&NexusNoEmbeddings);
    let err = env
        .core
        .evict_embedding_identity(&env.admin, LOCAL_SPACE_ID, unconfigured)
        .await
        .expect_err("unconfigured identity must be rejected");
    assert!(
        matches!(err, CoreError::ActorInput(_)),
        "expected ActorInput for unconfigured identity, got {err:?}"
    );
    assert_eq!(count_all_vectors().await, 4);

    // 5. Blank/whitespace record_id -> ActorInput.
    let err = env
        .core
        .evict_record_vectors(&env.admin, LOCAL_SPACE_ID, "   ")
        .await
        .expect_err("blank record_id must be rejected");
    assert!(
        matches!(err, CoreError::ActorInput(_)),
        "expected ActorInput for blank record_id, got {err:?}"
    );
    assert_eq!(count_all_vectors().await, 4);

    // Positive evictions with review grant succeed cleanly.
    let evicted_id = env
        .core
        .evict_embedding_identity(&env.admin, LOCAL_SPACE_ID, &id_v1)
        .await
        .expect("evict_embedding_identity");
    assert_eq!(evicted_id, 2);

    let remaining_v2: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_embedding_vectors WHERE identity_hash = ?")
            .bind(&h2)
            .fetch_one(&env.pool)
            .await
            .expect("count v2");
    assert_eq!(remaining_v2, 2);

    let evicted_rec = env
        .core
        .evict_record_vectors(&env.admin, LOCAL_SPACE_ID, "mem_evict_1")
        .await
        .expect("evict_record_vectors");
    assert_eq!(evicted_rec, 1);

    let remaining_other: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_embedding_vectors WHERE record_id = 'mem_evict_2' AND identity_hash = ?",
    )
    .bind(&h2)
    .fetch_one(&env.pool)
    .await
    .expect("count remaining sibling");
    assert_eq!(remaining_other, 1);
}

struct PromoteReasoner;

#[async_trait]
impl Reasoner for PromoteReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        Ok(json!({ "action": "promote", "evidence_ids": [] }))
    }
}

fn capture_request(idempotency_key: &str, text: &str) -> MemoryCaptureRequest {
    dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "content": { "text": text },
        "capture_scope": { "visibility": "shared" },
        "idempotency_key": idempotency_key,
        "extensions": {
            "mindcore": {
                "provenance_kind": "manual_note",
                "author_id": CREATOR,
                "note": "prod settlement regression test",
            }
        },
    }))
}

#[tokio::test]
async fn failed_publication_schedules_recovery_for_same_open_core() {
    let env = setup().await;
    seed_world_and_carrier(&env.pool).await;
    seed_memory_record(&env.pool, "mem_recov_cite", "recovery citation seed", 1).await;
    let scope = KnowledgeReadScope::actor_view(HOLDER_SELF, vec![KnowledgeOwnerRef::world(WORLD)])
        .expect("scope");

    let file_root =
        nexus_home_layout::operational_workspace_dir(&env.user_home, CREATOR, "default")
            .join(FILES_DIR);
    let backup_root = file_root.with_extension("bak");
    let driver = env
        .core
        .settlement_driver_with_scope(scope.clone(), Some(CARRIER.to_owned()))
        .expect("scoped driver");
    let engine = driver.workflows();
    let per_leg = driver.per_leg_binding();
    let reasoner = PromoteReasoner;
    let policy = AutoSettlePolicy;
    let services = HostServices::single_threaded();
    let caps = MindCapabilities {
        embedder: None,
        reasoner: Some(&reasoner),
        router: None,
        policy_hook: Some(&policy),
        services: &services,
    };

    let count_journal = |state: &'static str| {
        let pool = env.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM memory_journal WHERE space_id = ? AND state = ?",
            )
            .bind(LOCAL_SPACE_ID)
            .bind(state)
            .fetch_one(&pool)
            .await
            .expect("count journal rows")
        }
    };

    // 1. Block memory-store with a regular file so StagedFilePublisher::publish fails
    // after tx1 commits a pending journal intent; verify PerLegWorkflowBinding::recall_snapshot
    // on the SAME open CoreService automatically recovers and settles it to 'applied'.
    assert!(
        !file_root.exists(),
        "memory-store should not exist before first publish"
    );
    std::fs::write(&file_root, b"transient-blocker").expect("place blocker file");

    let req1 = capture_request("k-recov-1", "First watch entry after fault.");
    let err = engine
        .absorb(&env.admin, &req1, None, &caps)
        .await
        .expect_err("publication failure must fail absorb");
    assert!(
        format!("{err:?}").contains("publication failed"),
        "expected publication failure, got {err:?}"
    );
    assert_eq!(count_journal("pending").await, 1);
    assert_eq!(count_journal("applied").await, 0);

    // Clear the transient filesystem fault; next leg on the SAME open CoreService
    // must automatically drive recovery and serve reads instead of withholding.
    std::fs::remove_file(&file_root).expect("remove blocker file");
    let snap = per_leg
        .recall_snapshot(
            &env.admin,
            &recall_request("First watch"),
            &KnowledgeReadPlan::default(),
        )
        .await
        .expect("next per-leg read on same CoreService must auto-recover");
    assert!(
        !snap.records.is_empty(),
        "recovered recall should serve records"
    );
    assert_eq!(count_journal("pending").await, 0);
    assert_eq!(count_journal("applied").await, 1);

    // 2. Trigger a second publication failure and verify CoreService::assemble_mind_frame
    // on the SAME open CoreService automatically recovers and settles it.
    std::fs::rename(&file_root, &backup_root).expect("stash memory-store");
    std::fs::write(&file_root, b"transient-blocker-2").expect("place second blocker");

    let req2 = capture_request("k-recov-2", "Second watch entry after fault.");
    engine
        .absorb(&env.admin, &req2, None, &caps)
        .await
        .expect_err("second publication failure must fail absorb");
    assert_eq!(count_journal("pending").await, 1);

    std::fs::remove_file(&file_root).expect("remove second blocker");
    std::fs::rename(&backup_root, &file_root).expect("restore memory-store");
    let frame = env
        .core
        .assemble_mind_frame(
            &env.admin,
            MindFrameAssemblyInput {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                memory_request: Some(recall_request("Second watch")),
                query: "Second watch".to_owned(),
                knowledge_scope: scope.clone(),
                carrier_entry_id: Some(CARRIER.to_owned()),
                budget: 16_384,
                min_reserve: 512,
            },
        )
        .await
        .expect("assemble_mind_frame on same CoreService must auto-recover");
    assert_ne!(frame.m2, [] as [FrameItem; 0]);
    assert_eq!(count_journal("pending").await, 0);
    assert_eq!(count_journal("applied").await, 2);

    // 3. Trigger a third publication failure and verify CoreService::cognition_append
    // on the SAME open CoreService automatically recovers instead of withholding.
    std::fs::rename(&file_root, &backup_root).expect("stash memory-store again");
    std::fs::write(&file_root, b"transient-blocker-3").expect("place third blocker");

    let req3 = capture_request("k-recov-3", "Third watch entry after fault.");
    engine
        .absorb(&env.admin, &req3, None, &caps)
        .await
        .expect_err("third publication failure must fail absorb");
    assert_eq!(count_journal("pending").await, 1);

    std::fs::remove_file(&file_root).expect("remove third blocker");
    std::fs::rename(&backup_root, &file_root).expect("restore memory-store again");
    let outcome = env
        .core
        .cognition_append(
            &env.admin,
            CognitionAppendRequest {
                space_id: LOCAL_SPACE_ID.to_owned(),
                subject_id: Some(SUBJECT.to_owned()),
                holder: carrier_ref(CARRIER),
                expected_carrier_revision: 1,
                record: cognition_record(
                    "cog_after_recovery",
                    "appended after automatic recovery",
                    &json!([{ "kind": "memory_record", "id": "mem_recov_cite", "namespace": "mindcore" }]),
                ),
                cited: vec![CitedRecord {
                    record_id: "mem_recov_cite".to_owned(),
                    revision: 1,
                }],
                knowledge_scope: Some(scope),
                timeout: Duration::from_secs(10),
            },
        )
        .await
        .expect("cognition_append on same CoreService must auto-recover");
    assert_eq!(outcome.carrier_revision, 2);
    assert_eq!(count_journal("pending").await, 0);
    assert_eq!(count_journal("applied").await, 3);
}

#[tokio::test]
async fn saved_settlement_driver_refuses_legs_after_context_switch_close_or_readonly() {
    let env = setup().await;
    seed_world_and_carrier(&env.pool).await;
    seed_memory_record(&env.pool, "mem_ctx_1", "context gate record", 1).await;
    let scope = KnowledgeReadScope::actor_view(HOLDER_SELF, vec![KnowledgeOwnerRef::world(WORLD)])
        .expect("scope");

    let saved_driver = env
        .core
        .settlement_driver_with_scope(scope.clone(), Some(CARRIER.to_owned()))
        .expect("save settlement driver");
    let saved_binding = saved_driver.per_leg_binding();
    let config_path = env.user_home.join(".nexus42/config.toml");

    // Baseline: saved binding works while context matches.
    let initial_snap = saved_binding
        .recall_snapshot(
            &env.admin,
            &recall_request("context gate"),
            &KnowledgeReadPlan::default(),
        )
        .await
        .expect("baseline recall_snapshot succeeds");
    assert_eq!(initial_snap.records.len(), 1);

    let cap_req = capture_request("k-ctx-switch", "captured under switched context");
    let cap_body = serde_json::to_value(&cap_req).expect("capture body");
    let valid_cog = cognition_record(
        "cog_ctx_switch",
        "context switch cognition",
        &json!([{ "kind": "memory_record", "id": "mem_ctx_1", "namespace": "mindcore" }]),
    );

    // 1. Switch active creator on disk -> saved driver must refuse read and write legs.
    std::fs::write(
        &config_path,
        format!(
            "active_creator_id = \"{OTHER_CREATOR}\"\n\
             [active_workspace_slug_by_creator]\n\
             \"{OTHER_CREATOR}\" = \"default\"\n"
        ),
    )
    .expect("switch active creator");

    let read_err = saved_binding
        .recall_snapshot(
            &env.admin,
            &recall_request("context gate"),
            &KnowledgeReadPlan::default(),
        )
        .await
        .expect_err("switched creator must refuse recall_snapshot");
    assert!(
        matches!(read_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::NotAuthorized),
        "expected NotAuthorized after creator switch, got {read_err:?}"
    );
    let delib_err = saved_binding
        .deliberate_snapshot(
            &env.admin,
            LOCAL_SPACE_ID,
            Some(SUBJECT),
            &carrier_ref(CARRIER),
            10,
        )
        .await
        .expect_err("switched creator must refuse deliberate_snapshot");
    assert!(
        matches!(delib_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::NotAuthorized),
        "expected NotAuthorized on deliberate_snapshot, got {delib_err:?}"
    );
    let write_err = saved_binding
        .capture(&env.admin, &cap_req, &cap_body)
        .await
        .expect_err("switched creator must refuse capture");
    assert!(
        matches!(write_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::NotAuthorized),
        "expected NotAuthorized on capture, got {write_err:?}"
    );
    let cog_err = saved_binding
        .commit_cognition(
            &env.admin,
            LOCAL_SPACE_ID,
            Some(SUBJECT),
            &carrier_ref(CARRIER),
            1,
            valid_cog.clone(),
            &[],
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .expect_err("switched creator must refuse commit_cognition");
    assert!(
        matches!(cog_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::NotAuthorized),
        "expected NotAuthorized on commit_cognition, got {cog_err:?}"
    );

    // 2. Switch active workspace slug on disk -> saved driver must refuse legs.
    std::fs::write(
        &config_path,
        format!(
            "active_creator_id = \"{CREATOR}\"\n\
             [active_workspace_slug_by_creator]\n\
             \"{CREATOR}\" = \"other-workspace\"\n"
        ),
    )
    .expect("switch active workspace");

    let ws_read_err = saved_binding
        .recall_snapshot(
            &env.admin,
            &recall_request("context gate"),
            &KnowledgeReadPlan::default(),
        )
        .await
        .expect_err("switched workspace must refuse recall_snapshot");
    assert!(
        matches!(ws_read_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::NotAuthorized),
        "expected NotAuthorized after workspace switch, got {ws_read_err:?}"
    );
    let ws_write_err = saved_binding
        .capture(&env.admin, &cap_req, &cap_body)
        .await
        .expect_err("switched workspace must refuse capture");
    assert!(
        matches!(ws_write_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::NotAuthorized),
        "expected NotAuthorized on capture after workspace switch, got {ws_write_err:?}"
    );

    // Restore original selection for ReadOnly and Close checks.
    std::fs::write(
        &config_path,
        format!(
            "active_creator_id = \"{CREATOR}\"\n\
             [active_workspace_slug_by_creator]\n\
             \"{CREATOR}\" = \"default\"\n"
        ),
    )
    .expect("restore active context");

    // 3. ReadOnly CoreService settlement driver allows reads and refuses writes
    // (including settle_recall with non-empty fills).
    let ro_core = CoreService::open(CoreOpenOptions {
        user_home: env.user_home.clone(),
        access: CoreAccess::ReadOnly,
    })
    .await
    .expect("open read-only core");
    let ro_binding = ro_core
        .settlement_driver()
        .expect("ro settlement driver")
        .per_leg_binding();
    let ro_snap = ro_binding
        .recall_snapshot(
            &env.admin,
            &recall_request("context gate"),
            &KnowledgeReadPlan::default(),
        )
        .await
        .expect("read-only recall_snapshot succeeds");
    let ro_fact = snapshot_fact(&ro_snap.records, ro_snap.knowledge);
    let ro_cap_err = ro_binding
        .capture(&env.admin, &cap_req, &cap_body)
        .await
        .expect_err("read-only capture refused");
    assert!(
        matches!(ro_cap_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::NotAuthorized),
        "expected NotAuthorized for read-only capture, got {ro_cap_err:?}"
    );
    let fill = RecordFill {
        record: SettledRecord {
            record_id: "mem_ctx_1".to_owned(),
            revision: 1,
            text: "context gate record".to_owned(),
        },
        vector: vec![1.0, 0.0],
    };
    let ro_settle_err = ro_binding
        .settle_recall(
            &env.admin,
            &recall_request("context gate"),
            Some(&test_identity()),
            &ro_fact,
            &[fill],
            &KnowledgeReadPlan::default(),
            4096,
        )
        .await
        .expect_err("read-only settle_recall with fills refused");
    assert!(
        matches!(ro_settle_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::NotAuthorized),
        "expected NotAuthorized for read-only settle_recall with fills, got {ro_settle_err:?}"
    );
    ro_core.close().await.expect("close read-only core");

    // 4. Closing CoreService refuses subsequent read and write legs on the saved driver.
    env.core.close().await.expect("close core");
    let closed_read_err = saved_binding
        .recall_snapshot(
            &env.admin,
            &recall_request("context gate"),
            &KnowledgeReadPlan::default(),
        )
        .await
        .expect_err("closed core must refuse recall_snapshot");
    assert!(
        matches!(closed_read_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::InternalError),
        "expected InternalError after close on read leg, got {closed_read_err:?}"
    );
    let closed_write_err = saved_binding
        .capture(&env.admin, &cap_req, &cap_body)
        .await
        .expect_err("closed core must refuse capture");
    assert!(
        matches!(closed_write_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::InternalError),
        "expected InternalError after close on write leg, got {closed_write_err:?}"
    );
    let closed_cog_err = saved_binding
        .commit_cognition(
            &env.admin,
            LOCAL_SPACE_ID,
            Some(SUBJECT),
            &carrier_ref(CARRIER),
            1,
            valid_cog,
            &[],
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .expect_err("closed core must refuse commit_cognition");
    assert!(
        matches!(closed_cog_err, SpiError::Settlement(ref r) if r.code == SpokeRejectCode::InternalError),
        "expected InternalError after close on commit_cognition, got {closed_cog_err:?}"
    );
}

#[tokio::test]
async fn per_leg_commit_cognition_enforces_basis_evidence_readability() {
    let env = setup().await;
    seed_world_and_carrier(&env.pool).await;
    seed_memory_record(&env.pool, "mem_leg_live", "live watch evidence", 1).await;
    seed_kb_entry(
        &env.pool,
        "kb_public_cite",
        "Public Watch Charter",
        "admitted charter entry",
        None,
        None,
    )
    .await;
    seed_kb_entry(
        &env.pool,
        "kb_private_other",
        "Private Watch Order",
        "owner-private entry for another holder",
        Some("owner-private"),
        Some(HOLDER_OTHER),
    )
    .await;

    let scope = KnowledgeReadScope::actor_view(HOLDER_SELF, vec![KnowledgeOwnerRef::world(WORLD)])
        .expect("scope");
    let scoped_binding = env
        .core
        .settlement_driver_with_scope(scope, Some(CARRIER.to_owned()))
        .expect("scoped driver")
        .per_leg_binding();
    let unscoped_binding = env
        .core
        .settlement_driver()
        .expect("unscoped driver")
        .per_leg_binding();

    let assert_evidence_unavailable = |err: SpiError| match err {
        SpiError::Settlement(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            let details = reject.details.expect("write lint details");
            assert_eq!(
                details.get("code").and_then(Value::as_str),
                Some(WRITE_LINT_FAILED)
            );
            let violations = details
                .get("violations")
                .and_then(Value::as_array)
                .expect("violations array");
            assert!(
                violations
                    .iter()
                    .any(|v| v.get("rule").and_then(Value::as_str) == Some("evidence_unavailable")),
                "expected evidence_unavailable violation, got {violations:?}"
            );
        }
        other => panic!("expected Settlement WRITE_LINT_FAILED, got {other:?}"),
    };

    // 1. Missing memory_record in basis.evidence is rejected by PerLegWorkflowBinding::commit_cognition.
    let missing_mem = cognition_record(
        "cog_leg_missing_mem",
        "missing memory evidence",
        &json!([{ "kind": "memory_record", "id": "mem_absent", "namespace": "mindcore" }]),
    );
    let err = scoped_binding
        .commit_cognition(
            &env.admin,
            LOCAL_SPACE_ID,
            Some(SUBJECT),
            &carrier_ref(CARRIER),
            1,
            missing_mem,
            &[],
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .expect_err("missing memory evidence must be rejected");
    assert_evidence_unavailable(err);

    // 2. Private / out-of-scope knowledge_entry is rejected by PerLegWorkflowBinding::commit_cognition.
    let private_kb = cognition_record(
        "cog_leg_private_kb",
        "private other-holder kb evidence",
        &json!([{ "kind": "knowledge_entry", "id": "kb_private_other", "namespace": "nexus" }]),
    );
    let err = scoped_binding
        .commit_cognition(
            &env.admin,
            LOCAL_SPACE_ID,
            Some(SUBJECT),
            &carrier_ref(CARRIER),
            1,
            private_kb,
            &[],
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .expect_err("private kb evidence must be rejected");
    assert_evidence_unavailable(err);

    // 3. Unscoped settlement_driver fails closed when citing a knowledge_entry.
    let public_kb_unscoped = cognition_record(
        "cog_leg_unscoped_kb",
        "kb evidence without bound scope",
        &json!([{ "kind": "knowledge_entry", "id": "kb_public_cite", "namespace": "nexus" }]),
    );
    let err = unscoped_binding
        .commit_cognition(
            &env.admin,
            LOCAL_SPACE_ID,
            Some(SUBJECT),
            &carrier_ref(CARRIER),
            1,
            public_kb_unscoped,
            &[],
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .expect_err("unscoped driver must fail closed on knowledge_entry evidence");
    assert_evidence_unavailable(err);

    // 4. Scoped driver accepts a cognition record citing live memory_record AND admitted knowledge_entry.
    let valid_record = cognition_record(
        "cog_leg_valid",
        "admitted memory and kb evidence",
        &json!([
            { "kind": "memory_record", "id": "mem_leg_live", "namespace": "mindcore" },
            { "kind": "knowledge_entry", "id": "kb_public_cite", "namespace": "nexus" },
        ]),
    );
    let new_rev = scoped_binding
        .commit_cognition(
            &env.admin,
            LOCAL_SPACE_ID,
            Some(SUBJECT),
            &carrier_ref(CARRIER),
            1,
            valid_record,
            &[CitedRecord {
                record_id: "mem_leg_live".to_owned(),
                revision: 1,
            }],
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .expect("admitted evidence succeeds via PerLegWorkflowBinding::commit_cognition");
    assert_eq!(new_rev, 2);

    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cognition_records WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(CARRIER)
    .fetch_one(&env.pool)
    .await
    .expect("count cognition records");
    assert_eq!(
        count, 1,
        "rejected commit_cognition calls must write zero rows"
    );
}
