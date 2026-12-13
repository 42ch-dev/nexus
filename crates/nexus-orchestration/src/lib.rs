//! nexus-orchestration — engine adapter, graph executor; the capability
//! registry lives in `nexus-capability`.
//! Authoritative design: `docs/specs/orchestration/orchestration-engine.md`.

pub mod applied_document;
pub mod auto_chain;
pub mod auto_chronology;
pub mod completion_lock;
pub mod embedded_rules;
pub mod embedded_skills;
pub mod engine;
pub mod findings_block;
pub mod narrative_index;
pub mod preset_gates;
pub mod preset_runtime;
pub mod quality_loop;
pub mod resume_rules;
pub mod review_report;
pub mod schedule;
pub mod skill_sync;
pub mod stage_gates;
pub mod sync_module;
pub mod system_preset;
pub mod tasks;

pub use engine::{
    ChildSessionParams, EngineError, FailedStepWitness, FailurePersistenceDisposition,
    FailureSettlement, FailureSettlementSummary, GraphFlowEngine, OrchestrationEngine,
};
pub use stage_gates::{
    build_preset_input, build_stage_schedule_label, preset_for_stage, WorkFields,
};
