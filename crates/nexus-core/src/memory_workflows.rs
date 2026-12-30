//! Nexus-owned `WorkflowBinding` over `MindCore` 0.6.2 settlement workflows.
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
use nexus_creator_memory::journal::EffectPublisher;
use nexus_creator_memory::workflows::{
    append_cognition_record, carrier_record_violation, carrier_records, pack_knowledge, page_fact,
    query_terms, retrieval_readiness_from_verdict, to_mindcore_identity, tokenize, vectors,
    verify_stamp, write_lint, AbsorbSnapshot, CallerId, CandidateLifecycle, CandidateState,
    CaptureOutcome, CapturedCandidate, CitedRecord, CognitionReference, CognitionReferenceKind,
    CompletenessFlags, DeliberateSnapshot, EmbeddingIdentity, FrameItem, KnowledgePack,
    KnowledgePin, KnowledgeReadPlan, MemoryAdapter, MemoryCandidate,
    MemoryCandidatesDismissRequest, MemoryCandidatesReviewRequest, MemoryCaptureRequest,
    MemoryJournalRow, MemoryRecallRequest, MemoryRecordsUpdateRequest, MemoryRepository,
    MemoryStage, MindFrame, NexusEmbeddingIdentity, NexusNoEmbeddings, PageFact, PageVector,
    PageVectors, PlacementScope, Principal, RecallSnapshot, ReceiptKey, ReceiptRead, ReceiptState,
    RecordFill, RetainedRecord, ReviewReceiptIr, SettledRecord, SettledRevision, SnapshotFact,
    SpaceId, SpiError, SqliteMemoryRepository, TokenMeter, Watermark, WorkflowBinding,
    WriteLintReport, CARRIER_NAMESPACE, MAX_QUERY_TERMS, WRITE_LINT_FAILED,
};
use nexus_knowledge::world_kb::knowledge_entry::{KnowledgeEntryRecord, KnowledgeOwnerRef};
use nexus_knowledge::world_kb::store::{KnowledgeReadPolicy, KnowledgeReadScope};
use nexus_local_db::kb_store::{
    cas_update_key_block_fields, get_knowledge_entry_in_tx, CasKeyBlockFieldUpdate,
};
use nexus_local_db::memory_workflows_store::{
    append_cognition_record_in_tx, get_absorb_decision_in_tx, get_scoped_knowledge_entry_in_tx,
    has_unsettled_memory_journal_in_tx, insert_absorb_decision_in_tx,
    list_caller_grant_revisions_in_tx, list_scoped_knowledge_entries_in_tx,
    memory_journal_is_pending_in_tx, AbsorbDecisionRecord,
};
use nexus_local_db::LocalDbError;
use nexus_spoke_adapter::conversion::{knowledge_record_to_spoke, spoke_to_knowledge_record};
use serde::Serialize;
use serde_json::{Map, Value};
use spoke_operations::spoke_schemas::KnowledgeEntry as SpokeKnowledgeEntry;
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use sqlx::{Sqlite, Transaction};
use tokio::sync::Mutex;

/// BM25 scoring constants matching `MindCore` 0.6.2 frame ranking.
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;

/// The Nexus binding for `MindCore`'s settlement workflows.
///
/// A cloneable handle over one shared transaction slot: the caller keeps a
/// handle to lend and reclaim its transaction while `SpiMindWorkflows` owns a
/// clone of the same binding.
#[derive(Clone)]
pub struct NexusWorkflowBinding {
    inner: Arc<BindingInner>,
}

/// One staged journal intent the caller publishes and settles after committing
/// its staging transaction.
#[derive(Debug, Clone)]
pub struct StagedIntent {
    pub space_id: String,
    pub receipt_id: String,
    pub targets: Vec<Value>,
}

struct BindingInner {
    adapter: MemoryAdapter,
    /// Optional admitted `kb_key_blocks` read scope for scoped recall and
    /// `MindFrame.fact_knowledge`.
    knowledge_scope: Option<KnowledgeReadScope>,
    /// Optional carrier entry id excluded from packable fact-knowledge output.
    exclude_carrier_id: Option<String>,
    /// The caller's transaction while one workflow call is lent; `None` outside.
    lent: Mutex<Option<Transaction<'static, Sqlite>>>,
    /// Journal intents staged by absorb review/update on the lent transaction.
    staged: std::sync::Mutex<Vec<StagedIntent>>,
}

impl NexusWorkflowBinding {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(BindingInner {
                adapter: MemoryAdapter::new(true),
                knowledge_scope: None,
                exclude_carrier_id: None,
                lent: Mutex::new(None),
                staged: std::sync::Mutex::new(Vec::new()),
            }),
        }
    }

    /// Construct a binding pinned to an admitted `kb_key_blocks` read scope.
    #[must_use]
    pub fn with_knowledge_scope(
        scope: KnowledgeReadScope,
        exclude_carrier_id: Option<String>,
    ) -> Self {
        Self {
            inner: Arc::new(BindingInner {
                adapter: MemoryAdapter::new(true),
                knowledge_scope: Some(scope),
                exclude_carrier_id,
                lent: Mutex::new(None),
                staged: std::sync::Mutex::new(Vec::new()),
            }),
        }
    }

    /// The admitted `kb_key_blocks` read scope bound to this workflow handle, if any.
    #[must_use]
    pub fn knowledge_scope(&self) -> Option<&KnowledgeReadScope> {
        self.inner.knowledge_scope.as_ref()
    }

    pub(crate) async fn require_space_grants(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        required: &[&str],
    ) -> Result<(), SpiError> {
        self.inner
            .adapter
            .require_space_grants(tx, principal, space_id, required)
            .await
    }

    /// Lend the caller's transaction to the binding for one workflow call.
    ///
    /// The caller keeps ownership: reclaim it with [`Self::take_transaction`]
    /// and finish it on the caller's own boundary. Lending starts a new
    /// transaction scope and drops any staged intents left by the previous one.
    ///
    /// # Errors
    /// Refuses, dropping (rolling back) the offered transaction, when a
    /// transaction is already lent; the lent slot is left untouched.
    pub async fn lend_transaction(&self, tx: Transaction<'static, Sqlite>) -> Result<(), SpiError> {
        let mut lent = self.inner.lent.lock().await;
        if lent.is_some() {
            return Err(internal(
                "a caller transaction is already lent to this workflow binding".to_owned(),
            ));
        }
        self.clear_staged();
        *lent = Some(tx);
        drop(lent);
        Ok(())
    }

    /// Reclaim the transaction lent for the last workflow call.
    ///
    /// Reclaiming ends the transaction scope and drops any staged intents not
    /// already drained, so a rolled-back transaction leaves nothing publishable.
    pub async fn take_transaction(&self) -> Option<Transaction<'static, Sqlite>> {
        let tx = self.inner.lent.lock().await.take();
        self.clear_staged();
        tx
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
    /// When a [`KnowledgeReadScope`] is bound, computes the scoped
    /// `kb_key_blocks` [`KnowledgePin`] digest over the admitted entries and
    /// caller grant revisions (refusing supplied cursors with `CursorInvalid`).
    /// When unbound, returns the empty pin and refuses supplied cursors.
    ///
    /// # Errors
    /// Propagates the adapter's admission/withholding refusal, or refuses a
    /// supplied knowledge cursor.
    pub async fn recall_snapshot(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        request: &MemoryRecallRequest,
        plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        let records = self.authorized_page(tx, principal, request).await?;
        let knowledge = if let Some(scope) = self.inner.knowledge_scope.as_ref() {
            if plan.cursor.is_some() {
                return Err(SpiError::Settlement(SpokeReject {
                    code: SpokeRejectCode::CursorInvalid,
                    message: "cursor continuation is not supported for scoped kb_key_blocks recall"
                        .to_owned(),
                    details: None,
                }));
            }
            let (digest, _, _) = compute_scoped_snapshot(
                tx,
                &self.inner.adapter,
                principal,
                request.space_id.as_str(),
                scope,
                self.inner.exclude_carrier_id.as_deref(),
            )
            .await?;
            KnowledgePin {
                snapshot_digest: Some(digest),
                after_entry_id: None,
            }
        } else {
            pin_knowledge(plan)?
        };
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
    // Inherent leg signature mirrors the `WorkflowBinding::settle_recall` trait method.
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
        knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        let records = self.authorized_page(tx, principal, request).await?;
        if page_fact(&records) != expected.0 {
            return Err(revision_conflict(
                "the authorized page moved while provider work ran; retry the recall",
            ));
        }
        let knowledge = if let Some(scope) = self.inner.knowledge_scope.as_ref() {
            let (current_digest, _, packable) = compute_scoped_snapshot(
                tx,
                &self.inner.adapter,
                principal,
                request.space_id.as_str(),
                scope,
                self.inner.exclude_carrier_id.as_deref(),
            )
            .await?;
            if expected.1.snapshot_digest.as_deref() != Some(current_digest.as_str()) {
                return Err(revision_conflict(
                    "the knowledge admission moved while provider work ran; retry the recall",
                ));
            }
            let query = request.query.as_deref().unwrap_or("");
            let ranked = rank_knowledge_records_lexically(packable, query);
            let spoke_entries = ranked.into_iter().map(|(_, spoke)| spoke);
            let (entries, tokens_used) = pack_knowledge(spoke_entries, knowledge_budget)?;
            KnowledgePack {
                entries,
                tokens_used,
            }
        } else {
            release_knowledge(expected)?
        };
        // Cache-only: a refused identity hash and a refused vector write below
        // are both a miss, never a refused release.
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

    /// Capture one absorb input on the caller's transaction and report the
    /// candidates its receipt holds. A replay reports the recorded absorb
    /// decision (`PendingDecision`) for the ids that run left pending.
    ///
    /// # Errors
    /// Propagates the adapter's capture refusal or a malformed replay marker.
    pub async fn capture(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        let (stage, replayed) = match self
            .inner
            .adapter
            .capture_with_replay(tx, principal, body.clone())
            .await
        {
            SpokeResult::Ok(pair) => pair,
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        };
        let body = match stage {
            MemoryStage::Ready(body) => body,
            other => {
                return Err(internal(format!(
                    "memory.capture returned an unserveable stage: {other:?}"
                )))
            }
        };
        let candidate_ids = capture_candidate_ids(&body)?;
        let receipt = capture_receipt(tx, principal, request).await?;
        let decision = if replayed {
            absorb_decision(
                tx,
                request.space_id.as_str(),
                request.subject_id.as_str(),
                &receipt.receipt_id,
                principal_id(principal),
                request.idempotency_key.as_str(),
                &candidate_ids,
            )
            .await?
        } else {
            None
        };
        let mut candidates = Vec::with_capacity(candidate_ids.len());
        for candidate_id in candidate_ids {
            let lifecycle = if replayed {
                if decision
                    .as_ref()
                    .is_some_and(|pending| pending.iter().any(|id| id == &candidate_id))
                {
                    CandidateLifecycle::PendingDecision
                } else {
                    replayed_lifecycle(tx, request.space_id.as_str(), &candidate_id).await?
                }
            } else {
                CandidateLifecycle::Pending
            };
            candidates.push(CapturedCandidate {
                candidate_id,
                lifecycle,
            });
        }
        Ok(CaptureOutcome {
            candidates,
            replayed,
            receipt,
        })
    }

    /// Persist the durable absorb decision marker for one capture receipt,
    /// idempotently on the caller's transaction.
    ///
    /// # Errors
    /// Propagates the capture refusal, refuses a pending set the receipt does
    /// not hold, or reports an inconsistent existing marker as a storage error.
    // Single audited path persists the decision marker and its receipt state together.
    #[allow(clippy::too_many_lines)]
    pub async fn record_absorb_pending(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
        pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        if pending_candidate_ids.is_empty() {
            return Ok(());
        }
        let receipt = capture_receipt(tx, principal, request).await?;
        let digest = match spoke_operations::jcs_sha256_hex(body) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        };
        if digest != receipt.payload_digest {
            return Err(internal(format!(
                "capture receipt {} does not match the absorb request body",
                receipt.receipt_id
            )));
        }
        let ReceiptState::Committed { result, .. } = &receipt.state else {
            return Err(internal(format!(
                "capture receipt {} is not committed",
                receipt.receipt_id
            )));
        };
        let captured = result
            .get("candidate_ids")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                internal(format!(
                    "capture receipt {} carries no candidate_ids",
                    receipt.receipt_id
                ))
            })?;
        let mut pending = Vec::with_capacity(pending_candidate_ids.len());
        for candidate in captured {
            let candidate = candidate.as_str().ok_or_else(|| {
                internal(format!(
                    "capture receipt {} holds a non-string candidate id",
                    receipt.receipt_id
                ))
            })?;
            if pending_candidate_ids.contains(&candidate) {
                pending.push(candidate.to_string());
            }
        }
        if pending.len() != pending_candidate_ids.len() {
            return Err(internal(format!(
                "absorb decision names a candidate capture receipt {} does not hold",
                receipt.receipt_id
            )));
        }
        let pending_json = serde_json::to_string(&pending)
            .map_err(|error| internal(format!("absorb decision could not be rendered: {error}")))?;
        let space_id = request.space_id.to_string();
        let subject_id = request.subject_id.to_string();
        let requester = principal_id(principal).to_owned();
        let idempotency_key = request.idempotency_key.to_string();
        let existing = get_absorb_decision_in_tx(tx, &receipt.receipt_id)
            .await
            .map_err(|error| {
                internal(format!(
                    "absorb decision {} could not be read: {error}",
                    receipt.receipt_id
                ))
            })?;
        if let Some(existing) = existing {
            if existing.space_id != space_id
                || existing.subject_id != subject_id
                || existing.requester_principal_id != requester
                || existing.idempotency_key != idempotency_key
                || existing.pending_candidate_ids_json != pending_json
            {
                return Err(internal(format!(
                    "capture receipt {} holds an inconsistent absorb decision",
                    receipt.receipt_id
                )));
            }
        } else {
            insert_absorb_decision_in_tx(
                tx,
                &AbsorbDecisionRecord {
                    receipt_id: receipt.receipt_id.clone(),
                    space_id,
                    subject_id,
                    requester_principal_id: requester,
                    idempotency_key,
                    pending_candidate_ids_json: pending_json,
                },
            )
            .await
            .map_err(|error| internal(format!("absorb decision could not be written: {error}")))?;
        }
        Ok(())
    }

    /// Read one candidate and a bounded authorized recall page over the same
    /// subject and placement, on the caller's transaction. A consumed
    /// candidate answers an empty page.
    ///
    /// # Errors
    /// Propagates the adapter's candidate/recall refusals or a decode error.
    pub async fn absorb_snapshot(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        candidate_id: &str,
        max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        let body = ready(
            self.inner
                .adapter
                .get_candidate(
                    tx,
                    principal,
                    serde_json::json!({ "space_id": space_id, "candidate_id": candidate_id }),
                )
                .await,
            "memory.candidates.get",
        )?;
        let candidate: MemoryCandidate =
            serde_json::from_value(body.get("candidate").cloned().ok_or_else(|| {
                internal("memory.candidates.get carries no candidate".to_owned())
            })?)
            .map_err(|error| {
                internal(format!(
                    "memory.candidates.get candidate does not decode: {error}"
                ))
            })?;
        let MemoryCandidate::PendingCandidate(pending) = &candidate else {
            return Ok(AbsorbSnapshot {
                candidate,
                records: Vec::new(),
            });
        };
        let mut request = serde_json::json!({
            "space_id": space_id,
            "subject_id": &pending.subject_id,
            "selection": selection(&pending.capture_scope),
            "budget": { "max_items": max_items },
        });
        let text = pending.proposed.content.text.trim();
        if !text.is_empty() {
            request["query"] = serde_json::json!(text);
        }
        let body = ready(
            self.inner.adapter.recall(tx, principal, request).await,
            "memory.recall",
        )?;
        let records = decode_records(body)?;
        Ok(AbsorbSnapshot { candidate, records })
    }

    /// Revalidate `cited`, stage one review on the caller's transaction, and
    /// expose the pending journal intent for publication and settlement.
    ///
    /// # Errors
    /// Propagates the citation conflict, adapter refusal or a missing intent.
    pub async fn review_candidate(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        request: &MemoryCandidatesReviewRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let space_id = request.space_id.to_string();
        self.revalidate_cited(tx, principal, &space_id, cited)
            .await?;
        let receipt_id = journal_pending(
            self.inner
                .adapter
                .review_candidate(tx, principal, render(request, "review")?)
                .await,
        )?;
        let intent = staged_intent(tx, &receipt_id, &space_id).await?;
        let settled = staged_revisions(tx, &intent).await?;
        self.push_staged(StagedIntent {
            space_id,
            receipt_id,
            targets: intent.targets,
        });
        Ok(settled)
    }

    /// Revalidate `cited`, stage the record update and candidate dismissal on
    /// the caller's transaction, and expose both pending journal intents.
    ///
    /// # Errors
    /// Propagates the citation conflict, adapter refusal or a missing intent.
    pub async fn update_candidate(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        update: &MemoryRecordsUpdateRequest,
        dismiss: &MemoryCandidatesDismissRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        self.revalidate_cited(tx, principal, space_id, cited)
            .await?;
        let update_receipt = journal_pending(
            self.inner
                .adapter
                .update_record(tx, principal, render(update, "update")?)
                .await,
        )?;
        let dismiss_receipt = journal_pending(
            self.inner
                .adapter
                .dismiss_candidate(tx, principal, render(dismiss, "dismiss")?)
                .await,
        )?;
        let mut settled = Vec::new();
        let mut intents = Vec::with_capacity(2);
        for receipt_id in [update_receipt, dismiss_receipt] {
            let intent = staged_intent(tx, &receipt_id, space_id).await?;
            settled.extend(staged_revisions(tx, &intent).await?);
            intents.push(StagedIntent {
                space_id: space_id.to_owned(),
                receipt_id,
                targets: intent.targets,
            });
        }
        self.inner
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(intents);
        Ok(settled)
    }

    /// Resolve the update-leg receipt this caller already settled under
    /// `idempotency_key` on the caller's transaction.
    ///
    /// # Errors
    /// Propagates the receipt read refusal.
    pub async fn recorded_update(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        let key = ReceiptKey {
            space: SpaceId::new(space_id.to_owned()),
            requester: CallerId::new(principal_id(principal).to_owned()),
            operation: "memory.records.update".to_owned(),
            idempotency_key: idempotency_key.to_owned(),
        };
        let receipt = SqliteMemoryRepository
            .review_receipt(tx, &key)
            .await
            .map_err(|error| internal(format!("update receipt could not be read: {error}")))?;
        let Some(ReceiptRead::Retained(receipt)) = receipt else {
            return Ok(None);
        };
        let ReceiptState::Committed { result, .. } = &receipt.state else {
            return Ok(None);
        };
        Ok(result
            .get("record_id")
            .and_then(Value::as_str)
            .map(str::to_string))
    }

    /// Read the live projection of one record on the caller's transaction.
    ///
    /// # Errors
    /// Propagates the adapter's record read refusal or a decode error.
    pub async fn settled_record(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        let body = ready(
            self.inner
                .adapter
                .get_record(
                    tx,
                    principal,
                    serde_json::json!({ "space_id": space_id, "record_id": record_id }),
                )
                .await,
            "memory.records.get",
        )?;
        Ok(match decode_record(&body)? {
            RetainedRecord::LiveRecord(live) => Some(SettledRecord {
                record_id: live.record_id.as_str().to_owned(),
                revision: live.revision.get(),
                text: live.content.text,
            }),
            RetainedRecord::TombstonedRecord(_) => None,
        })
    }

    /// Drain the journal intents staged by absorb review/update calls.
    ///
    /// Drain before [`Self::take_transaction`]: reclaiming the transaction
    /// clears anything left in the buffer.
    #[must_use]
    pub fn take_staged_intents(&self) -> Vec<StagedIntent> {
        std::mem::take(
            &mut *self
                .inner
                .staged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Verify that the staged intent's `memory_journal` row is still `pending`
    /// on the caller's transaction (a deferred read transaction), then publish
    /// its targets through the host's existing [`EffectPublisher`]. The file
    /// I/O runs with no write transaction open; settle the intent afterwards
    /// on a fresh transaction with [`Self::settle_staged`].
    ///
    /// Returns `false`, publishing nothing, when the row is absent or no longer
    /// pending — a rolled-back staging transaction leaves no orphan files.
    ///
    /// # Errors
    /// Propagates the journal read failure or the publisher's failure; the
    /// journal row stays pending.
    pub async fn publish_staged(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        publisher: &dyn EffectPublisher,
        intent: &StagedIntent,
    ) -> Result<bool, SpiError> {
        if !memory_journal_is_pending_in_tx(tx, &intent.receipt_id, &intent.space_id)
            .await
            .map_err(|error| {
                internal(format!(
                    "staged intent {} could not be verified: {error}",
                    intent.receipt_id
                ))
            })?
        {
            return Ok(false);
        }
        publisher
            .publish(&intent.receipt_id, &intent.targets)
            .await
            .map_err(|error| internal(format!("memory file publication failed: {error}")))?;
        Ok(true)
    }

    /// Settle one published journal intent on the caller's settlement
    /// transaction (tx2) through `MemoryAdapter::settle_journal`.
    ///
    /// # Errors
    /// Propagates the adapter's settlement refusal.
    pub async fn settle_staged(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        space_id: &str,
        receipt_id: &str,
    ) -> Result<(), SpiError> {
        let space = SpaceId::new(space_id.to_owned());
        match self
            .inner
            .adapter
            .settle_journal(tx, &space, receipt_id)
            .await
        {
            SpokeResult::Ok(_) => Ok(()),
            SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
        }
    }

    /// Revalidate every cited record on `tx`: the same live revision the
    /// prompt page served, or a retryable `REVISION_CONFLICT`.
    async fn revalidate_cited(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        cited: &[CitedRecord],
    ) -> Result<(), SpiError> {
        for record in cited {
            let body = ready(
                self.inner
                    .adapter
                    .get_record(
                        tx,
                        principal,
                        serde_json::json!({
                            "space_id": space_id,
                            "record_id": record.record_id,
                        }),
                    )
                    .await,
                "memory.records.get",
            )?;
            let revision = body
                .pointer("/record/revision")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    internal("memory.records.get carries no record revision".to_owned())
                })?;
            if revision != record.revision {
                return Err(revision_conflict(&format!(
                    "cited record {} is at revision {revision}, the decision saw {}; \
                     retry the absorb",
                    record.record_id, record.revision
                )));
            }
        }
        Ok(())
    }

    fn push_staged(&self, intent: StagedIntent) {
        self.inner
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(intent);
    }

    fn clear_staged(&self) {
        self.inner
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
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

    /// Delete every vector row stored under `identity` on the caller's
    /// borrowed transaction.
    ///
    /// # Errors
    /// Propagates identity-hash validation and vector-delete refusals.
    pub async fn retire_embedding_identity(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        identity: &EmbeddingIdentity,
    ) -> Result<u64, SpiError> {
        let identity_hash = vector_identity(identity)?;
        match vectors::delete_identity_vectors(&mut **tx, &identity_hash).await {
            SpokeResult::Ok(deleted) => Ok(deleted),
            SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
        }
    }

    /// Delete every vector row stored under a configured `nexus-embedding`
    /// identity on the caller's borrowed transaction.
    ///
    /// # Errors
    /// Returns [`SpiError::InvalidInput`] for an unconfigured identity and
    /// propagates any vector-delete refusal.
    pub async fn retire_nexus_embedding_identity(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        identity: &NexusEmbeddingIdentity,
    ) -> Result<u64, SpiError> {
        let mindcore_identity = to_mindcore_identity(identity).ok_or_else(|| {
            SpiError::InvalidInput("embedding identity is not configured".to_owned())
        })?;
        self.retire_embedding_identity(tx, &mindcore_identity).await
    }

    /// Delete every vector row stored for `record_id` across all embedding
    /// identities on the caller's borrowed transaction.
    ///
    /// # Errors
    /// Returns [`SpiError::InvalidInput`] for an empty/whitespace `record_id`
    /// and propagates any vector-delete refusal.
    pub async fn purge_record_vectors(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        record_id: &str,
    ) -> Result<u64, SpiError> {
        if record_id.trim().is_empty() {
            return Err(SpiError::InvalidInput(
                "record_id must not be empty".to_owned(),
            ));
        }
        match vectors::delete_record_vectors(&mut **tx, record_id).await {
            SpokeResult::Ok(deleted) => Ok(deleted),
            SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
        }
    }

    /// Read one deliberation snapshot: the subject's authorized memory page
    /// and the holder carrier's current-view cognition records, on the caller's
    /// transaction.
    ///
    /// Rechecks the caller's live `recall` and `knowledge_read` grants on
    /// `space_id`, withholds an unsettled subject (or the whole space when no
    /// subject is named), and binds the holder to a live world-owned carrier.
    /// Nexus has one local memory space; `knowledge_read` is the space-level
    /// read authority for the carrier.
    ///
    /// # Errors
    /// Propagates the adapter's admission/withholding refusal, refuses a
    /// malformed holder, an unsettled intent or a non-live/non-world carrier,
    /// and surfaces a decode failure.
    pub async fn deliberate_snapshot(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        subject_id: Option<&str>,
        holder: &CognitionReference,
        max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        validate_carrier_holder(holder)?;
        self.inner
            .adapter
            .require_space_grants(tx, principal, space_id, &["recall", "knowledge_read"])
            .await?;
        withhold_if_unsettled(tx, space_id, subject_id).await?;
        let records = if let Some(subject_id) = subject_id {
            let body = ready(
                self.inner
                    .adapter
                    .recall(
                        tx,
                        principal,
                        serde_json::json!({
                            "space_id": space_id,
                            "subject_id": subject_id,
                            "selection": { "mode": "subject_all" },
                            "budget": { "max_items": max_items },
                        }),
                    )
                    .await,
                "memory.recall",
            )?;
            decode_records(body)?
        } else {
            Vec::new()
        };
        let record = read_carrier(tx, holder.id.as_str()).await?;
        let (record, _) = bind_carrier(Some(record), holder.id.as_str())?;
        let carrier = knowledge_record_to_spoke(&record);
        Ok(DeliberateSnapshot {
            records,
            cognition: carrier_records(&carrier),
            carrier_revision: record.revision.unwrap_or(0),
        })
    }

    /// Append one validated cognition record to the holder carrier and persist
    /// its history row, carrier head, modules current view and revision CAS on
    /// the caller's transaction.
    ///
    /// Rechecks the caller's live `recall` and `knowledge_write` grants on
    /// `space_id` (a `knowledge_read` grant never substitutes for
    /// `knowledge_write`), withholds an unsettled subject or space, and binds
    /// the holder to a live world-owned carrier. Nexus has one local memory
    /// space; the `knowledge_write` grant is its space-level write authority.
    ///
    /// # Errors
    /// Propagates the admission/withholding refusal, the citation conflict,
    /// validation refusal, carrier conflict or storage failure; a stale carrier
    /// revision is a retryable `REVISION_CONFLICT` raised by the carrier CAS
    /// before any history or head write.
    // Inherent leg signature mirrors the `WorkflowBinding::commit_cognition` trait method.
    #[allow(clippy::too_many_arguments)]
    pub async fn commit_cognition(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        subject_id: Option<&str>,
        holder: &CognitionReference,
        expected_carrier_revision: u64,
        record: Value,
        cited: &[CitedRecord],
        deadline: std::time::Instant,
    ) -> Result<u64, SpiError> {
        validate_carrier_holder(holder)?;
        if std::time::Instant::now() >= deadline {
            return Err(SpiError::DeadlineExceeded);
        }
        let lint_violations = write_lint::lint_cognition_record(&record);
        if !lint_violations.is_empty() {
            return Err(SpiError::Settlement(write_lint_reject(
                &WriteLintReport::from_violations(lint_violations),
            )));
        }
        match spoke_operations::validate_cognition_record(&record) {
            SpokeResult::Ok(()) => {}
            SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::InvalidInput => {
                return Err(SpiError::InvalidInput(format!(
                    "cognition record could not be appended: {}",
                    reject.message
                )))
            }
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        }
        if let Some(violation) = carrier_record_violation(&record, holder.id.as_str()) {
            return Err(SpiError::InvalidInput(violation));
        }
        self.inner
            .adapter
            .require_space_grants(tx, principal, space_id, &["recall", "knowledge_write"])
            .await?;
        withhold_if_unsettled(tx, space_id, subject_id).await?;
        self.revalidate_cited(tx, principal, space_id, cited)
            .await?;
        let carrier_id = holder.id.as_str();
        let stored = read_carrier(tx, carrier_id).await?;
        let (stored, world_id) = bind_carrier(Some(stored), carrier_id)?;
        let prior_shape = append_prior_shape(stored.modules.as_ref());
        let carrier = knowledge_record_to_spoke(&stored);
        let updated = append_cognition_record(&carrier, record.clone()).map_err(|error| {
            SpiError::InvalidInput(format!("cognition record could not be appended: {error}"))
        })?;
        let updated_record = spoke_to_knowledge_record(updated).map_err(|error| {
            internal(format!(
                "updated carrier {carrier_id} could not be converted back: {error}"
            ))
        })?;
        let modules_json =
            serde_json::to_string(updated_record.modules.as_ref().ok_or_else(|| {
                internal(format!("updated carrier {carrier_id} carries no modules"))
            })?)
            .map_err(|error| {
                internal(format!("carrier modules could not be serialized: {error}"))
            })?;
        let record_id = record
            .get("record_id")
            .and_then(Value::as_str)
            .ok_or_else(|| internal("cognition record carries no record_id".to_owned()))?;
        let payload = serde_json::to_string(&record).map_err(|error| {
            internal(format!("cognition record could not be serialized: {error}"))
        })?;
        persist_cognition_append(
            tx,
            space_id,
            carrier_id,
            &world_id,
            expected_carrier_revision,
            record_id,
            &payload,
            prior_shape,
            &modules_json,
        )
        .await
    }

    /// Production controlled cognition append enforcing Write Lint, live
    /// `basis.evidence` readability under caller grants and `scope`, live
    /// `knowledge_write` space grant, unsettled-journal withholding, and single-tx
    /// carrier CAS + `cognition_records`/`cognition_carrier_heads` append.
    ///
    /// # Errors
    /// Propagates admission, withholding, lint, evidence, citation, conflict,
    /// and storage refusals without mutating any row.
    // Single audited transaction leg combining lint, live evidence, grant, and carrier CAS checks.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub async fn append_cognition_checked(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        subject_id: Option<&str>,
        holder: &CognitionReference,
        expected_carrier_revision: u64,
        record: Value,
        cited: &[CitedRecord],
        scope: Option<&KnowledgeReadScope>,
        deadline: std::time::Instant,
    ) -> Result<u64, SpiError> {
        validate_carrier_holder(holder)?;
        if std::time::Instant::now() >= deadline {
            return Err(SpiError::DeadlineExceeded);
        }
        let lint_violations = write_lint::lint_cognition_record(&record);
        if !lint_violations.is_empty() {
            return Err(SpiError::Settlement(write_lint_reject(
                &WriteLintReport::from_violations(lint_violations),
            )));
        }
        match spoke_operations::validate_cognition_record(&record) {
            SpokeResult::Ok(()) => {}
            SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::InvalidInput => {
                return Err(SpiError::InvalidInput(format!(
                    "cognition record could not be appended: {}",
                    reject.message
                )))
            }
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        }
        if let Some(violation) = carrier_record_violation(&record, holder.id.as_str()) {
            return Err(SpiError::InvalidInput(violation));
        }
        self.inner
            .adapter
            .require_space_grants(tx, principal, space_id, &["recall", "knowledge_write"])
            .await?;
        withhold_if_unsettled(tx, space_id, subject_id).await?;
        self.revalidate_cited(tx, principal, space_id, cited)
            .await?;

        let mut evidence_violations = Vec::new();
        for evidence in write_lint::cited_evidence(&record) {
            match evidence.kind.as_str() {
                "memory_record" => {
                    let live = matches!(
                        self.inner
                            .adapter
                            .get_record(
                                tx,
                                principal,
                                serde_json::json!({
                                    "space_id": space_id,
                                    "record_id": evidence.id,
                                }),
                            )
                            .await,
                        SpokeResult::Ok(MemoryStage::Ready(ref body))
                            if matches!(decode_record(body), Ok(RetainedRecord::LiveRecord(_)))
                    );
                    if !live {
                        evidence_violations
                            .push(write_lint::evidence_unavailable_violation(&evidence));
                    }
                }
                "knowledge_entry" | "document" => {
                    let admitted = if let Some(scope) = scope {
                        get_scoped_knowledge_entry_in_tx(tx, &evidence.id, scope)
                            .await
                            .map_err(|error| {
                                internal(format!(
                                    "cited knowledge entry could not be verified: {error}"
                                ))
                            })?
                            .is_some()
                    } else {
                        false
                    };
                    if !admitted {
                        evidence_violations
                            .push(write_lint::evidence_unavailable_violation(&evidence));
                    }
                }
                _ => {
                    evidence_violations.push(write_lint::evidence_unavailable_violation(&evidence));
                }
            }
        }
        if !evidence_violations.is_empty() {
            return Err(SpiError::Settlement(write_lint_reject(
                &WriteLintReport::from_violations(evidence_violations),
            )));
        }

        let carrier_id = holder.id.as_str();
        let stored = read_carrier(tx, carrier_id).await?;
        let (stored, world_id) = bind_carrier(Some(stored), carrier_id)?;
        let prior_shape = append_prior_shape(stored.modules.as_ref());
        let carrier = knowledge_record_to_spoke(&stored);
        let updated = append_cognition_record(&carrier, record.clone()).map_err(|error| {
            SpiError::InvalidInput(format!("cognition record could not be appended: {error}"))
        })?;
        let updated_record = spoke_to_knowledge_record(updated).map_err(|error| {
            internal(format!(
                "updated carrier {carrier_id} could not be converted back: {error}"
            ))
        })?;
        let modules_json =
            serde_json::to_string(updated_record.modules.as_ref().ok_or_else(|| {
                internal(format!("updated carrier {carrier_id} carries no modules"))
            })?)
            .map_err(|error| {
                internal(format!("carrier modules could not be serialized: {error}"))
            })?;
        let record_id = record
            .get("record_id")
            .and_then(Value::as_str)
            .ok_or_else(|| internal("cognition record carries no record_id".to_owned()))?;
        let payload = serde_json::to_string(&record).map_err(|error| {
            internal(format!("cognition record could not be serialized: {error}"))
        })?;
        persist_cognition_append(
            tx,
            space_id,
            carrier_id,
            &world_id,
            expected_carrier_revision,
            record_id,
            &payload,
            prior_shape,
            &modules_json,
        )
        .await
    }

    /// Assemble one `MindFrame` over a caller-borrowed read transaction with
    /// scoped `kb_key_blocks` `fact_knowledge`, optional carrier `cognition`,
    /// deterministic CJK+ASCII BM25 ranking, and honest OSS
    /// `RetrievalReadiness` (`vector: Unavailable`).
    // Single read-transaction frame assembly keeps memory, scoped KB, carrier, and budget accounting atomic.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(crate) async fn read_mind_frame_in_tx(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        principal: &Principal,
        space_id: &str,
        subject_id: Option<&str>,
        memory_request: Option<&MemoryRecallRequest>,
        query_text: &str,
        scope: &KnowledgeReadScope,
        carrier_entry_id: Option<&str>,
        budget: usize,
        min_reserve: usize,
    ) -> Result<MindFrame, SpiError> {
        self.inner
            .adapter
            .require_space_grants(tx, principal, space_id, &["recall", "knowledge_read"])
            .await?;
        withhold_if_unsettled(tx, space_id, subject_id).await?;

        let memory_records = match (subject_id, memory_request) {
            (Some(_), Some(request)) => self.authorized_page(tx, principal, request).await?,
            _ => Vec::new(),
        };
        let memory_snapshot = page_fact(&memory_records);

        let (grant_snapshot, knowledge_rev, packable) = compute_scoped_snapshot(
            tx,
            &self.inner.adapter,
            principal,
            space_id,
            scope,
            carrier_entry_id,
        )
        .await?;
        let ranked = rank_knowledge_records_lexically(packable, query_text);

        let usable_budget = budget.saturating_sub(min_reserve);
        let mut used = 0usize;
        let mut truncated = Vec::new();
        let mut m2 = Vec::new();
        for record in memory_records {
            let RetainedRecord::LiveRecord(live) = record else {
                continue;
            };
            let item = FrameItem::Memory {
                record_id: live.record_id.as_str().to_owned(),
                body: serde_json::to_value(&live.content).map_err(|error| {
                    internal(format!("memory content serialize failed: {error}"))
                })?,
                version: live.revision.get(),
                anchor: serde_json::to_value(&live.provenance).map_err(|error| {
                    internal(format!("memory anchor serialize failed: {error}"))
                })?,
            };
            let size = serde_json::to_string(&item)
                .map_err(|error| internal(format!("frame item serialize failed: {error}")))?
                .len();
            if used.saturating_add(size) <= usable_budget {
                used = used.saturating_add(size);
                m2.push(item);
            } else if let FrameItem::Memory { record_id, .. } = item {
                truncated.push(record_id);
            }
        }

        let mut fact_knowledge = Vec::new();
        for (record, _spoke) in ranked {
            let item = FrameItem::Knowledge {
                collection: space_id.to_owned(),
                entry_id: record.entry_id.clone(),
                section_id: String::new(),
                source_id: record.source_work_id.clone(),
                quote_span: None,
                version: record.revision,
            };
            let size = serde_json::to_string(&item)
                .map_err(|error| internal(format!("frame item serialize failed: {error}")))?
                .len();
            if used.saturating_add(size) <= usable_budget {
                used = used.saturating_add(size);
                fact_knowledge.push(item);
            } else {
                truncated.push(record.entry_id);
            }
        }

        let cognition = if let Some(carrier_id) = carrier_entry_id {
            let stored = get_scoped_knowledge_entry_in_tx(tx, carrier_id, scope)
                .await
                .map_err(|error| internal(format!("scoped carrier lookup failed: {error}")))?;
            let (stored, _) = bind_carrier(stored, carrier_id)?;
            let revision = stored.revision.unwrap_or(0);
            let carrier = knowledge_record_to_spoke(&stored);
            let records = carrier_records(&carrier);
            if records.is_empty() {
                None
            } else {
                let wrapper_size = serde_json::to_string(&serde_json::json!({
                    "carrier_entry_id": carrier_id,
                    "carrier_revision": revision,
                    "records": [],
                }))
                .map_err(|error| internal(format!("cognition wrapper serialize failed: {error}")))?
                .len();
                let mut packed = Vec::new();
                let mut cognition_size = 0usize;
                for record in records {
                    let record_size = serde_json::to_string(&record)
                        .map_err(|error| {
                            internal(format!("cognition record serialize failed: {error}"))
                        })?
                        .len();
                    let delta = if packed.is_empty() {
                        wrapper_size.saturating_add(record_size)
                    } else {
                        1usize.saturating_add(record_size)
                    };
                    if used.saturating_add(cognition_size).saturating_add(delta) <= usable_budget {
                        cognition_size = cognition_size.saturating_add(delta);
                        packed.push(record);
                    } else {
                        let id = record
                            .get("record_id")
                            .and_then(Value::as_str)
                            .unwrap_or(carrier_id)
                            .to_owned();
                        truncated.push(id);
                    }
                }
                if packed.is_empty() {
                    None
                } else {
                    used = used.saturating_add(cognition_size);
                    Some(serde_json::json!({
                        "carrier_entry_id": carrier_id,
                        "carrier_revision": revision,
                        "records": packed,
                    }))
                }
            }
        } else {
            None
        };

        let verdict = verify_stamp(
            nexus_creator_memory::workflows::EmbeddingProvider::configured_identity(
                &NexusNoEmbeddings,
            ),
            None,
        );
        let retrieval_readiness = retrieval_readiness_from_verdict(&verdict, true, truncated.len());

        Ok(MindFrame {
            m0: String::new(),
            m1: Vec::new(),
            m1_proc: Vec::new(),
            m2,
            m_delta: String::new(),
            mod_hints: Vec::new(),
            completeness_flags: CompletenessFlags {
                truncated,
                token_meter: TokenMeter {
                    total: budget,
                    min_reserve,
                    m0: 0,
                    m1_hard: 0,
                    m1_proc: 0,
                    m2: used,
                    m_delta: 0,
                    m2_remain: usable_budget.saturating_sub(used),
                },
                retrieval_readiness: Some(retrieval_readiness),
                ..CompletenessFlags::default()
            },
            watermark: Watermark {
                memory_snapshot,
                memory_vectors: Vec::new(),
                grant_snapshot,
                knowledge_rev,
                projection: Vec::new(),
                document_heads: Vec::new(),
                now: chrono::Utc::now(),
            },
            host_ext_keys: Vec::new(),
            cognition,
            fact_knowledge,
        })
    }
}

/// Write one cognition history row, advance its carrier head and CAS the
/// carrier's current-view modules and revision on the caller's transaction.
// Persistence helper covers the carrier CAS, history row and head advance in one audited path.
#[allow(clippy::too_many_arguments)]
async fn persist_cognition_append(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    carrier_id: &str,
    world_id: &str,
    expected_carrier_revision: u64,
    record_id: &str,
    payload: &str,
    prior_shape: i64,
    modules_json: &str,
) -> Result<u64, SpiError> {
    let expected_revision = i64::try_from(expected_carrier_revision).map_err(|_| {
        internal(format!(
            "carrier revision {expected_carrier_revision} is out of range"
        ))
    })?;
    let fields = CasKeyBlockFieldUpdate {
        modules_json: Some(Some(modules_json)),
        ..CasKeyBlockFieldUpdate::default()
    };
    // The carrier CAS is the stale guard: it runs before any history or head
    // write so a stale revision leaves every row unchanged.
    let revision =
        cas_update_key_block_fields(tx, carrier_id, expected_revision, world_id, &fields)
            .await
            .map_err(|error| match error {
                LocalDbError::VersionMismatch { .. } => revision_conflict(&format!(
                    "carrier {carrier_id} moved while the cognition append was settling; \
                 retry the deliberation"
                )),
                other => internal(format!(
                    "carrier {carrier_id} could not be updated: {other}"
                )),
            })?;
    append_cognition_record_in_tx(tx, collection, carrier_id, record_id, payload, prior_shape)
        .await
        .map_err(|error| match error {
            LocalDbError::ConstraintViolation { table, .. } if table == "cognition_records" => {
                SpiError::InvalidInput(format!(
                    "record_id {record_id} already exists in the carrier"
                ))
            }
            other => internal(format!("cognition record could not be written: {other}")),
        })?;
    Ok(revision)
}

#[async_trait]
// The trait impl holds the lent-transaction guard across the awaited legs by design.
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
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::capture(self, tx, principal, request, body).await
    }

    async fn record_absorb_pending(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
        pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::record_absorb_pending(self, tx, principal, request, body, pending_candidate_ids).await
    }

    async fn absorb_snapshot(
        &self,
        principal: &Principal,
        space_id: &str,
        candidate_id: &str,
        max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::absorb_snapshot(self, tx, principal, space_id, candidate_id, max_items).await
    }

    async fn review_candidate(
        &self,
        principal: &Principal,
        request: &MemoryCandidatesReviewRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::review_candidate(self, tx, principal, request, cited).await
    }

    async fn update_candidate(
        &self,
        principal: &Principal,
        space_id: &str,
        update: &MemoryRecordsUpdateRequest,
        dismiss: &MemoryCandidatesDismissRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::update_candidate(self, tx, principal, space_id, update, dismiss, cited).await
    }

    async fn recorded_update(
        &self,
        principal: &Principal,
        space_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::recorded_update(self, tx, principal, space_id, idempotency_key).await
    }

    async fn settled_record(
        &self,
        principal: &Principal,
        space_id: &str,
        record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::settled_record(self, tx, principal, space_id, record_id).await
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

    async fn deliberate_snapshot(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: Option<&str>,
        holder: &CognitionReference,
        max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::deliberate_snapshot(self, tx, principal, space_id, subject_id, holder, max_items)
            .await
    }

    async fn commit_cognition(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: Option<&str>,
        holder: &CognitionReference,
        expected_carrier_revision: u64,
        record: Value,
        cited: &[CitedRecord],
        deadline: std::time::Instant,
    ) -> Result<u64, SpiError> {
        let mut lent = self.inner.lent.lock().await;
        let tx = lent.as_mut().ok_or_else(no_lent_transaction)?;
        Self::commit_cognition(
            self,
            tx,
            principal,
            space_id,
            subject_id,
            holder,
            expected_carrier_revision,
            record,
            cited,
            deadline,
        )
        .await
    }
}

fn write_lint_reject(report: &WriteLintReport) -> SpokeReject {
    let mut details = Map::new();
    details.insert(
        "code".to_owned(),
        Value::String(WRITE_LINT_FAILED.to_owned()),
    );
    details.insert(
        "violations".to_owned(),
        serde_json::to_value(&report.violations).unwrap_or_else(|_| Value::Array(Vec::new())),
    );
    SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: "write failed lint checks".to_owned(),
        details: Some(details),
    }
}

fn collect_json_strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(s) => out.push(s.as_str()),
        Value::Array(items) => {
            for item in items {
                collect_json_strings(item, out);
            }
        }
        Value::Object(map) => {
            for value in map.values() {
                collect_json_strings(value, out);
            }
        }
        _ => {}
    }
}

fn knowledge_searchable_text(record: &KnowledgeEntryRecord) -> String {
    let mut parts = Vec::new();
    parts.push(record.canonical_name.as_str());
    if let Some(body) = record.body.as_ref() {
        if let Some(summary) = body.summary.as_deref() {
            parts.push(summary);
        }
        if let Some(tags) = body.tags.as_ref() {
            for tag in tags {
                parts.push(tag.as_str());
            }
        }
        if let Some(attrs) = body.attributes.as_ref() {
            collect_json_strings(attrs, &mut parts);
        }
    }
    parts.join(" ")
}

/// Deterministically rank admitted knowledge entries using `MindCore` 0.6.2's
/// CJK+ASCII tokenizer and BM25 formula (`k1 = 1.2`, `b = 0.75`), breaking ties
/// by `entry_id ASC`. Empty queries sort strictly by `entry_id ASC`.
// BM25 converts bounded KB document counts and token lengths to f64 well within 53-bit precision.
#[allow(clippy::cast_precision_loss)]
fn rank_knowledge_records_lexically(
    mut entries: Vec<(KnowledgeEntryRecord, SpokeKnowledgeEntry)>,
    query: &str,
) -> Vec<(KnowledgeEntryRecord, SpokeKnowledgeEntry)> {
    if query.trim().is_empty() || entries.is_empty() {
        entries.sort_by(|a, b| a.0.entry_id.cmp(&b.0.entry_id));
        return entries;
    }
    let mut terms = query_terms(query);
    terms.truncate(MAX_QUERY_TERMS);
    if terms.is_empty() {
        entries.sort_by(|a, b| a.0.entry_id.cmp(&b.0.entry_id));
        return entries;
    }
    let documents: Vec<Vec<String>> = entries
        .iter()
        .map(|(record, _)| tokenize(&knowledge_searchable_text(record)))
        .collect();
    let count = documents.len() as f64;
    let total_len: f64 = documents.iter().map(|doc| doc.len() as f64).sum();
    let average = total_len / count;
    let mut scores = vec![0.0_f64; documents.len()];
    if average > 0.0 {
        for term in &terms {
            let matching = documents.iter().filter(|doc| doc.contains(term)).count() as f64;
            let idf = ((count - matching + 0.5) / (matching + 0.5)).ln_1p();
            for (index, document) in documents.iter().enumerate() {
                let frequency = document.iter().filter(|token| *token == term).count() as f64;
                if frequency == 0.0 {
                    continue;
                }
                let length = document.len() as f64;
                let denominator =
                    BM25_K1.mul_add(BM25_B.mul_add(length / average, 1.0 - BM25_B), frequency);
                scores[index] += idf * frequency * (BM25_K1 + 1.0) / denominator;
            }
        }
    }
    let mut indexed: Vec<(f64, (KnowledgeEntryRecord, SpokeKnowledgeEntry))> =
        scores.into_iter().zip(entries).collect();
    indexed.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1 .0.entry_id.cmp(&b.1 .0.entry_id))
    });
    indexed.into_iter().map(|(_, entry)| entry).collect()
}

fn scope_fingerprint(scope: &KnowledgeReadScope) -> Value {
    let policy = match scope.policy() {
        KnowledgeReadPolicy::ActorView => "actor_view",
        KnowledgeReadPolicy::CreatorManagement => "creator_management",
    };
    let mut holders: Vec<&str> = scope
        .authorized_holders()
        .iter()
        .map(String::as_str)
        .collect();
    holders.sort_unstable();
    let mut containers: Vec<(&str, &str)> = scope
        .containers()
        .iter()
        .map(|container| (container.kind(), container.id()))
        .collect();
    containers.sort_unstable();
    serde_json::json!({
        "policy": policy,
        "holder_entry_id": scope.holder_entry_id(),
        "authorized_holders": holders,
        "containers": containers,
    })
}

fn is_spec_entry(record: &KnowledgeEntryRecord, spoke: &SpokeKnowledgeEntry) -> bool {
    spoke.entry_type == "spec" || record.entry_id.starts_with("spec.")
}

async fn compute_scoped_snapshot(
    tx: &mut Transaction<'_, Sqlite>,
    adapter: &MemoryAdapter,
    principal: &Principal,
    space_id: &str,
    scope: &KnowledgeReadScope,
    exclude_carrier_id: Option<&str>,
) -> Result<
    (
        String,
        u64,
        Vec<(KnowledgeEntryRecord, SpokeKnowledgeEntry)>,
    ),
    SpiError,
> {
    adapter
        .require_space_grants(tx, principal, space_id, &["knowledge_read"])
        .await?;
    let admitted = list_scoped_knowledge_entries_in_tx(tx, scope, None)
        .await
        .map_err(|error| {
            internal(format!(
                "scoped knowledge entries could not be read: {error}"
            ))
        })?;
    let grant_revisions = list_caller_grant_revisions_in_tx(tx, space_id, principal_id(principal))
        .await
        .map_err(|error| internal(format!("caller grant revisions could not be read: {error}")))?;

    let mut admitted_fingerprint = Vec::with_capacity(admitted.len());
    let mut packable = Vec::with_capacity(admitted.len());
    let mut admitted_max_rev = 0u64;
    for record in admitted {
        let rev = record.revision.unwrap_or(0);
        admitted_max_rev = admitted_max_rev.max(rev);
        let body_digest = match record.body.as_ref() {
            Some(body) => {
                let body_val = serde_json::to_value(body).map_err(|error| {
                    internal(format!("knowledge body could not be converted: {error}"))
                })?;
                match spoke_operations::jcs_sha256_hex(&body_val) {
                    SpokeResult::Ok(hex) => hex,
                    SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
                }
            }
            None => String::new(),
        };
        admitted_fingerprint.push(serde_json::json!({
            "entry_id": record.entry_id,
            "revision": rev,
            "updated_at": record.updated_at.as_deref().unwrap_or(""),
            "body_digest": body_digest,
        }));
        let spoke = knowledge_record_to_spoke(&record);
        if exclude_carrier_id == Some(record.entry_id.as_str()) || is_spec_entry(&record, &spoke) {
            continue;
        }
        packable.push((record, spoke));
    }

    let payload = serde_json::json!({
        "space_id": space_id,
        "scope": scope_fingerprint(scope),
        "entries": admitted_fingerprint,
        "grants": grant_revisions,
    });
    let full_digest = match spoke_operations::jcs_sha256_hex(&payload) {
        SpokeResult::Ok(hex) => hex,
        SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
    };
    let digest: String = full_digest.chars().take(32).collect();
    Ok((digest, admitted_max_rev, packable))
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

/// `MindCore`'s subject withholding refusal: terminal `INTERNAL_ERROR`
/// carrying only `reason = UNRECONCILED` and the subject id.
fn unreconciled(subject_id: &str) -> SpiError {
    let mut details = Map::new();
    details.insert(
        "reason".to_owned(),
        Value::String("UNRECONCILED".to_owned()),
    );
    details.insert(
        "subject_id".to_owned(),
        Value::String(subject_id.to_owned()),
    );
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "subject content is withheld until its durable intents settle".to_owned(),
        details: Some(details),
    })
}

/// `MindCore`'s space-level withholding refusal: terminal `INTERNAL_ERROR`
/// carrying only `reason = UNRECONCILED` and the space id.
fn unreconciled_space(space_id: &str) -> SpiError {
    let mut details = Map::new();
    details.insert(
        "reason".to_owned(),
        Value::String("UNRECONCILED".to_owned()),
    );
    details.insert("space_id".to_owned(), Value::String(space_id.to_owned()));
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "space content is withheld until its durable intents settle".to_owned(),
        details: Some(details),
    })
}

/// Refuse while an unsettled `memory_journal` intent exists for the subject, or
/// for the whole space when no subject is named, on the caller's transaction.
async fn withhold_if_unsettled(
    tx: &mut Transaction<'_, Sqlite>,
    space_id: &str,
    subject_id: Option<&str>,
) -> Result<(), SpiError> {
    let unsettled = has_unsettled_memory_journal_in_tx(tx, space_id, subject_id)
        .await
        .map_err(|error| {
            internal(subject_id.map_or_else(
                || {
                    format!(
                        "memory journal withhold for space {space_id} could not be read: {error}"
                    )
                },
                |subject_id| {
                    format!(
                        "memory journal withhold for subject {subject_id} could not be read: {error}"
                    )
                },
            ))
        })?;
    if unsettled {
        return Err(subject_id.map_or_else(|| unreconciled_space(space_id), unreconciled));
    }
    Ok(())
}

fn no_lent_transaction() -> SpiError {
    internal("no caller transaction is lent to this workflow binding".to_owned())
}

fn validate_carrier_holder(holder: &CognitionReference) -> Result<(), SpiError> {
    if holder.kind == CognitionReferenceKind::KnowledgeEntry
        && holder.namespace.as_str() == CARRIER_NAMESPACE
    {
        return Ok(());
    }
    Err(SpiError::InvalidInput(format!(
        "holder {}:{}:{} is not a carrier knowledge_entry:{CARRIER_NAMESPACE}",
        holder.kind,
        holder.namespace.as_str(),
        holder.id.as_str()
    )))
}

/// Require the carrier row to be present, live, world-owned and keyed by
/// `holder_id`, returning its world id for the world-scoped CAS predicate.
fn bind_carrier(
    record: Option<KnowledgeEntryRecord>,
    holder_id: &str,
) -> Result<(KnowledgeEntryRecord, String), SpiError> {
    let Some(record) = record else {
        return Err(SpiError::Settlement(SpokeReject {
            code: SpokeRejectCode::KnowledgeEntryNotFound,
            message: format!("no carrier knowledge entry {holder_id}"),
            details: None,
        }));
    };
    if record.entry_id != holder_id {
        return Err(internal(format!(
            "carrier {} does not match holder {holder_id}",
            record.entry_id
        )));
    }
    if matches!(record.status.as_str(), "deleted" | "merged" | "deprecated") {
        return Err(SpiError::InvalidInput(format!(
            "carrier {holder_id} is {}, not a live knowledge entry",
            record.status
        )));
    }
    let world_id = match &record.owner {
        KnowledgeOwnerRef::World(world_id) => world_id.clone(),
        _ => {
            return Err(internal(format!(
                "carrier {holder_id} is not a world-owned knowledge entry"
            )))
        }
    };
    Ok((record, world_id))
}

async fn read_carrier(
    tx: &mut Transaction<'_, Sqlite>,
    entry_id: &str,
) -> Result<KnowledgeEntryRecord, SpiError> {
    get_knowledge_entry_in_tx(tx, entry_id)
        .await
        .map_err(|error| match error {
            nexus_knowledge::world_kb::store::KbStoreError::NotFound(_) => {
                SpiError::Settlement(SpokeReject {
                    code: SpokeRejectCode::KnowledgeEntryNotFound,
                    message: format!("no carrier knowledge entry {entry_id}"),
                    details: None,
                })
            }
            other => internal(format!(
                "carrier knowledge entry {entry_id} could not be read: {other}"
            )),
        })
}

fn append_prior_shape(modules: Option<&Value>) -> i64 {
    let Some(modules) = modules.and_then(Value::as_object) else {
        return 1;
    };
    match modules.get("cognition") {
        None => 3,
        Some(Value::Object(module)) if module.contains_key("records") => 0,
        Some(_) => 2,
    }
}

fn principal_id(principal: &Principal) -> &str {
    principal.principal_id.as_str()
}

fn render<T: Serialize>(request: &T, operation: &str) -> Result<Value, SpiError> {
    serde_json::to_value(request).map_err(|error| {
        internal(format!(
            "{operation} request could not be rendered: {error}"
        ))
    })
}

fn capture_candidate_ids(body: &Value) -> Result<Vec<String>, SpiError> {
    let ids = body
        .pointer("/result/candidate_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| internal("memory.capture carries no candidate_ids".to_owned()))?;
    ids.iter()
        .map(|id| {
            id.as_str()
                .map(str::to_owned)
                .ok_or_else(|| internal("a captured candidate id is not a string".to_owned()))
        })
        .collect()
}

async fn capture_receipt(
    tx: &mut Transaction<'_, Sqlite>,
    principal: &Principal,
    request: &MemoryCaptureRequest,
) -> Result<ReviewReceiptIr, SpiError> {
    let key = ReceiptKey {
        space: SpaceId::new(request.space_id.to_string()),
        requester: CallerId::new(principal_id(principal).to_owned()),
        operation: "memory.capture".to_owned(),
        idempotency_key: request.idempotency_key.to_string(),
    };
    match SqliteMemoryRepository.review_receipt(tx, &key).await {
        Ok(Some(ReceiptRead::Retained(receipt))) => Ok(*receipt),
        Ok(_) => Err(internal(
            "the capture transaction wrote no retained receipt".to_owned(),
        )),
        Err(error) => Err(internal(format!(
            "capture receipt could not be read: {error}"
        ))),
    }
}

async fn absorb_decision(
    tx: &mut Transaction<'_, Sqlite>,
    space_id: &str,
    subject_id: &str,
    receipt_id: &str,
    requester: &str,
    idempotency_key: &str,
    capture_candidates: &[String],
) -> Result<Option<Vec<String>>, SpiError> {
    let Some(row) = get_absorb_decision_in_tx(tx, receipt_id)
        .await
        .map_err(|error| {
            internal(format!(
                "absorb decision {receipt_id} could not be read: {error}"
            ))
        })?
    else {
        return Ok(None);
    };
    let pending: Vec<String> =
        serde_json::from_str(&row.pending_candidate_ids_json).map_err(|error| {
            internal(format!(
                "absorb decision {receipt_id} is malformed: {error}"
            ))
        })?;
    let mut held = capture_candidates.iter();
    if row.space_id != space_id
        || row.subject_id != subject_id
        || row.requester_principal_id != requester
        || row.idempotency_key != idempotency_key
        || pending.is_empty()
        || !pending
            .iter()
            .all(|id| held.any(|candidate| candidate == id))
    {
        return Err(internal(format!(
            "absorb decision {receipt_id} is malformed"
        )));
    }
    Ok(Some(pending))
}

async fn replayed_lifecycle(
    tx: &mut Transaction<'_, Sqlite>,
    space_id: &str,
    candidate_id: &str,
) -> Result<CandidateLifecycle, SpiError> {
    let space = SpaceId::new(space_id.to_owned());
    let candidate = SqliteMemoryRepository
        .candidate(tx, &space, candidate_id)
        .await
        .map_err(|error| {
            internal(format!(
                "candidate {candidate_id} could not be read: {error}"
            ))
        })?
        .ok_or_else(|| {
            internal(format!(
                "the capture receipt names absent candidate {candidate_id}"
            ))
        })?;
    Ok(match candidate.state {
        CandidateState::Pending { .. } => CandidateLifecycle::Pending,
        CandidateState::Consumed { .. } => CandidateLifecycle::Consumed,
    })
}

fn journal_pending(stage: SpokeResult<MemoryStage>) -> Result<String, SpiError> {
    match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => Ok(receipt_id),
        SpokeResult::Ok(other) => Err(internal(format!(
            "expected a journaled stage, got {other:?}"
        ))),
        SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
    }
}

async fn staged_intent(
    tx: &mut Transaction<'_, Sqlite>,
    receipt_id: &str,
    space_id: &str,
) -> Result<MemoryJournalRow, SpiError> {
    let intent = SqliteMemoryRepository
        .journal_by_receipt(tx, receipt_id)
        .await
        .map_err(|error| {
            internal(format!(
                "journal intent {receipt_id} could not be read: {error}"
            ))
        })?
        .ok_or_else(|| internal(format!("receipt {receipt_id} has no journaled intent")))?;
    if intent.space_id.as_str() != space_id {
        return Err(internal(format!(
            "journal intent {receipt_id} belongs to another space"
        )));
    }
    Ok(intent)
}

fn result_record_ids(result: Option<&Value>) -> Vec<&str> {
    let Some(result) = result else {
        return Vec::new();
    };
    result
        .get("record_ids")
        .and_then(Value::as_array)
        .map_or_else(
            || {
                result
                    .get("record_id")
                    .and_then(Value::as_str)
                    .into_iter()
                    .collect()
            },
            |ids| ids.iter().filter_map(Value::as_str).collect(),
        )
}

async fn staged_revisions(
    tx: &mut Transaction<'_, Sqlite>,
    intent: &MemoryJournalRow,
) -> Result<Vec<SettledRevision>, SpiError> {
    let mut settled = Vec::new();
    for record_id in result_record_ids(intent.result.as_ref()) {
        let Some(record) = SqliteMemoryRepository
            .record(tx, &intent.space_id, record_id)
            .await
            .map_err(|error| {
                internal(format!(
                    "staged record {record_id} could not be read: {error}"
                ))
            })?
        else {
            continue;
        };
        let Some(revision) = record.revision.as_u64() else {
            return Err(internal(format!(
                "staged record {record_id} carries no integer revision"
            )));
        };
        settled.push(SettledRevision {
            record_id: record_id.to_owned(),
            revision,
        });
    }
    Ok(settled)
}

fn selection(scope: &PlacementScope) -> Value {
    match scope {
        PlacementScope::Shared => serde_json::json!({ "mode": "shared_only" }),
        PlacementScope::Context(context_id) => serde_json::json!({
            "mode": "selected_contexts",
            "context_ids": [context_id],
            "include_shared": true,
        }),
    }
}
