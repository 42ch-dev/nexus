//! The execution owner (v1.190 P3; renamed by the v1.245 extraction).
//!
//! This module owns what only the crate defining [`crate::CoreService`] can
//! own: engine construction and the single-owner [`lifecycle::ExecutionHandle`],
//! the `nexus.*` capability/compute/ops surface on that handle, the hosted
//! composition, and the workspace executor and commit-authority adapters that
//! read the owner's own state. Logging, HTTP binding, OS signals and the SPA
//! stay in the daemon — a domain-only [`crate::CoreService`] open starts none
//! of these tasks.
//!
//! The durable run engine lives in `nexus-execution`: the bounded run driver
//! and its coordinator (`workflow`), the scheduler ownership (`schedules`), the
//! per-run event rings (`run_events`), and the workspace session/commit
//! primitives (`session`, `session_commit`, `scope`, `bounds`, `commit_fs`,
//! `authority`). Those modules are driven by ports, never by the owner's state,
//! so the dependency direction is `nexus-core → nexus-execution`, never back.
//!
//! The handle is the ONE owner of the task set, engine epoch and cleanup:
//! duplicate `start_execution` refuses or returns the same established owner
//! and never builds a second engine.

pub mod applied_documents;
pub mod capabilities;
#[cfg(feature = "compute")]
pub mod compute;
pub mod executor;
pub mod handle_ops;
pub mod lifecycle;
#[cfg(all(feature = "execution", feature = "provider-host"))]
pub mod production;
#[cfg(all(feature = "execution", feature = "provider-host"))]
pub mod prompt_executor;
// v1.234 P0+P1 (ADR #485 §4.4): the single byte-write port for Work artifacts;
// `fs/write_text_file` commits every `Works/<work_ref>/…` path through it.
pub mod work_artifact;
pub mod workspace;

pub use handle_ops::run_event_page;
pub use lifecycle::{
    ExecutionBuildObserver, ExecutionHandle, ExecutionOpenError, ExecutionSubscriptionObserver,
    RunnerDeps,
};
pub use workspace::commit_workspace;

#[cfg(test)]
pub(crate) mod fixtures {
    use nexus_local_db::works::WorkRecord;

    /// A draft `WorkRecord` shared by the owner suites; `WorkRecord` gains
    /// fields often, so its literal lives here once.
    pub fn work_record(
        work_id: &str,
        creator_id: &str,
        work_ref: &str,
        title: &str,
        long_term_goal: &str,
        initial_idea: &str,
    ) -> WorkRecord {
        WorkRecord {
            work_id: work_id.to_string(),
            creator_id: creator_id.to_string(),
            workspace_slug: "default".to_string(),
            status: "draft".to_string(),
            title: title.to_string(),
            long_term_goal: long_term_goal.to_string(),
            initial_idea: initial_idea.to_string(),
            creative_brief: None,
            intake_status: "pending".to_string(),
            world_id: None,
            story_ref: None,
            inspiration_log: "[]".to_string(),
            primary_preset_id: "novel-writing".to_string(),
            schedule_ids: "[]".to_string(),
            created_at: "2026-06-04T10:00:00Z".to_string(),
            updated_at: "2026-06-04T10:00:00Z".to_string(),
            current_stage: "intake".to_string(),
            stage_status: "pending".to_string(),
            work_profile: None,
            work_ref: Some(work_ref.to_string()),
            total_planned_chapters: None,
            current_chapter: 0,
            auto_chain_enabled: true,
            driver_schedule_id: None,
            auto_chain_interrupted: false,
            auto_review_master_on_timeout: false,
            runtime_lock_holder: None,
            runtime_lock_acquired_at: None,
            completion_locked_at: None,
            novel_completion_status: None,
            lineage_from_work_id: None,
        }
    }
}
