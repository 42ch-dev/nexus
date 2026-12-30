/**
 * @generated AUTO-GENERATED FROM JSON SCHEMA — DO NOT MODIFY MANUALLY
 * Source: schemas/ (JSON Schema wire contracts)
 * Generator: json-schema-to-typescript (tooling/codegen/src/ts-gen.ts)
 */

/**
 * Success response for POST /v1/daemon/worlds/{world_id}/kb/promote-candidate (V1.73). `entity` is the resulting (or null for reject) KnowledgeEntry; `job` is the updated extract-job projection; `version` is the new per-row version.
 */
export interface WorldKbPromoteCandidateResponse {
  /**
   * Resulting confirmed/merged KnowledgeEntry. Omitted for reject.
   */
  entity?: NexusWorldKbEntityProjection;
  job: NexusWorldKbExtractJobProjection;
  /**
   * New per-row version after the promotion was persisted.
   */
  version: number;
  validation_summary: {
    errors: string[];
    warnings: string[];
  };
}
/**
 * Flat wire projection of a World KB KnowledgeEntry entity for canvas graph + inspector surfaces (V1.73). `version` maps to the SQLite per-row OCC column (kb_key_blocks.revision, NULL-normalized to 0).
 */
export interface NexusWorldKbEntityProjection {
  /**
   * KnowledgeEntry identifier.
   */
  key_block_id: string;
  /**
   * Owning World identifier.
   */
  world_id: string;
  /**
   * Resolved holder KnowledgeEntry id (`hld_` namespace) when the row is disclosure-restricted. Absent for an in-scope shared row. Service-resolved only: never accepted from a patch body.
   */
  holder_entry_id?: string;
  /**
   * Stored disclosure vocabulary; the core knows only owner-private. Absent for an in-scope shared row — shared is the absence of disclosure, never the string "shared".
   */
  disclosure?: "owner-private";
  /**
   * Entity content type (entity-scope-model §5.1.1).
   */
  block_type:
    /**
     * KnowledgeEntry content type (data-model-v1.md §5.5). V1.54 P1: added game-bible variants (species, faction, magic_system, technology, deity, level, economy_tier). V1.55 P3: added script variants (dialogue, beat, act). V1.123 P1: added era (cross-profile world-shape marker for Brief layer).
     */
    | "character"
    | "ability"
    | "scene"
    | "organization"
    | "item"
    | "conflict"
    | "info_point"
    | "event"
    | "species"
    | "faction"
    | "magic_system"
    | "technology"
    | "deity"
    | "level"
    | "economy_tier"
    | "dialogue"
    | "beat"
    | "act"
    | "era";
  /**
   * Display title / canonical name.
   */
  canonical_name: string;
  /**
   * Promotion lifecycle state: pending | confirmed | rejected | merged | manual | deleted (entity-scope-model §5.5).
   */
  status: string;
  /**
   * Per-row OCC revision (kb_key_blocks.revision, NULL normalized to 0).
   */
  version: number;
  /**
   * KnowledgeEntry body JSON (summary/attributes/tags/state/computable) when present.
   */
  body?: {
    [k: string]: unknown | undefined;
  };
  /**
   * Per-entry functional-dialect modules (modules.mental, modules.belief, etc.) carried verbatim from kb_key_blocks.modules_json. Absent when no modules data is present (V1.164 P3, AR-2).
   */
  modules?: {
    [k: string]: unknown | undefined;
  };
  /**
   * Alias names for the entity.
   */
  aliases?: string[];
  /**
   * Number of source-anchor provenance edges referencing this entity.
   */
  source_anchor_count?: number;
  /**
   * ISO-8601 timestamp of last mutation.
   */
  updated_at?: string;
}
/**
 * Extract-job projection returned after a promotion action (V1.73). `version` maps to kb_extract_jobs.version CAS column.
 */
export interface NexusWorldKbExtractJobProjection {
  /**
   * Extract job id.
   */
  job_id: string;
  world_id: string;
  /**
   * Job lifecycle status.
   */
  status: string;
  /**
   * Per-row OCC version (kb_extract_jobs.version).
   */
  version: number;
  /**
   * Remaining candidate key_block_ids attached to the job.
   */
  candidate_ids?: string[];
  updated_at?: string;
}
