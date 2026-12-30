//! Production per-leg short-transaction settlement driver over [`NexusWorkflowBinding`].
//!
//! Splits every [`WorkflowBinding`] leg into its own short SQLite transaction on
//! the existing guarded workspace pool: deferred read transactions for read and
//! snapshot legs, and short `BEGIN IMMEDIATE` transactions strictly for write
//! legs. Zero SQLite transactions are held across embedder, reasoner, policy,
//! or file-publication I/O.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nexus_creator_memory::mindcore::MindcoreMemoryPort;
use nexus_creator_memory::workflows::{
    AbsorbSnapshot, CitedRecord, CognitionReference, DeliberateSnapshot, EmbeddingIdentity,
    KnowledgePack, KnowledgeReadPlan, MemoryCandidatesDismissRequest,
    MemoryCandidatesReviewRequest, MemoryCaptureRequest, MemoryRecallRequest,
    MemoryRecordsUpdateRequest, MindFrame, NexusEmbeddingIdentity, PageFact, PageVectors,
    Principal, RecallSnapshot, RecordFill, SettledRecord, SettledRevision, SnapshotFact, SpiError,
    SpiMindWorkflows, WorkflowBinding, WRITE_LINT_FAILED,
};
use nexus_knowledge::world_kb::store::KnowledgeReadScope;
use nexus_local_db::memory_workflows_store::memory_journal_is_pending_in_tx;
use serde_json::Value;
use spoke_operations::{SpokeReject, SpokeRejectCode};
use sqlx::{Sqlite, Transaction};

use crate::error::{CoreError, CoreResult};
use crate::memory_workflows::NexusWorkflowBinding;
use crate::service::{CoreAccess, CoreService};

/// Production [`WorkflowBinding`] executing each workflow leg in its own short
/// SQLite transaction on the existing guarded workspace pool.
#[derive(Clone)]
pub struct PerLegWorkflowBinding {
    core: CoreService,
    binding: NexusWorkflowBinding,
    /// Serializes only staged-intent push+drain on `tx1` so concurrent absorb
    /// settlements sharing a clone never steal each other's intents. Never held
    /// across `tx1.commit()`, publisher I/O, or provider calls.
    stage_lock: Arc<tokio::sync::Mutex<()>>,
}

impl PerLegWorkflowBinding {
    /// Wrap a [`NexusWorkflowBinding`] over a [`CoreService`]'s existing
    /// guarded workspace pool, active-context checks, and pinned
    /// [`MindcoreMemoryPort`].
    #[must_use]
    pub fn new(core: CoreService, binding: NexusWorkflowBinding) -> Self {
        Self {
            core,
            binding,
            stage_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// The underlying pool-free [`NexusWorkflowBinding`].
    #[must_use]
    pub const fn binding(&self) -> &NexusWorkflowBinding {
        &self.binding
    }

    fn verify_active_context(&self) -> Result<(), SpiError> {
        self.core.ensure_open().map_err(map_core_context_error)?;
        self.core
            .verify_selected_context()
            .map_err(map_core_context_error)?;
        Ok(())
    }

    async fn prepare_leg(&self) -> Result<Arc<MindcoreMemoryPort>, SpiError> {
        self.verify_active_context()?;
        let port = self.core.memory_port().map_err(map_core_context_error)?;
        port.run_recovery_if_needed().await;
        Ok(port)
    }

    async fn begin_read(&self) -> Result<Transaction<'_, Sqlite>, SpiError> {
        self.core
            .inner
            .pool
            .begin()
            .await
            .map_err(|error| internal(format!("failed to begin read transaction: {error}")))
    }

    async fn begin_write(&self) -> Result<Transaction<'_, Sqlite>, SpiError> {
        if self.core.inner.access == CoreAccess::ReadOnly {
            return Err(not_authorized(
                "memory settlement write refused on read-only core access".to_owned(),
            ));
        }
        nexus_local_db::begin_immediate(&self.core.inner.pool)
            .await
            .map_err(|error| internal(format!("failed to begin write transaction: {error}")))
    }

    async fn publish_and_settle_intents(
        &self,
        port: &MindcoreMemoryPort,
        intents: Vec<crate::memory_workflows::StagedIntent>,
    ) -> Result<(), SpiError> {
        let publisher = port.publisher();
        for intent in intents {
            let result: Result<(), SpiError> = async {
                let pending = {
                    let mut read_tx = self.begin_read().await?;
                    let is_pending = memory_journal_is_pending_in_tx(
                        &mut read_tx,
                        &intent.receipt_id,
                        &intent.space_id,
                    )
                    .await
                    .map_err(|error| {
                        internal(format!(
                            "staged intent {} could not be verified: {error}",
                            intent.receipt_id
                        ))
                    })?;
                    let _ = read_tx.rollback().await;
                    is_pending
                };
                if !pending {
                    return Ok(());
                }
                // Zero SQLite transaction open during file publication I/O.
                publisher
                    .publish(&intent.receipt_id, &intent.targets)
                    .await
                    .map_err(|error| {
                        internal(format!("memory file publication failed: {error}"))
                    })?;
                let mut tx2 = self.begin_write().await?;
                self.binding
                    .settle_staged(&mut tx2, &intent.space_id, &intent.receipt_id)
                    .await?;
                commit_tx(tx2).await?;
                Ok(())
            }
            .await;
            if let Err(error) = result {
                port.mark_recovery_needed();
                return Err(error);
            }
        }
        Ok(())
    }
}

#[async_trait]
impl WorkflowBinding for PerLegWorkflowBinding {
    async fn recall_snapshot(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        self.prepare_leg().await?;
        let mut tx = self.begin_read().await?;
        let outcome = self
            .binding
            .recall_snapshot(&mut tx, principal, request, plan)
            .await;
        let _ = tx.rollback().await;
        outcome
    }

    async fn recall_vectors(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        identity: &EmbeddingIdentity,
        expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        self.prepare_leg().await?;
        let mut tx = self.begin_read().await?;
        let outcome = self
            .binding
            .recall_vectors(&mut tx, principal, request, identity, expected)
            .await;
        let _ = tx.rollback().await;
        outcome
    }

    async fn capture(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
    ) -> Result<nexus_creator_memory::workflows::CaptureOutcome, SpiError> {
        self.prepare_leg().await?;
        let mut tx = self.begin_write().await?;
        let outcome = self
            .binding
            .capture(&mut tx, principal, request, body)
            .await?;
        commit_tx(tx).await?;
        Ok(outcome)
    }

    async fn record_absorb_pending(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
        pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        self.prepare_leg().await?;
        let mut tx = self.begin_write().await?;
        self.binding
            .record_absorb_pending(&mut tx, principal, request, body, pending_candidate_ids)
            .await?;
        commit_tx(tx).await
    }

    async fn absorb_snapshot(
        &self,
        principal: &Principal,
        space_id: &str,
        candidate_id: &str,
        max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        self.prepare_leg().await?;
        let mut tx = self.begin_read().await?;
        let outcome = self
            .binding
            .absorb_snapshot(&mut tx, principal, space_id, candidate_id, max_items)
            .await;
        let _ = tx.rollback().await;
        outcome
    }

    async fn review_candidate(
        &self,
        principal: &Principal,
        request: &MemoryCandidatesReviewRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let port = self.prepare_leg().await?;
        let (settled, intents) = {
            let mut tx1 = self.begin_write().await?;
            let (result, intents) = {
                let _guard = self.stage_lock.lock().await;
                let res = self
                    .binding
                    .review_candidate(&mut tx1, principal, request, cited)
                    .await;
                let drained = self.binding.take_staged_intents();
                (res, drained)
            };
            let settled = match result {
                Ok(settled) => settled,
                Err(error) => {
                    let _ = tx1.rollback().await;
                    return Err(error);
                }
            };
            commit_tx(tx1).await?;
            (settled, intents)
        };
        self.publish_and_settle_intents(&port, intents).await?;
        Ok(settled)
    }

    async fn update_candidate(
        &self,
        principal: &Principal,
        space_id: &str,
        update: &MemoryRecordsUpdateRequest,
        dismiss: &MemoryCandidatesDismissRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let port = self.prepare_leg().await?;
        let (settled, intents) = {
            let mut tx1 = self.begin_write().await?;
            let (result, intents) = {
                let _guard = self.stage_lock.lock().await;
                let res = self
                    .binding
                    .update_candidate(&mut tx1, principal, space_id, update, dismiss, cited)
                    .await;
                let drained = self.binding.take_staged_intents();
                (res, drained)
            };
            let settled = match result {
                Ok(settled) => settled,
                Err(error) => {
                    let _ = tx1.rollback().await;
                    return Err(error);
                }
            };
            commit_tx(tx1).await?;
            (settled, intents)
        };
        self.publish_and_settle_intents(&port, intents).await?;
        Ok(settled)
    }

    async fn recorded_update(
        &self,
        principal: &Principal,
        space_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        self.prepare_leg().await?;
        let mut tx = self.begin_read().await?;
        let outcome = self
            .binding
            .recorded_update(&mut tx, principal, space_id, idempotency_key)
            .await;
        let _ = tx.rollback().await;
        outcome
    }

    async fn settled_record(
        &self,
        principal: &Principal,
        space_id: &str,
        record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        self.prepare_leg().await?;
        let mut tx = self.begin_read().await?;
        let outcome = self
            .binding
            .settled_record(&mut tx, principal, space_id, record_id)
            .await;
        let _ = tx.rollback().await;
        outcome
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
        self.prepare_leg().await?;
        if fills.is_empty() {
            let mut tx = self.begin_read().await?;
            let outcome = self
                .binding
                .settle_recall(
                    &mut tx,
                    principal,
                    request,
                    identity,
                    expected,
                    fills,
                    plan,
                    knowledge_budget,
                )
                .await;
            let _ = tx.rollback().await;
            return outcome;
        }
        let mut tx = self.begin_write().await?;
        let pack = self
            .binding
            .settle_recall(
                &mut tx,
                principal,
                request,
                identity,
                expected,
                fills,
                plan,
                knowledge_budget,
            )
            .await?;
        commit_tx(tx).await?;
        Ok(pack)
    }

    async fn fill_record_vectors(
        &self,
        principal: &Principal,
        space_id: &str,
        identity: &EmbeddingIdentity,
        fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        self.prepare_leg().await?;
        let mut tx = self.begin_write().await?;
        self.binding
            .fill_record_vectors(&mut tx, principal, space_id, identity, fills)
            .await?;
        commit_tx(tx).await
    }

    async fn deliberate_snapshot(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: Option<&str>,
        holder: &CognitionReference,
        max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        self.prepare_leg().await?;
        let mut tx = self.begin_read().await?;
        let outcome = self
            .binding
            .deliberate_snapshot(&mut tx, principal, space_id, subject_id, holder, max_items)
            .await;
        let _ = tx.rollback().await;
        outcome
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
        deadline: Instant,
    ) -> Result<u64, SpiError> {
        self.prepare_leg().await?;
        if self.core.inner.access == CoreAccess::ReadOnly {
            return Err(not_authorized(
                "cognition commit refused on read-only core access".to_owned(),
            ));
        }
        if Instant::now() >= deadline {
            return Err(SpiError::DeadlineExceeded);
        }
        let mut tx = self.begin_write().await?;
        let revision = self
            .binding
            .append_cognition_checked(
                &mut tx,
                principal,
                space_id,
                subject_id,
                holder,
                expected_carrier_revision,
                record,
                cited,
                self.binding.knowledge_scope(),
                deadline,
            )
            .await?;
        commit_tx(tx).await?;
        Ok(revision)
    }
}

/// Cloneable production handle over a [`PerLegWorkflowBinding`].
#[derive(Clone)]
pub struct NexusSettlementDriver {
    per_leg: PerLegWorkflowBinding,
}

impl NexusSettlementDriver {
    /// Access the underlying pool-free [`NexusWorkflowBinding`].
    #[must_use]
    pub const fn binding(&self) -> &NexusWorkflowBinding {
        self.per_leg.binding()
    }

    /// Clone the [`PerLegWorkflowBinding`] driving per-leg short transactions.
    #[must_use]
    pub fn per_leg_binding(&self) -> PerLegWorkflowBinding {
        self.per_leg.clone()
    }

    /// Construct an [`SpiMindWorkflows`] engine over this per-leg binding.
    #[must_use]
    pub fn workflows(&self) -> SpiMindWorkflows {
        SpiMindWorkflows::new(self.per_leg.clone())
    }
}

/// Request payload for [`CoreService::cognition_append`].
#[derive(Debug, Clone)]
pub struct CognitionAppendRequest {
    pub space_id: String,
    pub subject_id: Option<String>,
    pub holder: CognitionReference,
    pub expected_carrier_revision: u64,
    pub record: Value,
    pub cited: Vec<CitedRecord>,
    pub knowledge_scope: Option<KnowledgeReadScope>,
    pub timeout: Duration,
}

/// Outcome returned by [`CoreService::cognition_append`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CognitionAppendOutcome {
    pub record_id: String,
    pub carrier_revision: u64,
}

/// Input parameters for [`CoreService::assemble_mind_frame`].
#[derive(Debug, Clone)]
pub struct MindFrameAssemblyInput {
    pub space_id: String,
    pub subject_id: Option<String>,
    pub memory_request: Option<MemoryRecallRequest>,
    pub query: String,
    pub knowledge_scope: KnowledgeReadScope,
    pub carrier_entry_id: Option<String>,
    pub budget: usize,
    pub min_reserve: usize,
}

impl CoreService {
    /// Construct a production per-leg short-transaction settlement driver over
    /// the existing guarded workspace pool and pinned [`MindcoreMemoryPort`].
    ///
    /// # Errors
    /// Returns [`CoreError::Closing`] after a close began or
    /// [`CoreError::AuthRequired`] when the active creator/workspace changed.
    pub fn settlement_driver(&self) -> CoreResult<NexusSettlementDriver> {
        self.ensure_open()?;
        self.verify_selected_context()?;
        self.memory_port()?;
        Ok(NexusSettlementDriver {
            per_leg: PerLegWorkflowBinding::new(self.clone(), NexusWorkflowBinding::new()),
        })
    }

    /// Construct a production per-leg short-transaction settlement driver bound
    /// to an admitted `kb_key_blocks` read scope.
    ///
    /// # Errors
    /// Returns [`CoreError::Closing`] after a close began or
    /// [`CoreError::AuthRequired`] when the active creator/workspace changed.
    pub fn settlement_driver_with_scope(
        &self,
        scope: KnowledgeReadScope,
        exclude_carrier_id: Option<String>,
    ) -> CoreResult<NexusSettlementDriver> {
        self.ensure_open()?;
        self.verify_selected_context()?;
        self.memory_port()?;
        Ok(NexusSettlementDriver {
            per_leg: PerLegWorkflowBinding::new(
                self.clone(),
                NexusWorkflowBinding::with_knowledge_scope(scope, exclude_carrier_id),
            ),
        })
    }

    /// Append one validated cognition record atomically inside a single short
    /// `BEGIN IMMEDIATE` transaction, enforcing Write Lint, live
    /// `basis.evidence` readability, `knowledge_write` space grant, unsettled
    /// journal withholding, and carrier revision CAS.
    ///
    /// # Errors
    /// Returns [`CoreError::Forbidden`] on read-only access,
    /// [`CoreError::ForbiddenReason`] on missing grants,
    /// [`CoreError::ActorInput`] on Write Lint or validation failures (never
    /// echoing secrets), [`CoreError::ActorConflict`] with `version_mismatch`
    /// on stale carrier revisions, or [`CoreError::NotFound`] / [`CoreError::Internal`].
    pub async fn cognition_append(
        &self,
        principal: &Principal,
        request: CognitionAppendRequest,
    ) -> CoreResult<CognitionAppendOutcome> {
        self.ensure_open()?;
        self.verify_selected_context()?;
        if self.inner.access == CoreAccess::ReadOnly {
            return Err(CoreError::Forbidden {
                resource: "cognition: read-only core access".to_owned(),
            });
        }
        self.memory_port()?.run_recovery_if_needed().await;
        let deadline = Instant::now() + request.timeout;
        if Instant::now() >= deadline {
            return Err(map_spi_error(SpiError::DeadlineExceeded));
        }
        let record_id = request
            .record
            .get("record_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let binding = NexusWorkflowBinding::new();
        let mut tx = nexus_local_db::begin_immediate(&self.inner.pool)
            .await
            .map_err(crate::error::local_db_err)?;
        let carrier_revision = binding
            .append_cognition_checked(
                &mut tx,
                principal,
                &request.space_id,
                request.subject_id.as_deref(),
                &request.holder,
                request.expected_carrier_revision,
                request.record,
                &request.cited,
                request.knowledge_scope.as_ref(),
                deadline,
            )
            .await
            .map_err(map_spi_error)?;
        tx.commit().await.map_err(|e| crate::error::db_err(&e))?;
        Ok(CognitionAppendOutcome {
            record_id,
            carrier_revision,
        })
    }

    /// Assemble a [`MindFrame`] over one short deferred read transaction with
    /// scoped `kb_key_blocks` `fact_knowledge`, optional carrier `cognition`,
    /// deterministic CJK+ASCII BM25 ranking, and honest OSS
    /// `RetrievalReadiness` (`vector: Unavailable`).
    ///
    /// # Errors
    /// Returns [`CoreError::Closing`] / [`CoreError::AuthRequired`] on
    /// lifecycle checks, or the mapped [`SpiError`] refusal.
    pub async fn assemble_mind_frame(
        &self,
        principal: &Principal,
        input: MindFrameAssemblyInput,
    ) -> CoreResult<MindFrame> {
        self.ensure_open()?;
        self.verify_selected_context()?;
        self.memory_port()?.run_recovery_if_needed().await;
        let binding = NexusWorkflowBinding::with_knowledge_scope(
            input.knowledge_scope.clone(),
            input.carrier_entry_id.clone(),
        );
        let mut tx = self
            .inner
            .pool
            .begin()
            .await
            .map_err(|e| crate::error::db_err(&e))?;
        let frame = binding
            .read_mind_frame_in_tx(
                &mut tx,
                principal,
                &input.space_id,
                input.subject_id.as_deref(),
                input.memory_request.as_ref(),
                &input.query,
                &input.knowledge_scope,
                input.carrier_entry_id.as_deref(),
                input.budget,
                input.min_reserve,
            )
            .await
            .map_err(map_spi_error)?;
        let _ = tx.rollback().await;
        Ok(frame)
    }

    /// Evict every cached vector row stored under a configured
    /// `nexus-embedding` identity inside a short `BEGIN IMMEDIATE` transaction,
    /// enforcing a live `review` grant on `space_id`.
    ///
    /// # Errors
    /// Returns [`CoreError::Forbidden`] on read-only access,
    /// [`CoreError::ForbiddenReason`] on empty principal or missing `review`
    /// grant, [`CoreError::ActorInput`] on unconfigured identity, or mapped
    /// storage error.
    pub async fn evict_embedding_identity(
        &self,
        principal: &Principal,
        space_id: &str,
        identity: &NexusEmbeddingIdentity,
    ) -> CoreResult<u64> {
        self.ensure_open()?;
        self.verify_selected_context()?;
        if self.inner.access == CoreAccess::ReadOnly {
            return Err(CoreError::Forbidden {
                resource: "memory vectors: read-only core access".to_owned(),
            });
        }
        if principal.principal_id.as_str().trim().is_empty() {
            return Err(CoreError::ForbiddenReason {
                resource: "memory vectors".to_owned(),
                reason: "principal_id is required".to_owned(),
            });
        }
        let binding = NexusWorkflowBinding::new();
        let mut tx = nexus_local_db::begin_immediate(&self.inner.pool)
            .await
            .map_err(crate::error::local_db_err)?;
        binding
            .require_space_grants(&mut tx, principal, space_id, &["review"])
            .await
            .map_err(map_spi_error)?;
        let deleted = binding
            .retire_nexus_embedding_identity(&mut tx, identity)
            .await
            .map_err(map_spi_error)?;
        tx.commit().await.map_err(|e| crate::error::db_err(&e))?;
        Ok(deleted)
    }

    /// Evict every cached vector row stored for `record_id` across all
    /// embedding identities inside a short `BEGIN IMMEDIATE` transaction,
    /// enforcing a live `review` grant on `space_id`.
    ///
    /// # Errors
    /// Returns [`CoreError::Forbidden`] on read-only access,
    /// [`CoreError::ForbiddenReason`] on empty principal or missing `review`
    /// grant, [`CoreError::ActorInput`] on empty `record_id`, or mapped
    /// storage error.
    pub async fn evict_record_vectors(
        &self,
        principal: &Principal,
        space_id: &str,
        record_id: &str,
    ) -> CoreResult<u64> {
        self.ensure_open()?;
        self.verify_selected_context()?;
        if self.inner.access == CoreAccess::ReadOnly {
            return Err(CoreError::Forbidden {
                resource: "memory vectors: read-only core access".to_owned(),
            });
        }
        if principal.principal_id.as_str().trim().is_empty() {
            return Err(CoreError::ForbiddenReason {
                resource: "memory vectors".to_owned(),
                reason: "principal_id is required".to_owned(),
            });
        }
        let binding = NexusWorkflowBinding::new();
        let mut tx = nexus_local_db::begin_immediate(&self.inner.pool)
            .await
            .map_err(crate::error::local_db_err)?;
        binding
            .require_space_grants(&mut tx, principal, space_id, &["review"])
            .await
            .map_err(map_spi_error)?;
        let deleted = binding
            .purge_record_vectors(&mut tx, record_id)
            .await
            .map_err(map_spi_error)?;
        tx.commit().await.map_err(|e| crate::error::db_err(&e))?;
        Ok(deleted)
    }
}

async fn commit_tx(tx: Transaction<'_, Sqlite>) -> Result<(), SpiError> {
    tx.commit()
        .await
        .map_err(|error| internal(format!("failed to commit transaction: {error}")))
}

const fn internal(message: String) -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message,
        details: None,
    })
}

const fn not_authorized(message: String) -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message,
        details: None,
    })
}

fn map_core_context_error(error: CoreError) -> SpiError {
    match error {
        CoreError::AuthRequired
        | CoreError::Forbidden { .. }
        | CoreError::ForbiddenReason { .. } => {
            not_authorized(format!("memory settlement context refused: {error}"))
        }
        CoreError::Closing => internal("core service is closing or closed".to_owned()),
        other => internal(format!("memory settlement context error: {other}")),
    }
}

fn format_lint_reject(reject: &SpokeReject) -> String {
    let violations = reject
        .details
        .as_ref()
        .and_then(|d| d.get("violations"))
        .and_then(Value::as_array);
    let Some(violations) = violations else {
        return format!("{WRITE_LINT_FAILED}: {}", reject.message);
    };
    let rendered: Vec<String> = violations
        .iter()
        .map(|v| {
            let field = v.get("field").and_then(Value::as_str).unwrap_or("");
            let rule = v.get("rule").and_then(Value::as_str).unwrap_or("");
            let message = v.get("message").and_then(Value::as_str).unwrap_or("");
            let hint = v.get("hint").and_then(Value::as_str).unwrap_or("");
            format!("[{field}] {rule}: {message} ({hint})")
        })
        .collect();
    format!("{WRITE_LINT_FAILED}: {}", rendered.join("; "))
}

fn map_spi_error(error: SpiError) -> CoreError {
    match error {
        SpiError::Settlement(reject) => {
            if reject
                .details
                .as_ref()
                .and_then(|d| d.get("code"))
                .and_then(Value::as_str)
                == Some(WRITE_LINT_FAILED)
            {
                return CoreError::ActorInput(format_lint_reject(&reject));
            }
            match reject.code {
                SpokeRejectCode::NotAuthorized => CoreError::ForbiddenReason {
                    resource: "memory settlement".to_owned(),
                    reason: reject.message,
                },
                SpokeRejectCode::InvalidInput => CoreError::ActorInput(reject.message),
                SpokeRejectCode::RevisionConflict => CoreError::ActorConflict {
                    code: "version_mismatch".to_owned(),
                    message: reject.message,
                },
                SpokeRejectCode::NotFound | SpokeRejectCode::KnowledgeEntryNotFound => {
                    CoreError::NotFound {
                        resource: reject.message,
                    }
                }
                _ => CoreError::Internal {
                    category: format!("settlement_error: {}", reject.message),
                },
            }
        }
        SpiError::InvalidInput(message) => CoreError::ActorInput(message),
        SpiError::DeadlineExceeded => CoreError::Busy,
        other => CoreError::Internal {
            category: format!("settlement_error: {other}"),
        },
    }
}
