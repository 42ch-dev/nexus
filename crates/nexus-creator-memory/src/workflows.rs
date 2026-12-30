//! `MindCore` 0.6.2 workflow seam re-exports for Nexus consumers.
//!
//! `nexus-core` never names a `mindcore-*` crate in its manifest: this module
//! is the one re-export edge for the workflow trait, its DTOs and the storage
//! helpers the Nexus binding drives on the caller's guarded transaction.

pub use crate::embedding_bridge::{
    from_mindcore_identity, mindcore_identity_hash, retrieval_readiness_for_provider,
    retrieval_readiness_from_verdict, to_mindcore_identity, ProviderEmbedderBridge,
};
pub use mindcore_base::boundary::CallerId;
pub use mindcore_base::cognition::{
    append_cognition_record, carrier_record_violation, carrier_records, CARRIER_NAMESPACE,
};
pub use mindcore_base::ids::SpaceId;
pub use mindcore_base::ir::{
    CandidateState, MemoryJournalRow, MemoryRepository, ReceiptKey, ReceiptRead, ReceiptState,
    ReviewReceiptIr,
};
pub use mindcore_base::tokenize::{
    self, is_cjk_ideograph, is_single_cjk_term, query_terms, tokenize, MAX_QUERY_TERMS,
};
pub use mindcore_base::write_lint::{
    self, cited_evidence, evidence_unavailable_violation, lint_cognition_record, lint_document,
    lint_knowledge, lint_memory, lint_memory_content, lint_provenance, lint_provenance_namespace,
    lint_text, lint_unauthorized_fields, CitedEvidence, WriteLintReport, WriteLintViolation,
    MAX_TEXT_BYTES, RULE_BLANK_CONTENT, RULE_EVIDENCE_UNAVAILABLE, RULE_ILLEGAL_CONTROL_CHAR,
    RULE_PLACEHOLDER_CONTENT, RULE_PROVENANCE_INVALID, RULE_SECRET_LEAK, RULE_TEXT_TOO_LONG,
    RULE_UNAUTHORIZED_FIELD, WRITE_LINT_FAILED,
};
pub use mindcore_runtime::spoke::{MemoryAdapter, MemoryStage};
pub use mindcore_spi::frame::{
    CompletenessFlags, FactKnowledgeCandidate, FrameContent, TokenMeter, Watermark,
};
pub use mindcore_spi::frame_binding::{FrameItem, FrameRule};
pub use mindcore_spi::DeliberateSnapshot;
pub use mindcore_spi::{
    pack_knowledge, page_fact, snapshot_fact, AbsorbCandidateOutcome, AbsorbSnapshot,
    CandidateLifecycle, CaptureOutcome, CapturedCandidate, ChannelReadiness, CitedRecord,
    ContextPack, Embedder, EmbeddingIdentity, HostServices, KnowledgePack, KnowledgePin,
    KnowledgeReadPlan, MindCapabilities, MindFrame, NoEmbeddings as MindcoreNoEmbeddings, PageFact,
    PageVector, PageVectors, PolicyDecision, PolicyHook, Reasoner, RecallSnapshot, RecordFill,
    RetrievalReadiness, SettledRecord, SettledRevision, SettlementDraft, SnapshotFact, SpiError,
    SpiMindWorkflows, StructuredReasonRequest, WorkflowBinding,
};
pub use mindcore_sqlite::vectors::{self, delete_identity_vectors, delete_record_vectors};
pub use mindcore_sqlite::SqliteMemoryRepository;
pub use nexus_embedding::{
    verify_index, verify_stamp, verify_vector_dimensions, DerivedIndexState, EmbeddingError,
    EmbeddingIdentity as NexusEmbeddingIdentity, EmbeddingProvider, IdentityComponent,
    IdentityMismatch, IndexRecord, IndexVerdict, NoEmbeddings as NexusNoEmbeddings, PopulateStamp,
    RebuildReason,
};
pub use spoke_schemas::data::cognition::{CognitionReference, CognitionReferenceKind};
pub use spoke_schemas::data::memory_candidate::PlacementScope;
pub use spoke_schemas::{
    MemoryCandidate, MemoryCandidatesDismissRequest, MemoryCandidatesReviewRequest,
    MemoryCaptureRequest, MemoryRecallRequest, MemoryRecordsUpdateRequest, Principal,
    RetainedRecord,
};

/// Run deterministic Write Lint over a memory write payload, enforcing
/// non-blank `content.text` (unlike raw capture's zero-candidate drop path).
///
/// Never echoes raw input text or secret values.
#[must_use]
pub fn lint_memory_write(
    content: &serde_json::Value,
    extensions: Option<&serde_json::Value>,
) -> WriteLintReport {
    let mut violations = Vec::new();
    match content.get("text").and_then(serde_json::Value::as_str) {
        Some(text) if !text.trim().is_empty() => {}
        Some(text) => violations.extend(lint_text("content.text", text)),
        None => violations.extend(lint_text("content.text", "")),
    }
    violations.extend(lint_memory(content, extensions));
    WriteLintReport::from_violations(violations)
}
