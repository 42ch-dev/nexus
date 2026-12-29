//! Nexus-owned `WorkflowBinding` over `MindCore` 0.5.0 settlement workflows.
//!
//! The binding holds no connection pool and never opens, finishes or aborts a
//! transaction. The caller opens its own write transaction on the guarded
//! workspace pool, lends that transaction for the workflow call, and keeps its
//! completion boundary. Every recall leg runs on the lent transaction through
//! the inherent methods; the `WorkflowBinding` implementation reads the lent
//! transaction from the binding's slot so the workflow engine drives the same
//! legs.

#![cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]

use std::sync::Arc;

use async_trait::async_trait;
use nexus_creator_memory::journal::EffectPublisher;
use nexus_creator_memory::workflows::{
    append_cognition_record, carrier_record_violation, carrier_records, page_fact, vectors,
    AbsorbSnapshot, CallerId, CandidateLifecycle, CandidateState, CaptureOutcome,
    CapturedCandidate, CitedRecord, CognitionReference, CognitionReferenceKind, DeliberateSnapshot,
    EmbeddingIdentity, KnowledgePack, KnowledgePin, KnowledgeReadPlan, MemoryAdapter,
    MemoryCandidate, MemoryCandidatesDismissRequest, MemoryCandidatesReviewRequest,
    MemoryCaptureRequest, MemoryJournalRow, MemoryRecallRequest, MemoryRecordsUpdateRequest,
    MemoryRepository, MemoryStage, PageFact, PageVector, PageVectors, PlacementScope, Principal,
    RecallSnapshot, ReceiptKey, ReceiptRead, ReceiptState, RecordFill, RetainedRecord,
    ReviewReceiptIr, SettledRecord, SettledRevision, SnapshotFact, SpaceId, SpiError,
    SqliteMemoryRepository, WorkflowBinding, CARRIER_NAMESPACE,
};
use nexus_knowledge::world_kb::knowledge_entry::{KnowledgeEntryRecord, KnowledgeOwnerRef};
use nexus_local_db::kb_store::{
    cas_update_key_block_fields, get_knowledge_entry_in_tx, CasKeyBlockFieldUpdate,
};
use nexus_local_db::LocalDbError;
use nexus_spoke_adapter::conversion::{knowledge_record_to_spoke, spoke_to_knowledge_record};
use serde::Serialize;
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
                lent: Mutex::new(None),
                staged: std::sync::Mutex::new(Vec::new()),
            }),
        }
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
        _knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        let records = self.authorized_page(tx, principal, request).await?;
        if page_fact(&records) != expected.0 {
            return Err(revision_conflict(
                "the authorized page moved while provider work ran; retry the recall",
            ));
        }
        let knowledge = release_knowledge(expected)?;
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
        let existing: Option<(String, String, String, String, String)> = sqlx::query_as(
            "SELECT space_id, subject_id, requester_principal_id, idempotency_key, \
             pending_candidate_ids_json FROM memory_absorb_decisions WHERE receipt_id = ?",
        )
        .bind(&receipt.receipt_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| {
            internal(format!(
                "absorb decision {} could not be read: {error}",
                receipt.receipt_id
            ))
        })?;
        if let Some((space, subject, stored_requester, key, ids)) = existing {
            if space != space_id
                || subject != subject_id
                || stored_requester != requester
                || key != idempotency_key
                || ids != pending_json
            {
                return Err(internal(format!(
                    "capture receipt {} holds an inconsistent absorb decision",
                    receipt.receipt_id
                )));
            }
        } else {
            let now = timestamp();
            sqlx::query(
                "INSERT INTO memory_absorb_decisions \
                 (receipt_id, space_id, subject_id, requester_principal_id, \
                  idempotency_key, pending_candidate_ids_json, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&receipt.receipt_id)
            .bind(&space_id)
            .bind(&subject_id)
            .bind(&requester)
            .bind(&idempotency_key)
            .bind(&pending_json)
            .bind(&now)
            .bind(&now)
            .execute(&mut **tx)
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
        let pending: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM memory_journal \
             WHERE receipt_id = ? AND space_id = ? AND state = 'pending' LIMIT 1",
        )
        .bind(&intent.receipt_id)
        .bind(&intent.space_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| {
            internal(format!(
                "staged intent {} could not be verified: {error}",
                intent.receipt_id
            ))
        })?;
        if pending.is_none() {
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
        let (record, _) = bind_carrier(record, holder.id.as_str())?;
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
        let (stored, world_id) = bind_carrier(stored, carrier_id)?;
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
    let head: Option<i64> = sqlx::query_scalar(
        "SELECT head_seq FROM cognition_carrier_heads WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(carrier_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| {
        internal(format!(
            "carrier head {carrier_id} could not be read: {error}"
        ))
    })?;
    let max_existing: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(append_seq) FROM cognition_records WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(carrier_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| {
        internal(format!(
            "carrier records {carrier_id} could not be read: {error}"
        ))
    })?;
    let append_seq = head
        .unwrap_or(0)
        .max(max_existing.unwrap_or(0))
        .saturating_add(1);
    let written = sqlx::query(
        "INSERT INTO cognition_records \
         (collection, entry_id, append_seq, record_id, payload, append_prior_shape) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(collection)
    .bind(carrier_id)
    .bind(append_seq)
    .bind(record_id)
    .bind(payload)
    .bind(prior_shape)
    .execute(&mut **tx)
    .await;
    match written {
        Ok(_) => {}
        Err(sqlx::Error::Database(db_err)) if db_err.is_unique_violation() => {
            return Err(SpiError::InvalidInput(format!(
                "record_id {record_id} already exists in the carrier"
            )))
        }
        Err(error) => {
            return Err(internal(format!(
                "cognition record could not be written: {error}"
            )))
        }
    }
    sqlx::query(
        "INSERT INTO cognition_carrier_heads (collection, entry_id, head_seq) \
         VALUES (?, ?, ?) \
         ON CONFLICT(collection, entry_id) DO UPDATE SET head_seq = excluded.head_seq",
    )
    .bind(collection)
    .bind(carrier_id)
    .bind(append_seq)
    .execute(&mut **tx)
    .await
    .map_err(|error| {
        internal(format!(
            "carrier head {carrier_id} could not be written: {error}"
        ))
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
    let unsettled: Option<i64> = match subject_id {
        Some(subject_id) => sqlx::query_scalar(
            "SELECT 1 FROM memory_journal \
             WHERE space_id = ? AND subject_id = ? AND state <> 'applied' LIMIT 1",
        )
        .bind(space_id)
        .bind(subject_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| {
            internal(format!(
                "memory journal withhold for subject {subject_id} could not be read: {error}"
            ))
        })?,
        None => sqlx::query_scalar(
            "SELECT 1 FROM memory_journal \
             WHERE space_id = ? AND state <> 'applied' LIMIT 1",
        )
        .bind(space_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| {
            internal(format!(
                "memory journal withhold for space {space_id} could not be read: {error}"
            ))
        })?,
    };
    if unsettled.is_some() {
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

/// Require the carrier row to be live, world-owned and keyed by `holder_id`,
/// returning its world id for the world-scoped CAS predicate.
fn bind_carrier(
    record: KnowledgeEntryRecord,
    holder_id: &str,
) -> Result<(KnowledgeEntryRecord, String), SpiError> {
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

fn timestamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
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
    let row: Option<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT space_id, subject_id, requester_principal_id, idempotency_key, \
         pending_candidate_ids_json FROM memory_absorb_decisions WHERE receipt_id = ?",
    )
    .bind(receipt_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| {
        internal(format!(
            "absorb decision {receipt_id} could not be read: {error}"
        ))
    })?;
    let Some((row_space, row_subject, row_requester, row_key, json)) = row else {
        return Ok(None);
    };
    let pending: Vec<String> = serde_json::from_str(&json).map_err(|error| {
        internal(format!(
            "absorb decision {receipt_id} is malformed: {error}"
        ))
    })?;
    let mut held = capture_candidates.iter();
    if row_space != space_id
        || row_subject != subject_id
        || row_requester != requester
        || row_key != idempotency_key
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
