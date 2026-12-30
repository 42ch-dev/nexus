/**
 * @generated AUTO-GENERATED FROM JSON SCHEMA — DO NOT MODIFY MANUALLY
 * Source: schemas/ (JSON Schema wire contracts)
 * Generator: json-schema-to-typescript (tooling/codegen/src/ts-gen.ts)
 */

/**
 * Response body for POST /v1/worlds/fork — created ForkBranch record.
 */
export interface WorldForkResponse {
  /**
   * Schema version as integer (e.g., 1)
   */
  schema_version: number;
  /**
   * Persisted fork branch metadata
   */
  fork_branch: NexusForkBranch;
}
/**
 * ForkBranch - describes a world branch forked from a parent world at a specific event. Aligned with data-model-v1.md §5.7.
 */
export interface NexusForkBranch {
  /**
   * Schema version as integer (e.g., 1)
   */
  schema_version: number;
  /**
   * Unique ForkBranch identifier
   */
  fork_branch_id: string;
  /**
   * Child world ID (the fork)
   */
  world_id: string;
  /**
   * Parent world ID (the source)
   */
  parent_world_id: string;
  /**
   * Parent fork branch ID
   */
  parent_branch_id: string;
  /**
   * TimelineEvent where the fork occurred
   */
  forked_from_event_id: string;
  /**
   * ForkBranch status
   */
  status:
    /**
     * Fork branch status (data-model-v1.md §5.7)
     */
    "active" | "archived";
  /**
   * ForkBranch verification status
   */
  verification_status:
    /**
     * Fork branch verification status (data-model-v1.md §5.7)
     */
    "unverified" | "requested" | "verified" | "rejected";
  /**
   * Creator who initiated the fork
   */
  created_by_creator_id: string;
  /**
   * Fork creation timestamp
   */
  created_at: string;
}
