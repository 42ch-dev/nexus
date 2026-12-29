//! `MindCore` 0.5.0 workflow seam re-exports for Nexus consumers.
//!
//! `nexus-core` never names a `mindcore-*` crate in its manifest: this module
//! is the one re-export edge for the workflow trait, its DTOs and the storage
//! helpers the Nexus binding drives on the caller's guarded transaction.

pub use mindcore_runtime::spoke::{MemoryAdapter, MemoryStage};
pub use mindcore_spi::{
    page_fact, snapshot_fact, AbsorbSnapshot, CandidateLifecycle, CaptureOutcome,
    CapturedCandidate, CitedRecord, ContextPack, Embedder, EmbeddingIdentity, HostServices,
    KnowledgePack, KnowledgePin, KnowledgeReadPlan, MindCapabilities, PageFact, PageVector,
    PageVectors, RecallSnapshot, RecordFill, SettledRecord, SettledRevision, SnapshotFact,
    SpiError, SpiMindWorkflows, WorkflowBinding,
};
pub use mindcore_sqlite::vectors;
pub use spoke_schemas::{
    MemoryCandidatesDismissRequest, MemoryCandidatesReviewRequest, MemoryCaptureRequest,
    MemoryRecallRequest, MemoryRecordsUpdateRequest, Principal, RetainedRecord,
};
