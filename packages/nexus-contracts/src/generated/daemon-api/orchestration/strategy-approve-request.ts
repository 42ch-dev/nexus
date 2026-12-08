/**
 * @generated AUTO-GENERATED FROM JSON SCHEMA — DO NOT MODIFY MANUALLY
 * Source: schemas/ (JSON Schema wire contracts)
 * Generator: json-schema-to-typescript (tooling/codegen/src/ts-gen.ts)
 */

/**
 * Body of POST /v1/daemon/strategies/{strategy_id}/approve. Approve freezes the candidate at `base_revision` only when the supplied trajectory equals the deterministic simulation of those exact bytes: the daemon recomputes validation and simulation over the stored candidate and refuses a missing or stale trajectory without writing a snapshot. The path `strategy_id` is authoritative.
 */
export interface StrategyApproveRequest {
  /**
   * Candidate revision the client last read and simulated. A different stored revision is refused as `strategy_candidate_conflict` before any snapshot write.
   */
  base_revision: number;
  /**
   * The complete `SimulationTrajectory` returned by Simulate for this candidate content, or null when no simulation exists. The daemon requires byte equality with the trajectory it recomputes over the same document; a different `ir_content_hash` is a stale-simulation refusal naming both hashes.
   */
  trajectory: NexusSimulationTrajectory | null;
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
