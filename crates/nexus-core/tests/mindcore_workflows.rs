//! `CP1` acceptance tests for the Nexus `MindCore` workflow binding: the guarded
//! caller-transaction contract and the exact-vector recall cache.
#![allow(clippy::too_many_lines)] // one end-to-end scenario per test

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use nexus_core::CoreService;
use nexus_creator_memory::mindcore::LOCAL_SPACE_ID;
use nexus_creator_memory::workflows::{
    page_fact, vectors, ContextPack, Embedder, EmbeddingIdentity, HostServices, KnowledgeReadPlan,
    MemoryRecallRequest, MindCapabilities, Principal, RecordFill, RetainedRecord, SettledRecord,
    SpiError, SpiMindWorkflows, WorkflowBinding,
};
use serde_json::{json, Value};
use spoke_operations::spoke_schemas::{MemoryRecordsCreateRequest, MemorySubjectsEnsureRequest};
use spoke_operations::{MemoryPort, SpokeResult};
use sqlx::{Sqlite, SqlitePool, Transaction};
use tempfile::TempDir;

mod common;

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SUBJECT: &str = "sbj_mindcore_workflows";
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
    _tmp: TempDir,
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
        _tmp: tmp,
        db_path,
        core,
        pool,
        port,
        admin,
    }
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
