/**
 * @generated AUTO-GENERATED FROM JSON SCHEMA — DO NOT MODIFY MANUALLY
 * Source: schemas/ (JSON Schema wire contracts)
 * Generator: json-schema-to-typescript (tooling/codegen/src/ts-gen.ts)
 */

/**
 * Response for GET /v1/daemon/orchestration/sessions/{session_id} — full session detail with status.
 */
export interface SessionDetailResponse {
  session: NexusOrchestrationSessionSummary;
  /**
   * Durable workspace-commit revision of this RUN's own checkpointed `workspace.commit` capability output (contract §4). Present only when the run's durable graph context holds that capability's exact successful output, read after the root row and its stored Creator are authorized; absent for a run with no such checkpoint (never synthesized from run state, file bytes or other context data). Survives restart without re-running the capability.
   */
  workspace_commit?: {
    revision: string;
    committed: true;
  };
}
/**
 * Summary of an active orchestration engine session.
 */
export interface NexusOrchestrationSessionSummary {
  session_id: string;
  creator_id: string;
  preset_id: string;
  status: string;
  current_task_id?: string;
  /**
   * Stable reason for terminal/uncertain outcomes (e.g. unconfirmed cancel cleanup).
   */
  failure_reason?: string;
  /**
   * Shared recovery/legal-action projection (A2/A7).
   */
  execution?: NexusExecutionProjection;
}
/**
 * Shared durable execution projection (A2/A7): recovery class, current human wait, stable reason code and the legal operator actions. Present for schedules without a run (version/revision null, class from policy).
 */
export interface NexusExecutionProjection {
  /**
   * Durable execution version; null when no run exists.
   */
  execution_version?: number | null;
  /**
   * Durable state revision; null when no run exists.
   */
  state_revision?: number | null;
  /**
   * Shared A7 recovery classification.
   */
  recovery_class:
    | "terminal"
    | "human_wait"
    | "safe_boundary"
    | "converge_merge"
    | "interrupted"
    | "legacy_inert"
    | "system_inert"
    | "legacy_unverified"
    | "unreadable";
  /**
   * Current durable A4 human wait, if any.
   */
  wait?: {
    wait_id: string;
    task_id: string;
    child_session_id?: string | null;
    child_task_id?: string | null;
    kind?: string;
  } | null;
  /**
   * Stable machine reason code for uncertain/terminal outcomes.
   */
  reason_code?: string | null;
  /**
   * Legal operator actions in the current durable state.
   */
  allowed_actions: ("start" | "continue" | "resume" | "cancel" | "new_run")[];
}
