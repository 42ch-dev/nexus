//! Nexus-owned `WorkflowBinding` over `MindCore` 0.5.0 settlement workflows.
//!
//! The binding holds no connection pool and never opens, finishes or aborts a
//! transaction. The caller opens its own write transaction on the guarded
//! workspace pool, lends that transaction for the workflow call, and keeps its
//! completion boundary. Every recall leg runs on the lent transaction through
//! the inherent methods; the `WorkflowBinding` implementation reads the lent
//! transaction from the binding's slot so the workflow engine drives the same
//! legs.

use std::sync::Arc;

use async_trait::async_trait;
use nexus_creator_memory::workflows::{
    page_fact, vectors, AbsorbSnapshot, CaptureOutcome, CitedRecord, EmbeddingIdentity,
    KnowledgePack, KnowledgePin, KnowledgeReadPlan, MemoryAdapter, MemoryCandidatesDismissRequest,
    MemoryCandidatesReviewRequest, MemoryCaptureRequest, MemoryRecallRequest,
    MemoryRecordsUpdateRequest, MemoryStage, PageFact, PageVector, PageVectors, Principal,
    RecallSnapshot, RecordFill, RetainedRecord, SettledRecord, SettledRevision, SnapshotFact,
    SpiError, WorkflowBinding,
};
use serde_json::{Map, Value};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use sqlx::{Sqlite, Transaction};
use tokio::sync::Mutex;

/// The Nexus binding for `MindCore`'s settlement workflows.
///
/// A cloneable handle over one shared transaction slot: the caller keeps a
/// handle to lend and reclaim its transaction while `SpiMindWorkflows` owns a
/// clone of the same binding.
#[derive(Clone)]
pub struct NexusWorkflowBinding {
    inner: Arc<BindingInner>,
}

struct BindingInner {
    adapter: MemoryAdapter,
    /// The caller's transaction while one workflow call is lent; `None` outside.
    lent: Mutex<Option<Transaction<'static, Sqlite>>>,
}

impl NexusWorkflowBinding {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(BindingInner {
                adapter: MemoryAdapter::new(true),
                lent: Mutex::new(None),
            }),
        }
    }

    /// Lend the caller's transaction to the binding for one workflow call.
    ///
    /// The caller keeps ownership: reclaim it with [`Self::take_transaction`]
    /// and finish it on the caller's own boundary.
    pub async fn lend_transaction(&self, tx: Transaction<'static, Sqlite>) {
        *self.inner.lent.lock().await = Some(tx);
    }

    /// Reclaim the transaction lent for the last workflow call.
    pub async fn take_transaction(&self) -> Option<Transaction<'static, Sqlite>> {
        self.inner.lent.lock().await.take()
    }

    /// The authorized recall page of `request`, read through `memory.recall`
    /// on the caller's transaction: ACL, withholding and the page budget are
    /// the adapter's own checks.
    async fn authorized_page(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        request: &MemoryRecallRequest,
    ) -> Result<Vec<RetainedRecord>, SpiError> {
        let raw = serde_json::to_value(request)
            .map_err(|error| internal(format!("recall request could not be rendered: {error}")))?;
        let stage = match self.inner.adapter.recall(tx, principal, raw).await {
            SpokeResult::Ok(stage) => stage,
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        };
        match stage {
            MemoryStage::Ready(body) => decode_records(body),
            other => Err(internal(format!(
                "memory.recall returned an unserveable stage: {other:?}"
            ))),
        }
    }

    /// Read the authorized recall snapshot on the caller's transaction.
    ///
    /// Nexus keeps no `MindCore` knowledge collection registry, so the Knowledge
    /// slot is always the empty pin; a supplied cursor is refused.
    ///
    /// # Errors
    /// Propagates the adapter's admission/withholding refusal, or refuses a
    /// knowledge cursor this binding has no collection to continue.
    pub async fn recall_snapshot(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        request: &MemoryRecallRequest,
        plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        let records = self.authorized_page(tx, principal, request).await?;
        let knowledge = pin_knowledge(plan)?;
        Ok(RecallSnapshot { records, knowledge })
    }

    /// Read the authorized page again and, for every live record still served
    /// at that revision, the vector stored under `identity`.
    ///
    /// # Errors
    /// Propagates the adapter's refusal, refuses a moved page with
    /// `REVISION_CONFLICT`, or surfaces a vector lookup refusal.
    pub async fn recall_vectors(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        request: &MemoryRecallRequest,
        identity: &EmbeddingIdentity,
        expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        let identity_hash = vector_identity(identity)?;
        let records = self.authorized_page(tx, principal, request).await?;
        if page_fact(&records) != expected {
            return Err(revision_conflict(
                "the authorized page moved while the query was embedded; retry the recall",
            ));
        }
        let page: Vec<(&str, u64)> = records
            .iter()
            .filter_map(|record| match record {
                RetainedRecord::LiveRecord(live) => {
                    Some((live.record_id.as_str(), live.revision.get()))
                }
                RetainedRecord::TombstonedRecord(_) => None,
            })
            .collect();
        let mut stored = match vectors::read_record_vectors(
            &mut **tx,
            &identity_hash,
            &page,
            identity.dim,
        )
        .await
        {
            SpokeResult::Ok(vectors) => vectors.into_iter(),
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        };
        let mut rows = Vec::with_capacity(records.len());
        for record in records {
            let vector = match &record {
                RetainedRecord::LiveRecord(_) => match stored.next() {
                    Some(vector) => vector,
                    None => {
                        return Err(internal(
                            "the vector lookup returned fewer rows than the live page".to_owned(),
                        ))
                    }
                },
                RetainedRecord::TombstonedRecord(_) => None,
            };
            rows.push(PageVector { record, vector });
        }
        Ok(rows)
    }

    /// Reauthorize the released recall and store its remaining vectors on the
    /// caller's transaction.
    ///
    /// # Errors
    /// Propagates the adapter's refusal and refuses a moved page or knowledge
    /// pin with `REVISION_CONFLICT` before writing anything.
    #[allow(clippy::too_many_arguments)]
    pub async fn settle_recall(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        request: &MemoryRecallRequest,
        identity: Option<&EmbeddingIdentity>,
        expected: &SnapshotFact,
        fills: &[RecordFill],
        _plan: &KnowledgeReadPlan,
        _knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        let records = self.authorized_page(tx, principal, request).await?;
        if page_fact(&records) != expected.0 {
            return Err(revision_conflict(
                "the authorized page moved while provider work ran; retry the recall",
            ));
        }
        let knowledge = release_knowledge(expected)?;
        let identity_hash = identity
            .filter(|_| !fills.is_empty())
            .and_then(|identity| vector_identity(identity).ok());
        if let Some(identity_hash) = identity_hash.as_deref() {
            for fill in fills {
                let live = records.iter().any(|record| match record {
                    RetainedRecord::LiveRecord(live) => {
                        live.record_id.as_str() == fill.record.record_id
                            && live.revision.get() == fill.record.revision
                    }
                    RetainedRecord::TombstonedRecord(_) => false,
                });
                if !live {
                    continue;
                }
                // Cache-only: a vector write failure is a miss, never a refused release.
                let _ = vectors::upsert_record_vector(
                    &mut **tx,
                    &fill.record.record_id,
                    identity_hash,
                    fill.record.revision,
                    &fill.vector,
                )
                .await;
            }
        }
        Ok(knowledge)
    }

    /// Store every warmed vector for `space_id` under `identity` on the
    /// caller's transaction, rechecking each record's live revision.
    ///
    /// # Errors
    /// Propagates the record read refusal and any vector write refusal.
    pub async fn fill_record_vectors(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        identity: &EmbeddingIdentity,
        fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        if fills.is_empty() {
            return Ok(());
        }
        let identity_hash = vector_identity(identity)?;
        for fill in fills {
            let body = ready(
                self.inner
                    .adapter
                    .get_record(
                        tx,
                        principal,
                        serde_json::json!({
                            "space_id": space_id,
                            "record_id": fill.record.record_id,
                        }),
                    )
                    .await,
                "memory.records.get",
            )?;
            let current = match decode_record(&body)? {
                RetainedRecord::LiveRecord(live) => live.revision.get(),
                RetainedRecord::TombstonedRecord(_) => continue,
            };
            if current != fill.record.revision {
                continue;
            }
            match vectors::upsert_record_vector(
                &mut **tx,
                &fill.record.record_id,
                &identity_hash,
                fill.record.revision,
                &fill.vector,
            )
            .await
            {
                SpokeResult::Ok(()) => {}
                SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
            }
        }
        Ok(())
    }
}

#[async_trait]
#[allow(clippy::significant_drop_tightening)]
impl WorkflowBinding for NexusWorkflowBinding {
    async fn recall_snapshot(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::recall_snapshot(self, tx, principal, request, plan).await
    }

    async fn recall_vectors(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        identity: &EmbeddingIdentity,
        expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::recall_vectors(self, tx, principal, request, identity, expected).await
    }

    async fn capture(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        Err(unavailable("absorb capture"))
    }

    async fn record_absorb_pending(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
        _pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        Err(unavailable("absorb pending marker"))
    }

    async fn absorb_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _candidate_id: &str,
        _max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        Err(unavailable("absorb snapshot"))
    }

    async fn review_candidate(
        &self,
        _principal: &Principal,
        _request: &MemoryCandidatesReviewRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        Err(unavailable("absorb review"))
    }

    async fn update_candidate(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _update: &MemoryRecordsUpdateRequest,
        _dismiss: &MemoryCandidatesDismissRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        Err(unavailable("absorb update"))
    }

    async fn recorded_update(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        Err(unavailable("absorb recorded update"))
    }

    async fn settled_record(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        Err(unavailable("settled record read"))
    }

    async fn settle_recall(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        identity: Option<&EmbeddingIdentity>,
        expected: &SnapshotFact,
        fills: &[RecordFill],
        plan: &KnowledgeReadPlan,
        knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::settle_recall(
            self,
            tx,
            principal,
            request,
            identity,
            expected,
            fills,
            plan,
            knowledge_budget,
        )
        .await
    }

    async fn fill_record_vectors(
        &self,
        principal: &Principal,
        space_id: &str,
        identity: &EmbeddingIdentity,
        fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::fill_record_vectors(self, tx, principal, space_id, identity, fills).await
    }
}

/// The Knowledge pin for a binding with no `MindCore` knowledge collection: the
/// empty pin, unless a cursor asks to continue an admitted read that does not exist.
fn pin_knowledge(plan: &KnowledgeReadPlan) -> Result<KnowledgePin, SpiError> {
    if plan.cursor.is_some() {
        return Err(not_authorized(
            "a knowledge cursor needs an admitted knowledge read".to_owned(),
        ));
    }
    Ok(KnowledgePin::default())
}

/// The Knowledge pack for a binding with no `MindCore` knowledge collection: an
/// expected digest means the admission moved since the pin was read.
fn release_knowledge(expected: &SnapshotFact) -> Result<KnowledgePack, SpiError> {
    if expected.1.snapshot_digest.is_some() {
        return Err(revision_conflict(
            "the knowledge admission moved while provider work ran; retry the recall",
        ));
    }
    Ok(KnowledgePack::default())
}

fn decode_records(body: Value) -> Result<Vec<RetainedRecord>, SpiError> {
    let Value::Object(mut body) = body else {
        return Err(internal(
            "memory.recall ready stage is not a response object".to_owned(),
        ));
    };
    let records = body
        .remove("records")
        .ok_or_else(|| internal("memory.recall ready stage carries no records".to_owned()))?;
    serde_json::from_value(records)
        .map_err(|error| internal(format!("memory.recall records do not decode: {error}")))
}

fn decode_record(body: &Value) -> Result<RetainedRecord, SpiError> {
    let record = body
        .get("record")
        .cloned()
        .ok_or_else(|| internal("memory.records.get carries no record".to_owned()))?;
    serde_json::from_value(record).map_err(|error| {
        internal(format!(
            "memory.records.get record does not decode: {error}"
        ))
    })
}

fn ready(stage: SpokeResult<MemoryStage>, operation: &str) -> Result<Value, SpiError> {
    match stage {
        SpokeResult::Ok(MemoryStage::Ready(body)) => Ok(body),
        SpokeResult::Ok(other) => Err(internal(format!(
            "{operation} returned an unserveable stage: {other:?}"
        ))),
        SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
    }
}

fn vector_identity(identity: &EmbeddingIdentity) -> Result<String, SpiError> {
    match vectors::identity_hash(
        &identity.provider_id,
        &identity.model_id,
        &identity.model_version,
        identity.dim,
    ) {
        SpokeResult::Ok(hash) => Ok(hash),
        SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
    }
}

fn retryable_details() -> Map<String, Value> {
    let mut details = Map::new();
    details.insert(
        "retry_class".to_owned(),
        Value::String("retryable".to_owned()),
    );
    details
}

fn internal(message: String) -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message,
        details: Some(retryable_details()),
    })
}

fn revision_conflict(message: &str) -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::RevisionConflict,
        message: message.to_owned(),
        details: Some(retryable_details()),
    })
}

const fn not_authorized(message: String) -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message,
        details: None,
    })
}

fn unavailable(leg: &str) -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::CapabilityPortMissing,
        message: format!("{leg} is not implemented on this workflow binding"),
        details: None,
    })
}

fn no_lent_transaction() -> SpiError {
    internal("no caller transaction is lent to this workflow binding".to_owned())
}
