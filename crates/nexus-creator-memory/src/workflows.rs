//! `MindCore` 0.6.2 workflow seam re-exports for Nexus consumers.
//!
//! `nexus-core` never names a `mindcore-*` crate in its manifest: this module
//! is the one re-export edge for the workflow trait, its DTOs and the storage
//! helpers the Nexus binding drives on the caller's guarded transaction.

pub use mindcore_base::boundary::CallerId;
pub use mindcore_base::cognition::{
    append_cognition_record, carrier_record_violation, carrier_records, CARRIER_NAMESPACE,
};
pub use mindcore_base::ids::SpaceId;
pub use mindcore_base::ir::{
    CandidateState, MemoryJournalRow, MemoryRepository, ReceiptKey, ReceiptRead, ReceiptState,
    ReviewReceiptIr,
};
pub use mindcore_runtime::spoke::{MemoryAdapter, MemoryStage};
pub use mindcore_spi::DeliberateSnapshot;
pub use mindcore_spi::{
    page_fact, snapshot_fact, AbsorbCandidateOutcome, AbsorbSnapshot, CandidateLifecycle,
    CaptureOutcome, CapturedCandidate, CitedRecord, ContextPack, Embedder, EmbeddingIdentity,
    HostServices, KnowledgePack, KnowledgePin, KnowledgeReadPlan, MindCapabilities, PageFact,
    PageVector, PageVectors, PolicyDecision, PolicyHook, Reasoner, RecallSnapshot, RecordFill,
    SettledRecord, SettledRevision, SettlementDraft, SnapshotFact, SpiError, SpiMindWorkflows,
    StructuredReasonRequest, WorkflowBinding,
};
pub use mindcore_sqlite::{vectors, SqliteMemoryRepository};
pub use spoke_schemas::data::cognition::{CognitionReference, CognitionReferenceKind};
pub use spoke_schemas::data::memory_candidate::PlacementScope;
pub use spoke_schemas::{
    MemoryCandidate, MemoryCandidatesDismissRequest, MemoryCandidatesReviewRequest,
    MemoryCaptureRequest, MemoryRecallRequest, MemoryRecordsUpdateRequest, Principal,
    RetainedRecord,
};
