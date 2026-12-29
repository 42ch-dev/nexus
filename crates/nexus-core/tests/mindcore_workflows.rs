//! `CP1` acceptance tests for the Nexus `MindCore` workflow binding: the guarded
//! caller-transaction contract and the exact-vector recall cache.
#![allow(clippy::too_many_lines)] // one end-to-end scenario per test

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nexus_core::CoreService;
use nexus_creator_memory::journal::{EffectPublisher, StagedFilePublisher};
use nexus_creator_memory::mindcore::LOCAL_SPACE_ID;
use nexus_creator_memory::workflows::{
    carrier_records, page_fact, vectors, AbsorbCandidateOutcome, CandidateLifecycle, CitedRecord,
    CognitionReference, ContextPack, Embedder, EmbeddingIdentity, HostServices, KnowledgeReadPlan,
    MemoryCaptureRequest, MemoryRecallRequest, MindCapabilities, PolicyDecision, PolicyHook,
    Principal, Reasoner, RecordFill, RetainedRecord, SettledRecord, SettlementDraft, SpiError,
    SpiMindWorkflows, StructuredReasonRequest, WorkflowBinding,
};
use nexus_creator_memory::MemoryError;
use nexus_local_db::kb_store::get_knowledge_entry_in_tx;
use nexus_local_db::kb_store::seed::{world_with, WorldSeed};
use nexus_spoke_adapter::conversion::knowledge_record_to_spoke;
use serde_json::{json, Value};
use spoke_operations::spoke_schemas::{MemoryRecordsCreateRequest, MemorySubjectsEnsureRequest};
use spoke_operations::{MemoryPort, SpokeRejectCode, SpokeResult};
use sqlx::{Sqlite, SqlitePool, Transaction};
use tempfile::TempDir;

mod common;

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SUBJECT: &str = "sbj_mindcore_workflows";
const PROVIDER: &str = "nexus-test";
const MODEL: &str = "fixed-hash";
const VERSION: &str = "1";
const DIM: usize = 2;
const WORLD: &str = "wld_mindcore_workflows";
const CARRIER: &str = "kb_mindcore_carrier_workflows";

fn dto<T: serde::de::DeserializeOwned>(value: Value) -> T {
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

fn identity() -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: PROVIDER.to_owned(),
        model_id: MODEL.to_owned(),
        model_version: VERSION.to_owned(),
        dim: DIM,
    }
}

fn embed_text(text: &str) -> Vec<f32> {
    if text.contains("north") {
        vec![1.0, 0.0]
    } else if text.contains("south") {
        vec![0.0, 1.0]
    } else {
        vec![0.5, 0.5]
    }
}

struct FixedEmbedder {
    identity: EmbeddingIdentity,
    batches: StdMutex<Vec<Vec<String>>>,
}

impl FixedEmbedder {
    fn new() -> Self {
        Self {
            identity: identity(),
            batches: StdMutex::new(Vec::new()),
        }
    }

    fn take_batches(&self) -> Vec<Vec<String>> {
        std::mem::take(&mut *self.batches.lock().unwrap())
    }
}

#[async_trait]
impl Embedder for FixedEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.batches.lock().unwrap().push(texts.to_vec());
        Ok(texts.iter().map(|text| embed_text(text)).collect())
    }
}

struct Env {
    tmp: TempDir,
    db_path: PathBuf,
    core: CoreService,
    pool: SqlitePool,
    port: Arc<dyn MemoryPort + Send + Sync>,
    admin: Principal,
}

async fn setup() -> Env {
    let common::TestHome {
        _tmp: tmp,
        user_home,
        db_path,
    } = common::seed_home(CREATOR, "default");
    let (core, _active) = common::open_core(&user_home).await;
    let pool = core.pool().clone();
    let port = core.memory_port_for_test().expect("memory port");
    let admin = admin();
    let ensure: MemorySubjectsEnsureRequest = dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
    }));
    ok(port.ensure_subject(&admin, ensure).await);
    Env {
        tmp,
        db_path,
        core,
        pool,
        port,
        admin,
    }
}

async fn seed_carrier(env: &Env) -> String {
    world_with(
        &env.pool,
        WorldSeed::new(WORLD, CREATOR, "MindCore Workflows", "mindcore-workflows"),
    )
    .await;
    let modules = json!({
        "cognition": { "records": [], "world_facts": [], "extensions": {} }
    });
    sqlx::query(
        "INSERT INTO kb_key_blocks \
         (key_block_id, owner_kind, world_id, block_type, canonical_name, status, revision, \
          body_json, created_at, modules_json, extensions_nexus_json) \
         VALUES (?, 'world', ?, 'item', 'MindCore Carrier', 'confirmed', 1, \
                 '{\"summary\":\"cognition carrier\"}', datetime('now'), ?, '{}')",
    )
    .bind(CARRIER)
    .bind(WORLD)
    .bind(serde_json::to_string(&modules).expect("modules json"))
    .execute(&env.pool)
    .await
    .expect("seed carrier");
    CARRIER.to_owned()
}

fn cognition_holder(carrier_id: &str) -> CognitionReference {
    dto(json!({
        "kind": "knowledge_entry",
        "namespace": "mindcore",
        "id": carrier_id,
    }))
}

fn cognition_record(carrier_id: &str, record_id: &str, order: i64) -> Value {
    json!({
        "kind": "belief",
        "order": order,
        "record_id": record_id,
        "holder": {
            "kind": "knowledge_entry",
            "id": carrier_id,
            "namespace": "mindcore",
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "id": "kb_shared_north_gate",
                "namespace": "mindcore",
            },
            "target_id": "prop_north_gate_closed",
            "kind": "proposition",
        },
        "assessor": {
            "kind": "knowledge_entry",
            "id": carrier_id,
            "namespace": "mindcore",
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{
                "kind": "memory_record",
                "id": "mem_hearsay",
                "namespace": "mindcore",
            }],
        },
        "assessment_context": { "context_id": "ctx_dusk_at_the_gate" },
        "effective_at": "2026-11-19T18:00:00Z",
        "assessed_at": "2026-11-19T18:05:00Z",
        "view": "current",
        "q": {
            "value": 0.4,
            "assertion": "belief_attribution",
            "method": "single_self_report",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    })
}

async fn run_commit(
    env: &Env,
    binding: &nexus_core::NexusWorkflowBinding,
    holder: &CognitionReference,
    expected_revision: u64,
    record: Value,
    cited: &[CitedRecord],
) -> (Result<u64, SpiError>, Transaction<'static, Sqlite>) {
    let tx = begin_immediate(&env.pool).await;
    binding.lend_transaction(tx).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let result = WorkflowBinding::commit_cognition(
        binding,
        &env.admin,
        LOCAL_SPACE_ID,
        Some(SUBJECT),
        holder,
        expected_revision,
        record,
        cited,
        deadline,
    )
    .await;
    let tx = binding
        .take_transaction()
        .await
        .expect("caller transaction returned");
    (result, tx)
}

async fn create_record(env: &Env, key: &str, text: &str) -> (String, u64) {
    let request: MemoryRecordsCreateRequest = dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "kind": "nexus.custom",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
    }));
    ok(env.port.create_record(&env.admin, request).await);
    let row: (String, i64) = sqlx::query_as(
        "SELECT record_id, revision FROM memory_records \
         WHERE space_id = ? AND subject_id = ? \
           AND json_extract(content_json, '$.text') = ? \
         ORDER BY record_id DESC LIMIT 1",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(SUBJECT)
    .bind(text)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    (row.0, u64::try_from(row.1).unwrap())
}

fn recall_request() -> MemoryRecallRequest {
    dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "query": "north gate",
        "selection": { "mode": "subject_all" },
        "budget": { "max_items": 10 },
    }))
}

async fn begin_immediate(pool: &SqlitePool) -> Transaction<'static, Sqlite> {
    pool.begin_with("BEGIN IMMEDIATE")
        .await
        .expect("immediate transaction")
}

fn caps<'a>(embedder: &'a FixedEmbedder, services: &'a HostServices) -> MindCapabilities<'a> {
    MindCapabilities {
        embedder: Some(embedder),
        reasoner: None,
        router: None,
        policy_hook: None,
        services,
    }
}

async fn run_recall(
    env: &Env,
    binding: &nexus_core::NexusWorkflowBinding,
    engine: &SpiMindWorkflows,
    embedder: &FixedEmbedder,
) -> ContextPack {
    let request = recall_request();
    let services = HostServices::single_threaded();
    let capabilities = caps(embedder, &services);
    let tx = begin_immediate(&env.pool).await;
    binding.lend_transaction(tx).await;
    let result = engine
        .recall_context(
            &env.admin,
            &request,
            NonZeroUsize::new(4096).expect("budget"),
            &capabilities,
        )
        .await;
    let tx = binding
        .take_transaction()
        .await
        .expect("caller transaction returned");
    match result {
        Ok(pack) => {
            tx.commit().await.expect("caller commit");
            pack
        }
        Err(error) => {
            let _ = tx.rollback().await;
            panic!("recall failed: {error:?}");
        }
    }
}

fn live_ids(pack: &ContextPack) -> Vec<String> {
    pack.records
        .iter()
        .map(|record| match record {
            RetainedRecord::LiveRecord(live) => live.record_id.as_str().to_owned(),
            RetainedRecord::TombstonedRecord(_) => panic!("unexpected tombstoned record"),
        })
        .collect()
}

#[tokio::test]
async fn cognition_settlement_uses_guarded_writer() {
    let env = setup().await;
    let text = "The north gate opens at dawn.";
    let (record_id, revision) = create_record(&env, "k-guarded", text).await;

    // An unregistered raw writer on the same file is fenced.
    let raw = SqlitePool::connect(&format!("sqlite://{}?mode=rwc", env.db_path.display()))
        .await
        .expect("raw pool");
    let plain = sqlx::query(
        "INSERT INTO memory_embedding_vectors \
         (record_id, identity_hash, record_revision, dim, vector) \
         VALUES (?1, 'raw-identity', 1, 2, ?2)",
    )
    .bind(&record_id)
    .bind(vec![0u8; 8])
    .execute(&raw)
    .await
    .expect_err("a plain connection must be fenced");
    let message = plain.to_string();
    assert!(
        message.contains("WRITER_FENCED") || message.contains("no such function: nexus_writer"),
        "expected a writer fence, got: {message}"
    );

    // A connection carrying the protocol scalar functions but no registration
    // row is the "outside the guard" writer shape and receives WRITER_FENCED.
    let migration_epoch: i64 =
        sqlx::query_scalar("SELECT migration_epoch FROM core_workspace_gate WHERE pk = 1")
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let context = nexus_storage_guard::WriterConnectionContext {
        writer_id: "raw_unregistered_workflow_writer".to_owned(),
        protocol_version: 1,
        mode: nexus_storage_guard::WriterMode::Direct,
        migration_epoch,
        engine_epoch: None,
    };
    let unregistered = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .after_connect(move |conn, _| {
            let context = context.clone();
            Box::pin(async move {
                nexus_storage_guard::install_writer_functions(conn, context, None).await
            })
        })
        .connect(&format!("sqlite://{}", env.db_path.display()))
        .await
        .expect("unregistered pool");
    let fenced = sqlx::query(
        "INSERT INTO memory_embedding_vectors \
         (record_id, identity_hash, record_revision, dim, vector) \
         VALUES (?1, 'raw-identity', 1, 2, ?2)",
    )
    .bind(&record_id)
    .bind(vec![0u8; 8])
    .execute(&unregistered)
    .await
    .expect_err("unregistered writer must be fenced");
    assert!(
        fenced.to_string().contains("WRITER_FENCED"),
        "expected WRITER_FENCED, got: {fenced}"
    );
    unregistered.close().await;
    raw.close().await;

    // The binding holds no pool and never owns the transaction boundary.
    let source = include_str!("../src/memory_workflows.rs");
    for forbidden in [
        "SqlitePool",
        "PoolOptions",
        "MindStore::open",
        "MemoryWorkflowBinding",
        "MindcoreServe",
        ".commit()",
        ".rollback()",
        "Transaction::begin",
    ] {
        assert!(
            !source.contains(forbidden),
            "memory_workflows.rs must not contain {forbidden}"
        );
    }

    let binding = env.core.workflow_binding();
    let identity = identity();
    let identity_hash = match vectors::identity_hash(
        &identity.provider_id,
        &identity.model_id,
        &identity.model_version,
        identity.dim,
    ) {
        SpokeResult::Ok(hash) => hash,
        SpokeResult::Reject(reject) => panic!("identity hash: {reject:?}"),
    };
    let fill = RecordFill {
        record: SettledRecord {
            record_id: record_id.clone(),
            revision,
            text: text.to_owned(),
        },
        vector: vec![1.0, 0.0],
    };

    // Without a lent transaction the binding refuses instead of opening its own.
    let error = WorkflowBinding::fill_record_vectors(
        &binding,
        &env.admin,
        LOCAL_SPACE_ID,
        &identity,
        std::slice::from_ref(&fill),
    )
    .await
    .expect_err("a binding with no lent transaction must refuse");
    assert!(
        matches!(error, SpiError::Settlement(_)),
        "expected a settlement refusal, got {error:?}"
    );

    let vector_resource = format!("{record_id}:{identity_hash}");
    let update_resource = record_id.clone();

    // Rollback: the binding's vector write and a guarded settlement fixture
    // write on the caller's transaction disappear together.
    let mut tx = begin_immediate(&env.pool).await;
    binding
        .fill_record_vectors(
            &mut tx,
            &env.admin,
            LOCAL_SPACE_ID,
            &identity,
            std::slice::from_ref(&fill),
        )
        .await
        .expect("fill on caller transaction");
    sqlx::query("UPDATE memory_records SET revision = revision + 1 WHERE record_id = ?")
        .bind(&record_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let inside_vectors: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_embedding_vectors \
         WHERE record_id = ? AND identity_hash = ?",
    )
    .bind(&record_id)
    .bind(&identity_hash)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(inside_vectors, 1, "the vector write is visible on the tx");
    let inside_changes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_changes \
         WHERE (resource_kind = 'memory_embedding_vectors' AND resource_id = ?) \
            OR (resource_kind = 'memory_records' AND resource_id = ? AND change_kind = 'update')",
    )
    .bind(&vector_resource)
    .bind(&update_resource)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(inside_changes, 2, "both guarded effects share the tx");
    tx.rollback().await.unwrap();

    let after_rollback: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_embedding_vectors WHERE record_id = ?")
            .bind(&record_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(after_rollback, 0, "rollback removes the binding's write");
    let rolled_back_changes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_changes \
         WHERE (resource_kind = 'memory_embedding_vectors' AND resource_id = ?) \
            OR (resource_kind = 'memory_records' AND resource_id = ? AND change_kind = 'update')",
    )
    .bind(&vector_resource)
    .bind(&update_resource)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(rolled_back_changes, 0, "rollback removes the outbox events");
    let unchanged: i64 =
        sqlx::query_scalar("SELECT revision FROM memory_records WHERE record_id = ?")
            .bind(&record_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(
        u64::try_from(unchanged).unwrap(),
        revision,
        "rollback restores the record revision"
    );

    // Commit: the same writes advance together.
    let mut tx = begin_immediate(&env.pool).await;
    binding
        .fill_record_vectors(
            &mut tx,
            &env.admin,
            LOCAL_SPACE_ID,
            &identity,
            std::slice::from_ref(&fill),
        )
        .await
        .expect("fill on caller transaction");
    sqlx::query("UPDATE memory_records SET revision = revision + 1 WHERE record_id = ?")
        .bind(&record_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let stored: (i64, i64) = sqlx::query_as(
        "SELECT record_revision, dim FROM memory_embedding_vectors \
         WHERE record_id = ? AND identity_hash = ?",
    )
    .bind(&record_id)
    .bind(&identity_hash)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(stored, (i64::try_from(revision).unwrap(), 2));
    let bumped: i64 = sqlx::query_scalar("SELECT revision FROM memory_records WHERE record_id = ?")
        .bind(&record_id)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(bumped, i64::try_from(revision + 1).unwrap());
    let committed_changes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_changes \
         WHERE (resource_kind = 'memory_embedding_vectors' AND resource_id = ?) \
            OR (resource_kind = 'memory_records' AND resource_id = ? AND change_kind = 'update')",
    )
    .bind(&vector_resource)
    .bind(&update_resource)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(committed_changes, 2, "commit persists both outbox events");

    // Deliberate leg: citation revalidation, carrier revision/head and the
    // cognition append share one caller transaction and advance or roll back
    // together.
    let carrier_id = seed_carrier(&env).await;
    let holder = cognition_holder(&carrier_id);
    let (cited_id, cited_revision) =
        create_record(&env, "k-guarded-citation", "The bell tower rings at noon.").await;
    let cited = [CitedRecord {
        record_id: cited_id.clone(),
        revision: cited_revision,
    }];
    let cognition = cognition_record(&carrier_id, "rec_guarded", 1);

    // Rollback: all three effects disappear together.
    let tx = begin_immediate(&env.pool).await;
    binding.lend_transaction(tx).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let appended = WorkflowBinding::commit_cognition(
        &binding,
        &env.admin,
        LOCAL_SPACE_ID,
        Some(SUBJECT),
        &holder,
        1,
        cognition.clone(),
        &cited,
        deadline,
    )
    .await
    .expect("cognition append on caller transaction");
    let mut tx = binding
        .take_transaction()
        .await
        .expect("caller transaction returned");
    assert_eq!(appended, 2);
    // Citation effect: the cited memory record advances in the same transaction.
    sqlx::query("UPDATE memory_records SET revision = revision + 1 WHERE record_id = ?")
        .bind(&cited_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let inside_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cognition_records WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&carrier_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(inside_rows, 1);
    let inside_head: i64 = sqlx::query_scalar(
        "SELECT head_seq FROM cognition_carrier_heads WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&carrier_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(inside_head, 1);
    let inside_carrier: i64 =
        sqlx::query_scalar("SELECT revision FROM kb_key_blocks WHERE key_block_id = ?")
            .bind(&carrier_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(inside_carrier, 2);
    let inside_changes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_changes \
         WHERE resource_kind IN ('cognition_records', 'cognition_carrier_heads') \
            OR (resource_kind = 'kb_key_blocks' AND resource_id = ? AND change_kind = 'update') \
            OR (resource_kind = 'memory_records' AND resource_id = ? AND change_kind = 'update')",
    )
    .bind(&carrier_id)
    .bind(&cited_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        inside_changes, 4,
        "the deliberate effects and citation share the tx"
    );
    tx.rollback().await.unwrap();

    let after_rollback_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cognition_records WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&carrier_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        after_rollback_rows, 0,
        "rollback removes the cognition append"
    );
    let after_rollback_head: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cognition_carrier_heads WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&carrier_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(after_rollback_head, 0, "rollback removes the carrier head");
    let after_rollback_carrier: i64 =
        sqlx::query_scalar("SELECT revision FROM kb_key_blocks WHERE key_block_id = ?")
            .bind(&carrier_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(
        after_rollback_carrier, 1,
        "rollback restores the carrier revision"
    );
    let after_rollback_cited: i64 =
        sqlx::query_scalar("SELECT revision FROM memory_records WHERE record_id = ?")
            .bind(&cited_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(
        u64::try_from(after_rollback_cited).unwrap(),
        cited_revision,
        "rollback restores the citation revision"
    );
    let rolled_back_changes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_changes \
         WHERE resource_kind IN ('cognition_records', 'cognition_carrier_heads') \
            OR (resource_kind = 'kb_key_blocks' AND resource_id = ? AND change_kind = 'update') \
            OR (resource_kind = 'memory_records' AND resource_id = ? AND change_kind = 'update')",
    )
    .bind(&carrier_id)
    .bind(&cited_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        rolled_back_changes, 0,
        "rollback removes the deliberate outbox events"
    );

    // Commit: the same writes advance together.
    let tx = begin_immediate(&env.pool).await;
    binding.lend_transaction(tx).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let appended = WorkflowBinding::commit_cognition(
        &binding,
        &env.admin,
        LOCAL_SPACE_ID,
        Some(SUBJECT),
        &holder,
        1,
        cognition,
        &cited,
        deadline,
    )
    .await
    .expect("cognition append on caller transaction");
    let mut tx = binding
        .take_transaction()
        .await
        .expect("caller transaction returned");
    assert_eq!(appended, 2);
    sqlx::query("UPDATE memory_records SET revision = revision + 1 WHERE record_id = ?")
        .bind(&cited_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let committed_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cognition_records WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&carrier_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(committed_rows, 1);
    let committed_head: i64 = sqlx::query_scalar(
        "SELECT head_seq FROM cognition_carrier_heads WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&carrier_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(committed_head, 1);
    let committed_carrier: i64 =
        sqlx::query_scalar("SELECT revision FROM kb_key_blocks WHERE key_block_id = ?")
            .bind(&carrier_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(committed_carrier, 2);
    let committed_cited: i64 =
        sqlx::query_scalar("SELECT revision FROM memory_records WHERE record_id = ?")
            .bind(&cited_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(u64::try_from(committed_cited).unwrap(), cited_revision + 1);
    let committed_changes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_changes \
         WHERE resource_kind IN ('cognition_records', 'cognition_carrier_heads') \
            OR (resource_kind = 'kb_key_blocks' AND resource_id = ? AND change_kind = 'update') \
            OR (resource_kind = 'memory_records' AND resource_id = ? AND change_kind = 'update')",
    )
    .bind(&carrier_id)
    .bind(&cited_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        committed_changes, 4,
        "commit persists the deliberate effects and citation"
    );
}

#[tokio::test]
async fn recall_context_revalidates_exact_vectors() {
    let env = setup().await;
    let north = "The north gate opens at dawn.";
    let south = "The south market closes at dusk.";
    let ledger = "Mira carries the ledger through the gate.";
    let (north_id, north_rev) = create_record(&env, "k-north", north).await;
    let (_south_id, _) = create_record(&env, "k-south", south).await;
    let (_ledger_id, _) = create_record(&env, "k-ledger", ledger).await;

    let binding = env.core.workflow_binding();
    let engine = SpiMindWorkflows::new(binding.clone());
    let embedder = FixedEmbedder::new();
    let identity = identity();
    let identity_hash = match vectors::identity_hash(
        &identity.provider_id,
        &identity.model_id,
        &identity.model_version,
        identity.dim,
    ) {
        SpokeResult::Ok(hash) => hash,
        SpokeResult::Reject(reject) => panic!("identity hash: {reject:?}"),
    };

    // Cold: every record vector misses and is computed by the provider.
    let cold = run_recall(&env, &binding, &engine, &embedder).await;
    let cold_batches = embedder.take_batches();
    for text in [north, south, ledger] {
        assert!(
            cold_batches
                .iter()
                .flatten()
                .any(|embedded| embedded == text),
            "cold recall must compute the missing vector for {text}: {cold_batches:?}"
        );
    }
    let stored: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_embedding_vectors WHERE identity_hash = ?")
            .bind(&identity_hash)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(
        stored, 3,
        "settle_recall persisted every computed record vector"
    );
    assert_eq!(live_ids(&cold).len(), 3);

    // Warm: cached query and record vectors are reused; nothing is embedded.
    let warm = run_recall(&env, &binding, &engine, &embedder).await;
    assert!(
        embedder.take_batches().is_empty(),
        "warm recall must reuse the cached query and record vectors"
    );
    assert_eq!(
        serde_json::to_vec(&cold.records).unwrap(),
        serde_json::to_vec(&warm.records).unwrap(),
        "warm cached vectors must rank bit-identically to freshly computed vectors"
    );

    // Fresh: drop the cache partition and recompute every record vector.
    sqlx::query("DELETE FROM memory_embedding_vectors WHERE identity_hash = ?")
        .bind(&identity_hash)
        .execute(&env.pool)
        .await
        .unwrap();
    let fresh = run_recall(&env, &binding, &engine, &embedder).await;
    let fresh_batches = embedder.take_batches();
    assert!(
        fresh_batches
            .iter()
            .flatten()
            .any(|embedded| embedded == north),
        "a cleared cache must recompute record vectors: {fresh_batches:?}"
    );
    assert_eq!(
        serde_json::to_vec(&cold.records).unwrap(),
        serde_json::to_vec(&fresh.records).unwrap(),
        "freshly computed vectors must rank bit-identically to the warm cache"
    );

    // Stale revision: bump the north record so its cached row no longer matches.
    sqlx::query("UPDATE memory_records SET revision = revision + 1 WHERE record_id = ?")
        .bind(&north_id)
        .execute(&env.pool)
        .await
        .unwrap();
    let stale_revision = north_rev + 1;
    let cached_revision: i64 = sqlx::query_scalar(
        "SELECT record_revision FROM memory_embedding_vectors \
         WHERE record_id = ? AND identity_hash = ?",
    )
    .bind(&north_id)
    .bind(&identity_hash)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        u64::try_from(cached_revision).unwrap(),
        north_rev,
        "the cached row still carries the stale revision"
    );

    let request = recall_request();
    let mut tx = begin_immediate(&env.pool).await;
    let snapshot = binding
        .recall_snapshot(&mut tx, &env.admin, &request, &KnowledgeReadPlan::default())
        .await
        .expect("recall snapshot");
    let expected = page_fact(&snapshot.records);
    let rows = binding
        .recall_vectors(&mut tx, &env.admin, &request, &identity, &expected)
        .await
        .expect("vector snapshot");
    tx.rollback().await.unwrap();
    let north_row = rows
        .iter()
        .find(|row| match &row.record {
            RetainedRecord::LiveRecord(live) => live.record_id.as_str() == north_id,
            RetainedRecord::TombstonedRecord(_) => false,
        })
        .expect("north record on the page");
    assert!(
        north_row.vector.is_none(),
        "a stale record revision must not hit the cache"
    );

    // The next recall recomputes the stale record and rewrites the cache row.
    let after = run_recall(&env, &binding, &engine, &embedder).await;
    let recomputed = embedder.take_batches();
    assert!(
        recomputed
            .iter()
            .flatten()
            .any(|embedded| embedded == north),
        "the stale revision forces a fresh embedding: {recomputed:?}"
    );
    let rewritten: i64 = sqlx::query_scalar(
        "SELECT record_revision FROM memory_embedding_vectors \
         WHERE record_id = ? AND identity_hash = ?",
    )
    .bind(&north_id)
    .bind(&identity_hash)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        u64::try_from(rewritten).unwrap(),
        stale_revision,
        "settle_recall rewrites the cache row at the new revision"
    );
    assert_eq!(live_ids(&cold), live_ids(&after));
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

struct RecordingPublisher {
    inner: StagedFilePublisher,
    calls: StdMutex<Vec<(String, Vec<Value>)>>,
    fail: bool,
}

impl RecordingPublisher {
    const fn new(root: PathBuf, fail: bool) -> Self {
        Self {
            inner: StagedFilePublisher::new(root),
            calls: StdMutex::new(Vec::new()),
            fail,
        }
    }

    fn take_calls(&self) -> Vec<(String, Vec<Value>)> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

#[async_trait]
impl EffectPublisher for RecordingPublisher {
    async fn publish(&self, receipt_id: &str, effects: &[Value]) -> Result<(), MemoryError> {
        self.calls
            .lock()
            .unwrap()
            .push((receipt_id.to_owned(), effects.to_vec()));
        if self.fail {
            return Err(MemoryError::Journal(
                "injected publication failure".to_owned(),
            ));
        }
        self.inner.publish(receipt_id, effects).await
    }

    async fn recover(&self, receipt_id: &str, effects: &[Value]) -> Result<(), MemoryError> {
        self.calls
            .lock()
            .unwrap()
            .push((receipt_id.to_owned(), effects.to_vec()));
        if self.fail {
            return Err(MemoryError::Journal("injected recovery failure".to_owned()));
        }
        self.inner.recover(receipt_id, effects).await
    }
}

fn capture_request(key: &str, text: &str) -> MemoryCaptureRequest {
    dto(json!({
        "space_id": LOCAL_SPACE_ID,
        "subject_id": SUBJECT,
        "content": { "text": text },
        "capture_scope": { "visibility": "shared" },
        "idempotency_key": key,
        "extensions": {
            "mindcore": {
                "provenance_kind": "manual_note",
                "author_id": CREATOR,
                "note": "workflow test",
            }
        },
    }))
}

async fn run_absorb(
    env: &Env,
    binding: &nexus_core::NexusWorkflowBinding,
    engine: &SpiMindWorkflows,
    reasoner: Option<&dyn Reasoner>,
    policy: Option<&dyn PolicyHook>,
    request: &MemoryCaptureRequest,
) -> (Vec<AbsorbCandidateOutcome>, Transaction<'static, Sqlite>) {
    let services = HostServices::single_threaded();
    let capabilities = MindCapabilities {
        embedder: None,
        reasoner,
        router: None,
        policy_hook: policy,
        services: &services,
    };
    let tx = begin_immediate(&env.pool).await;
    binding.lend_transaction(tx).await;
    let result = engine
        .absorb(&env.admin, request, None, &capabilities)
        .await;
    let tx = binding
        .take_transaction()
        .await
        .expect("caller transaction returned");
    match result {
        Ok(outcomes) => (outcomes, tx),
        Err(error) => {
            let _ = tx.rollback().await;
            panic!("absorb failed: {error:?}");
        }
    }
}

#[tokio::test]
async fn deliberate_appends_and_rehydrates_cognition() {
    let env = setup().await;
    let binding = env.core.workflow_binding();
    let carrier_id = seed_carrier(&env).await;
    let holder = cognition_holder(&carrier_id);
    let (memory_id, _) = create_record(&env, "k-deliberate", "The north gate opens at dawn.").await;

    // Snapshot reads the carrier revision, the empty cognition view and the
    // subject's authorized memory page.
    let tx = begin_immediate(&env.pool).await;
    binding.lend_transaction(tx).await;
    let snapshot = WorkflowBinding::deliberate_snapshot(
        &binding,
        &env.admin,
        LOCAL_SPACE_ID,
        Some(SUBJECT),
        &holder,
        10,
    )
    .await
    .expect("deliberate snapshot");
    let tx = binding
        .take_transaction()
        .await
        .expect("caller transaction returned");
    tx.rollback().await.unwrap();
    assert_eq!(snapshot.carrier_revision, 1);
    assert!(snapshot.cognition.is_empty());
    assert!(snapshot.records.iter().any(|record| match record {
        RetainedRecord::LiveRecord(live) => live.record_id.as_str() == memory_id,
        RetainedRecord::TombstonedRecord(_) => false,
    }));

    // First append: history row at seq 1, head 1, carrier revision 2.
    let record_one = cognition_record(&carrier_id, "rec_1", 1);
    let (first, tx) = run_commit(&env, &binding, &holder, 1, record_one, &[]).await;
    let first_revision = first.expect("first append");
    tx.commit().await.expect("first append commit");
    assert_eq!(first_revision, 2);

    // Second append: history row at seq 2, head 2, carrier revision 3.
    let record_two = cognition_record(&carrier_id, "rec_2", 1);
    let (second, tx) = run_commit(&env, &binding, &holder, 2, record_two, &[]).await;
    let second_revision = second.expect("second append");
    tx.commit().await.expect("second append commit");
    assert_eq!(second_revision, 3);

    let rows: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT append_seq, record_id, append_prior_shape FROM cognition_records \
         WHERE collection = ? AND entry_id = ? ORDER BY append_seq ASC",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&carrier_id)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (1, "rec_1".to_owned(), Some(0)),
            (2, "rec_2".to_owned(), Some(0)),
        ],
        "both cognition rows are retained in append order"
    );
    let head: i64 = sqlx::query_scalar(
        "SELECT head_seq FROM cognition_carrier_heads WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&carrier_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(head, 2);

    // Stale carrier CAS: retryable REVISION_CONFLICT and no writes even when
    // the caller's transaction commits.
    let stale_record = cognition_record(&carrier_id, "rec_stale", 1);
    let (stale, tx) = run_commit(&env, &binding, &holder, 1, stale_record, &[]).await;
    let error = stale.expect_err("stale carrier revision must conflict");
    let SpiError::Settlement(reject) = &error else {
        panic!("expected a settlement refusal, got {error:?}");
    };
    assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("retry_class"))
            .and_then(Value::as_str),
        Some("retryable")
    );
    tx.commit().await.expect("stale attempt commits no writes");

    let after_stale: Vec<(i64, String)> = sqlx::query_as(
        "SELECT append_seq, record_id FROM cognition_records \
         WHERE collection = ? AND entry_id = ? ORDER BY append_seq ASC",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&carrier_id)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        after_stale,
        vec![(1, "rec_1".to_owned()), (2, "rec_2".to_owned())],
        "a stale carrier CAS leaves cognition_records unchanged"
    );
    let head_after: i64 = sqlx::query_scalar(
        "SELECT head_seq FROM cognition_carrier_heads WHERE collection = ? AND entry_id = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind(&carrier_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        head_after, 2,
        "a stale carrier CAS leaves the head unchanged"
    );
    let carrier_revision: i64 =
        sqlx::query_scalar("SELECT revision FROM kb_key_blocks WHERE key_block_id = ?")
            .bind(&carrier_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(
        carrier_revision, 3,
        "a stale carrier CAS leaves the carrier revision unchanged"
    );

    // Rehydrating through the conversion seam preserves record order.
    let mut tx = begin_immediate(&env.pool).await;
    let stored = get_knowledge_entry_in_tx(&mut tx, &carrier_id)
        .await
        .expect("stored carrier");
    let spoke = knowledge_record_to_spoke(&stored);
    let rehydrated: Vec<String> = carrier_records(&spoke)
        .iter()
        .filter_map(|record| {
            record
                .get("record_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    tx.rollback().await.unwrap();
    assert_eq!(rehydrated, vec!["rec_1".to_owned(), "rec_2".to_owned()]);
    assert_eq!(stored.revision, Some(3));

    // Deliberate snapshot serves the rehydrated cognition in carrier order.
    let tx = begin_immediate(&env.pool).await;
    binding.lend_transaction(tx).await;
    let snapshot = WorkflowBinding::deliberate_snapshot(
        &binding,
        &env.admin,
        LOCAL_SPACE_ID,
        None,
        &holder,
        10,
    )
    .await
    .expect("subjectless snapshot");
    let tx = binding
        .take_transaction()
        .await
        .expect("caller transaction returned");
    tx.rollback().await.unwrap();
    assert!(snapshot.records.is_empty());
    assert_eq!(snapshot.carrier_revision, 3);
    let snapshot_ids: Vec<String> = snapshot
        .cognition
        .iter()
        .filter_map(|record| {
            record
                .get("record_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(snapshot_ids, vec!["rec_1".to_owned(), "rec_2".to_owned()]);
}

#[tokio::test]
async fn absorb_replays_and_recovers_journal() {
    let env = setup().await;
    let binding = env.core.workflow_binding();
    let engine = SpiMindWorkflows::new(binding.clone());
    let reasoner = PromoteReasoner;

    // A capture whose absorb run holds the candidate pending records the
    // durable decision marker and commits its receipt with the caller tx.
    let pending_request = capture_request("k-absorb-pending", "The bell tower rings at noon.");
    let (outcomes, tx) = run_absorb(
        &env,
        &binding,
        &engine,
        Some(&reasoner),
        None,
        &pending_request,
    )
    .await;
    tx.commit().await.expect("caller commit");
    let candidate_id = match &outcomes[..] {
        [AbsorbCandidateOutcome::Pending { candidate_id }] => candidate_id.clone(),
        other => panic!("expected one pending outcome, got {other:?}"),
    };
    let marker: (String, String) = sqlx::query_as(
        "SELECT pending_candidate_ids_json, subject_id FROM memory_absorb_decisions \
         WHERE space_id = ? AND idempotency_key = ?",
    )
    .bind(LOCAL_SPACE_ID)
    .bind("k-absorb-pending")
    .fetch_one(&env.pool)
    .await
    .expect("absorb decision marker");
    assert_eq!(marker.1, SUBJECT);
    let pending_ids: Vec<String> = serde_json::from_str(&marker.0).expect("pending ids");
    assert_eq!(pending_ids, vec![candidate_id.clone()]);

    // Replay reads the marker: capture reports the recorded Pending decision,
    // and the engine reports the same Pending outcome without a new marker.
    let body = serde_json::to_value(&pending_request).expect("rendered capture");
    let tx = begin_immediate(&env.pool).await;
    binding.lend_transaction(tx).await;
    let captured = WorkflowBinding::capture(&binding, &env.admin, &pending_request, &body)
        .await
        .expect("capture replay");
    let tx = binding
        .take_transaction()
        .await
        .expect("caller transaction returned");
    tx.rollback().await.unwrap();
    assert!(captured.replayed, "same idempotency key replays");
    assert_eq!(captured.candidates.len(), 1);
    assert_eq!(captured.candidates[0].candidate_id, candidate_id);
    assert_eq!(
        captured.candidates[0].lifecycle,
        CandidateLifecycle::PendingDecision
    );

    let (replayed, tx) = run_absorb(
        &env,
        &binding,
        &engine,
        Some(&reasoner),
        None,
        &pending_request,
    )
    .await;
    tx.commit().await.expect("caller commit");
    assert_eq!(
        replayed,
        vec![AbsorbCandidateOutcome::Pending {
            candidate_id: candidate_id.clone(),
        }]
    );
    let marker_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_absorb_decisions WHERE space_id = ?")
            .bind(LOCAL_SPACE_ID)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(marker_count, 1, "a replay never writes a second marker");

    // Auto-settled absorb stages its journal intent in the caller tx; the
    // caller commits tx1, then publication and settlement run outside it.
    let settle_request = capture_request("k-absorb-settle", "The north bell rings at midnight.");
    let policy = AutoSettlePolicy;
    let (settled, tx) = run_absorb(
        &env,
        &binding,
        &engine,
        Some(&reasoner),
        Some(&policy),
        &settle_request,
    )
    .await;
    tx.commit().await.expect("caller commit");
    let record_id = match &settled[..] {
        [AbsorbCandidateOutcome::Settled { record_ids, .. }] => record_ids[0].clone(),
        other => panic!("expected one settled outcome, got {other:?}"),
    };
    let staged = binding.take_staged_intents();
    assert_eq!(staged.len(), 1, "review stages one journal intent");
    let intent = staged[0].clone();
    assert_eq!(intent.space_id, LOCAL_SPACE_ID);
    assert!(!intent.targets.is_empty(), "staged targets are exposed");

    let pending_state: String =
        sqlx::query_scalar("SELECT state FROM memory_journal WHERE receipt_id = ?")
            .bind(&intent.receipt_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(pending_state, "pending");
    let pending_receipt: String =
        sqlx::query_scalar("SELECT status FROM memory_receipts WHERE receipt_id = ?")
            .bind(&intent.receipt_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(pending_receipt, "pending");

    // An injected publisher fails on publication; the intent stays pending.
    let root = env.tmp.path().join("memory-store");
    let failing = RecordingPublisher::new(root.clone(), true);
    let error = binding
        .publish_staged(&failing, &intent)
        .await
        .expect_err("injected publication failure");
    assert!(matches!(error, SpiError::Settlement(_)));
    assert_eq!(
        failing.take_calls(),
        vec![(intent.receipt_id.clone(), intent.targets.clone())],
        "the publisher receives exactly the staged targets"
    );
    let still_pending: String =
        sqlx::query_scalar("SELECT state FROM memory_journal WHERE receipt_id = ?")
            .bind(&intent.receipt_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(still_pending, "pending");

    // Recovery on a caller settlement transaction publishes the same targets
    // and settles the intent and its receipt together.
    let recording = RecordingPublisher::new(root, false);
    let mut tx = begin_immediate(&env.pool).await;
    let recovered = binding
        .recover_journal(&mut tx, LOCAL_SPACE_ID, &recording)
        .await
        .expect("journal recovery");
    tx.commit().await.expect("settlement commit");
    assert_eq!(recovered, 1);
    assert_eq!(
        recording.take_calls(),
        vec![(intent.receipt_id.clone(), intent.targets.clone())],
        "recovery publishes exactly the staged targets"
    );
    let applied: String =
        sqlx::query_scalar("SELECT state FROM memory_journal WHERE receipt_id = ?")
            .bind(&intent.receipt_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(applied, "applied");
    let committed: String =
        sqlx::query_scalar("SELECT status FROM memory_receipts WHERE receipt_id = ?")
            .bind(&intent.receipt_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(committed, "committed");

    // The settled record is readable through the binding.
    let tx = begin_immediate(&env.pool).await;
    binding.lend_transaction(tx).await;
    let record = WorkflowBinding::settled_record(&binding, &env.admin, LOCAL_SPACE_ID, &record_id)
        .await
        .expect("settled record read");
    let tx = binding
        .take_transaction()
        .await
        .expect("caller transaction returned");
    tx.rollback().await.unwrap();
    let record = record.expect("live record after settlement");
    assert_eq!(record.record_id, record_id);
    assert_eq!(record.text, "The north bell rings at midnight.");
}
