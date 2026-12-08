/**
 * @generated AUTO-GENERATED FROM JSON SCHEMA — DO NOT MODIFY MANUALLY
 * Source: schemas/ (JSON Schema wire contracts)
 * Generator: json-schema-to-typescript (tooling/codegen/src/ts-gen.ts)
 */

/**
 * Preset-level World-binding requirement, carried from `preset.world_binding` (workflow-profile §5.3.4). Absent when the preset declares none.
 */
export type WorkflowWorldBinding = {
  /**
   * Whether a run must be bound to a World.
   */
  mode: "required" | "optional";
} | null;

/**
 * Immutable approval of one candidate document content, returned by POST /v1/daemon/strategies/{strategy_id}/approve. The snapshot freezes the validated and simulated candidate bytes: the document, its canonical content hash, the candidate revision the approver read, the exact simulation trajectory the approval rests on, every resolved pattern pin, the approver and the approval time. It is never mutated; a later edit produces a new candidate revision and needs a new approval. Approve does not apply, schedule or execute.
 */
export interface ApprovedStrategySnapshot {
  /**
   * Snapshot identity, assigned by the daemon. One content hash approves at most once per strategy.
   */
  approval_id: string;
  /**
   * Strategy the approved candidate belongs to (the request path id).
   */
  strategy_id: string;
  /**
   * Candidate revision the approver read and the request guarded with `base_revision`.
   */
  candidate_revision: number;
  document: NexusWorkflowDocument;
  /**
   * BLAKE3 canonical content hash recomputed from the frozen document through `nexus-workflow-ir`. It equals the recorded simulation's `ir_content_hash`, so the approval is bound to the bytes that passed validation and simulation.
   */
  content_hash: string;
  trajectory: NexusSimulationTrajectory;
  /**
   * Every resolved pattern pin the frozen document reaches, sorted by id, version and hash. Apply verifies these hashes and fails closed when a package changed under the same id and version.
   */
  pins: StrategyPatternPin[];
  /**
   * Creator principal that approved the candidate.
   */
  approver: string;
  /**
   * RFC 3339 UTC timestamp of the approval.
   */
  approved_at: string;
}
/**
 * Workflow IR v0 — the single source of truth for the composed workflow document. A distinct document from `preset.yaml`: YAML is a projection, never a second grammar. Executable preset carriers (signals, roles, initial_action, cli_args, output_binding, every exit_when kind) are preserved; canvas-only nests, lifecycle state, effect summary and provenance are IR-only. `ir_version` stays 0 until P1 parity.
 */
export interface NexusWorkflowDocument {
  /**
   * Workflow IR document version. 0 is the v0 draft (P0); a bump is required for any nest-rule or hash-membership change.
   */
  ir_version: number;
  /**
   * Strategy identifier; same id rules as `preset.id` today.
   */
  id: string;
  /**
   * Authored document version, preserved for projection back to `preset.version`. Not a content identity.
   */
  version: number;
  /**
   * Mutable candidate CAS version used by Canvas/API patches. A revision alone never proves content identity.
   */
  revision: number;
  /**
   * BLAKE3 tree hash over canonical IR plus the resolved pattern/asset hash set. Null until computed; approval and Apply bind this value.
   */
  content_hash?: string | null;
  /**
   * Document lifecycle state. Candidates are mutable; approved and applied snapshots are frozen (a new candidate is required to change one). Silent candidate→applied promotion is not representable.
   */
  state: "candidate" | "approved" | "applied_ref";
  meta: WorkflowMeta;
  /**
   * Entry node id. Replaces `preset.initial`.
   */
  entry: string;
  initial_action?: WorkflowInitialAction;
  /**
   * Terminal node ids.
   */
  terminal: string[];
  /**
   * Document nodes.
   */
  nodes: WorkflowNode[];
  /**
   * Document edges.
   */
  edges: WorkflowEdge[];
  /**
   * Composition bindings; at most three unexpanded nest levels, no cycles.
   */
  nests: WorkflowNestBinding[];
  /**
   * Referenced assets.
   */
  assets: WorkflowAssetRef[];
  /**
   * Signal bindings.
   */
  signals: WorkflowSignalBinding[];
  /**
   * Role definitions.
   */
  roles: WorkflowRoleDefinition[];
  /**
   * Rolled-up declared effect summary for Simulate/Approve: the lattice join of every node and nested child effect class. Nesting never hides a write or external effect.
   */
  effect_summary: "pure" | "read" | "write_candidate" | "external";
  provenance: WorkflowProvenance;
}
/**
 * Document metadata carried from the manifest header and enqueue-time gate declarations.
 */
export interface WorkflowMeta {
  /**
   * Human-readable description.
   */
  description: string;
  /**
   * Creator-facing or internal system strategy.
   */
  kind: "creator" | "system";
  /**
   * Optional author name.
   */
  author?: string | null;
  /**
   * Optional license identifier.
   */
  license?: string | null;
  /**
   * Optional homepage/docs URL (non-executable).
   */
  homepage?: string | null;
  /**
   * Declared run intents.
   */
  run_intents: ("work_init" | "work_continue" | "knowledge_ingest" | "work_maintenance" | "system_maintenance")[];
  /**
   * Capabilities the workflow requires; resolution fails when any is missing.
   */
  requires_capabilities: string[];
  world_binding?: WorkflowWorldBinding;
  /**
   * Preset-specific CLI argument declarations.
   */
  cli_args?: WorkflowCliArg[];
  /**
   * Enqueue-time gate declarations.
   */
  gates?: WorkflowGate[];
}
/**
 * Preset-specific CLI argument declaration, preserved for the generic runner.
 */
export interface WorkflowCliArg {
  /**
   * Flag name without the `--` prefix.
   */
  name: string;
  /**
   * Value type used for parsing and JSON coercion.
   */
  type: "string" | "integer" | "boolean";
  /**
   * Whether the flag is required.
   */
  required?: boolean | null;
  default?: unknown;
  /**
   * Help text shown in `--help` output.
   */
  description?: string | null;
}
/**
 * Enqueue-time precondition. Gates remain enqueue-time; ownership stays with the schedule Master.
 */
export interface WorkflowGate {
  /**
   * Gate family.
   */
  kind: "work_field" | "filesystem" | "previous_preset";
  /**
   * Work-table column for `work_field` gates.
   */
  field?: string | null;
  /**
   * Comparison operator for `work_field` gates.
   */
  op?: "equals" | "not_equals" | "required" | "in" | "not_in";
  value?: unknown;
  /**
   * Path template for `filesystem` gates.
   */
  path?: string | null;
  /**
   * Whether the path must exist (`filesystem` gates).
   */
  must_exist?: boolean | null;
  /**
   * Prior preset id (`previous_preset` gates).
   */
  preset?: string | null;
  /**
   * Required status of the prior preset (`previous_preset` gates).
   */
  status?: "complete" | "any_session";
  /**
   * Gate scope; only `work` is normative.
   */
  scope?: string | null;
}
/**
 * Seeds `core_context` when a run starts (today `preset.initial_action`).
 */
export interface WorkflowInitialAction {
  /**
   * Use the seed directly, or expand it through a capability first.
   */
  kind: "seed_direct" | "seed_expansion";
  /**
   * Expansion capability (seed_expansion only).
   */
  capability?: string | null;
  /**
   * Asset id of the expansion prompt template (seed_expansion only).
   */
  template?: string | null;
  /**
   * Expected payload kind after expansion.
   */
  payload_kind?: string | null;
}
/**
 * A document node. `kind` selects the role; kind-specific fields are optional so one record shape carries outer states, inner steps, pattern slots, nest groups and control nodes.
 */
export interface WorkflowNode {
  /**
   * Unique node id within this document.
   */
  id: string;
  /**
   * Node role in the composed graph.
   */
  kind: "outer_state" | "inner_step" | "pattern_slot" | "nest_group" | "join" | "terminal" | "manual_wait" | "judge";
  /**
   * Worst-case effect this node can cause.
   */
  effect_class: "pure" | "read" | "write_candidate" | "external";
  ui?: WorkflowNodeUi;
  /**
   * Actions executed when the node is entered.
   */
  enter?: WorkflowEnterAction[];
  exit_when?: WorkflowExitWhen;
  converge?: WorkflowConverge;
  merge?: WorkflowMerge;
  context_update?: WorkflowContextUpdate;
  /**
   * Bounded-join deadline in milliseconds (join nodes only).
   */
  timeout_ms?: number | null;
  /**
   * Node id to reroute to when the deadline fires.
   */
  on_timeout?: string | null;
  /**
   * Inner-step executor kind.
   */
  step_kind?: "acp_prompt";
  /**
   * Asset id of the prompt/template this step renders.
   */
  template?: string | null;
  /**
   * Tool policy for the step's ACP prompt.
   */
  tool_policy?: string | null;
  /**
   * Node ids this step depends on (inner-graph DAG).
   */
  depends_on?: string[];
  /**
   * Role id bound to this step; must match a `roles[].id`.
   */
  role?: string | null;
  /**
   * Which subgraph output is exported as the named state output (e.g. `select.text`).
   */
  output_binding?: string | null;
  pattern?: WorkflowPatternRef;
  /**
   * Pattern slot bindings (slot name → bound node/asset/parameter).
   */
  bind?: {
    [k: string]: unknown | undefined;
  };
  /**
   * Child workflow id for a nest group.
   */
  child_workflow_id?: string | null;
  /**
   * Canvas collapse flag for a nest group; never affects execution.
   */
  collapsed_view?: boolean | null;
}
/**
 * Canvas chrome only; must not affect execution semantics.
 */
export interface WorkflowNodeUi {
  /**
   * Canvas label.
   */
  label?: string | null;
  /**
   * Canvas description.
   */
  description?: string | null;
}
/**
 * Action executed on entering the node.
 */
export interface WorkflowEnterAction {
  /**
   * Action family.
   */
  kind: "capability" | "inner_graph" | "host_tool";
  /**
   * Capability name, or inner graph name for `inner_graph`.
   */
  name?: string | null;
  /**
   * Daemon host tool name (`host_tool` only).
   */
  tool_name?: string | null;
  args?: unknown;
}
/**
 * Condition that must hold before the node advances. Covers every preset exit_when kind.
 */
export interface WorkflowExitWhen {
  /**
   * Exit condition family.
   */
  kind: "manual" | "rule" | "llm_judge" | "graph_complete" | "timer";
  /**
   * Asset id of the judge prompt template (llm_judge only).
   */
  template?: string | null;
  /**
   * Judge capability to call (llm_judge only).
   */
  judge_capability?: string | null;
  /**
   * Minimum ISO-8601 interval between re-evaluations (llm_judge only).
   */
  min_interval?: string | null;
  /**
   * ISO-8601 wait duration (timer only).
   */
  duration?: string | null;
}
/**
 * Dedicated merge-point convergence strategy.
 */
export interface WorkflowConverge {
  /**
   * Merge-point strategy.
   */
  strategy: "wait_for_all" | "first_completed" | "any";
}
/**
 * Merge semantics for a node with multiple incoming labeled edges.
 */
export interface WorkflowMerge {
  /**
   * Merge kind.
   */
  kind: "all" | "any" | "quorum";
  /**
   * Minimum arrivals (quorum only).
   */
  n?: number | null;
  /**
   * Expected incoming edges (quorum only).
   */
  m?: number | null;
}
/**
 * Hook fired on node exit that edits the schedule's core_context. Preset-sourced hooks are additive only.
 */
export interface WorkflowContextUpdate {
  /**
   * Context edit operation.
   */
  op: "append" | "struct_merge" | "replace" | "struct_remove" | "llm_summarize";
  /**
   * Asset id of the edit-content template.
   */
  template?: string | null;
  /**
   * Body content (append/replace).
   */
  body?: string | null;
  /**
   * Removal path (struct_remove).
   */
  path?: string | null;
  patch?: unknown;
  /**
   * Summarize capability (llm_summarize).
   */
  capability?: string | null;
}
/**
 * Exact pattern pin carried by an unexpanded pattern slot.
 */
export interface WorkflowPatternRef {
  /**
   * Pattern registry id.
   */
  registry_id: string;
  /**
   * Exact pattern version.
   */
  version: string;
  /**
   * Pattern content hash recorded when resolved.
   */
  content_hash?: string | null;
}
/**
 * A directed transition between nodes.
 */
export interface WorkflowEdge {
  /**
   * Unique edge id.
   */
  id: string;
  /**
   * Source node id.
   */
  from: string;
  /**
   * Target node id.
   */
  to: string;
  /**
   * Transition family: linear, judge GO/NOGO, expression-conditional, fallback, or inner-graph dependency.
   */
  kind: "linear" | "go" | "nogo" | "conditional" | "default" | "depends_on";
  /**
   * Judge label selecting this edge (N-way labeled routing).
   */
  label?: string | null;
  /**
   * Rule expression guarding this edge.
   */
  when?: string | null;
}
/**
 * First-class composition binding. `id` is the stable address for atomic replace-subtree-by-nest_id.
 */
export interface WorkflowNestBinding {
  /**
   * Stable nest id; the region address for partial regeneration.
   */
  id: string;
  /**
   * Node id of the pattern slot or nest group that owns this nest.
   */
  parent_node: string;
  /**
   * When the nest expands into concrete nodes and edges.
   */
  expansion: "defer_until_apply" | "expand_in_candidate";
  /**
   * Pin policy. v0 supports exact pins only.
   */
  pin_policy: "exact";
  child: WorkflowNestChild;
}
/**
 * Nested child: an exact pattern pin or a child workflow reference.
 */
export interface WorkflowNestChild {
  /**
   * Nested child family.
   */
  kind: "pattern" | "workflow";
  /**
   * Pattern registry id (pattern children).
   */
  registry_id?: string | null;
  /**
   * Exact pattern version (pattern children).
   */
  version?: string | null;
  /**
   * Child content hash recorded when resolved.
   */
  content_hash?: string | null;
  /**
   * Child workflow id (workflow children).
   */
  workflow_id?: string | null;
  /**
   * Child workflow revision (workflow children).
   */
  workflow_revision?: number | null;
}
/**
 * Referenced template/prompt asset. `id` is what nodes and hooks reference; `path` stays bundle-relative for projection.
 */
export interface WorkflowAssetRef {
  /**
   * Asset id referenced by nodes, exit_when and context_update hooks.
   */
  id: string;
  /**
   * Bundle-relative asset path.
   */
  path: string;
  /**
   * Asset family.
   */
  kind: "template" | "prompt" | "other";
  /**
   * Content hash participating in the approved hash set.
   */
  content_hash?: string | null;
}
/**
 * Executable external signal binding.
 */
export interface WorkflowSignalBinding {
  /**
   * Signal name.
   */
  name: string;
  /**
   * What the signal does on receipt.
   */
  action: "pause" | "force_transition";
  /**
   * Target node id (force_transition only).
   */
  target?: string | null;
}
/**
 * Executable role definition for multi-agent workflows.
 */
export interface WorkflowRoleDefinition {
  /**
   * Unique role id within this document.
   */
  id: string;
  /**
   * Human-readable role description.
   */
  description: string;
  /**
   * Bundle-relative system prompt path.
   */
  system_prompt_file: string;
  /**
   * Ordered skill slugs; first entry is primary.
   */
  recommended_skills?: string[];
}
/**
 * How this document came to be, including the resolved pin set an approval binds.
 */
export interface WorkflowProvenance {
  /**
   * Document origin. `generate` is data only in P0; no generator runtime exists.
   */
  source: "generate" | "compose" | "import_preset";
  /**
   * Agent run that produced or patched the document.
   */
  agent_run_id?: string | null;
  /**
   * Lineage link for partial regeneration.
   */
  parent_candidate_id?: string | null;
  /**
   * Resolved pattern pins; Apply verifies them.
   */
  resolved_pins?: WorkflowResolvedPin[];
}
/**
 * A pattern pin resolved for this document.
 */
export interface WorkflowResolvedPin {
  /**
   * Pattern registry id.
   */
  registry_id: string;
  /**
   * Exact pattern version.
   */
  version: string;
  /**
   * Resolved pattern content hash.
   */
  content_hash?: string | null;
}
/**
 * Deterministic trajectory of a candidate workflow document under a static walk (Simulate output). Produced from the request's candidate IR; nothing executes, no provider is called, and the input document is not mutated. The same IR yields the same bytes twice.
 */
export interface NexusSimulationTrajectory {
  /**
   * Trajectory contract revision, fixed at 2 for this shape. A structural change bumps it; adding a `simulation_level` value does not.
   */
  schema_version: 2;
  /**
   * BLAKE3 canonical content hash recomputed over the request's candidate IR. Never echoed from an optional request `content_hash`.
   */
  ir_content_hash: string;
  /**
   * Open string naming how deeply the walk explored the graph. `judge_branch_reachability` is the only value emitted: the default/linear closure is explored (each `llm_judge` follows its single declared `default` edge when it has one and is listed in `stubbed_judges`), and a declared non-default judge outcome whose target is not already on that closure is entered exactly one level and listed in `collapsed_nodes` without being expanded (a `go`, `nogo` or `conditional` edge, or a `linear` edge carrying a routing `label`; a bare `linear` edge is not an outcome). A target the closure also reaches counts as explored, so not every declared outcome collapses. A collapsed target that is itself an `llm_judge` is also listed in `stubbed_judges`: it is named one level but never evaluated. No provider is called. Consumers MUST treat an unknown value as a newer, unsupported level instead of failing deserialization or assuming a known one.
   */
  simulation_level: string;
  /**
   * Node ids on the explored default/linear closure from `entry`, sorted lexicographically in `str` order (not traversal order), so the same IR yields the same list across runs. A node entered through a non-default judge outcome is absent from this list unless the closure also reaches it; absence alone is never evidence that a node was unreached.
   */
  nodes_visited: string[];
  /**
   * Node ids entered exactly one level through a declared non-default judge outcome (`go`, `nogo`, `conditional`, or a `linear` edge carrying a routing `label`; a bare `linear` edge is not an outcome) and not expanded further, sorted lexicographically in `str` order. One id per node, not per branch edge: two alternate edges into the same node list it once. Disjoint from `nodes_visited` because a target the explored closure also reaches counts as explored. A target that is not a node of the document is never listed.
   */
  collapsed_nodes: string[];
  /**
   * Static parking points on the explored closure and on the alternate-only nodes in `collapsed_nodes`. Nodes reachable only *through* a collapsed node are not walked, so their waits are not predicted.
   */
  predicted_waits: SimulationPredictedWait[];
  /**
   * Declared effect summary: the maximum declared `effect_class` over the nodes in `nodes_visited` together with the nodes in `collapsed_nodes`, compared by the total order `pure < read < write_candidate < external`. A collapsed node contributes only its own declared class: it is not expanded, so nothing reachable through it — including any nested content — is included. This is a declared-class estimate of what the walk saw, not an upper bound on the document: effects beyond a collapsed node are excluded. The generated Rust enum derives `Ord`/`PartialOrd` in exactly this declaration order, so consumers compare with those derives instead of a local rank table.
   */
  effect_summary: "pure" | "read" | "write_candidate" | "external";
  /**
   * Node ids of `exit_when.kind: llm_judge` states the walk named but never evaluated: judges on the explored closure (their declared `default` edge, when present, was followed without a model call) and collapsed nodes that are themselves judges (entered one level, never expanded). A judge with no `default` edge is still stubbed here; on the explored closure its declared outcomes are entered one level deep, while a collapsed judge's outcomes are never entered.
   */
  stubbed_judges: string[];
}
/**
 * A statically predicted parking point. Static over-approximation: the wait may never fire at run time.
 */
export interface SimulationPredictedWait {
  /**
   * Why the walk stops: a manual wait node, or a `pause` signal binding.
   */
  reason: "manual" | "signal";
  /**
   * Node id when `reason` is `manual`; signal name for a global `signals[].action: pause` binding, which has no target node.
   */
  subject: string;
}
/**
 * One resolved pattern reference: the exact `{id, version}` pin and the content hash the approval froze.
 */
export interface StrategyPatternPin {
  /**
   * Pattern registry id.
   */
  id: string;
  /**
   * Exact version label from the package manifest.
   */
  version: string;
  /**
   * Content hash the document recorded and the registry still serves.
   */
  content_hash: string;
}
