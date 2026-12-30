/**
 * @generated AUTO-GENERATED FROM JSON SCHEMA — DO NOT MODIFY MANUALLY
 * Source: schemas/ (JSON Schema wire contracts)
 * Generator: json-schema-to-typescript (tooling/codegen/src/ts-gen.ts)
 */

/**
 * Request body for POST /v1/daemon/worlds/{world_id}/kb/promote-candidate (V1.73). adopt/reject/merge a pending candidate via the entity-scope-model §5.5.2 promotion state machine. Per-row OCC on kb_extract_jobs.version.
 */
export interface WorldKbPromoteCandidateRequest {
  /**
   * Extract job id (kb_extract_jobs.job_id).
   */
  job_id: string;
  /**
   * Pending KnowledgeEntry id (key_block_id).
   */
  candidate_id: string;
  /**
   * Promotion action (entity-scope-model §5.5.2). `merge` requires merge_target_id.
   */
  action: "adopt" | "reject" | "merge";
  /**
   * Per-row version of the candidate row (kb_extract_jobs.version).
   */
  expected_version: number;
  /**
   * Confirmed KnowledgeEntry id to merge into. Required when action=merge.
   */
  merge_target_id?: string;
  /**
   * Optional fields applied on adopt (e.g. refine title/body before confirming).
   */
  patch?: NexusWorldKbEntityPatch;
}
/**
 * Field set for world_kb.patch_entity (V1.73). `title` maps to kb_key_blocks.canonical_name; `body` to body_json; `block_type` re-classifies the entity (entity-scope-model §5.1.1); `modules` merges per-entry functional-dialect modules into kb_key_blocks.modules_json (V1.165 P2, AR-4/PD-12: first-level key upsert; omit or {} preserves existing keys; unknown keys round-trip verbatim). `audience` patches the native holder governance under the same revision as content. At least one property must be provided.
 */
export interface NexusWorldKbEntityPatch {
  /**
   * New canonical_name (display title).
   */
  title?: string;
  /**
   * Replacement KnowledgeEntry body JSON (summary/attributes/tags/state/computable).
   */
  body?: {
    [k: string]: unknown | undefined;
  };
  /**
   * Replacement alias list.
   */
  aliases?: string[];
  /**
   * Re-classify the entity. Must be a valid BlockType (entity-scope-model §5.1.1).
   */
  block_type?:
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
   * Per-entry functional-dialect modules (modules.mental, modules.belief, modules.observation, etc.) merged into the entry's stored modules_json. Mirrors the spoke ModuleMap shape: keys are functional-dialect ids matching ^[a-z][a-z0-9_-]*$, values are objects or arrays. First-level key upsert (AR-4/PD-12): provided keys replace the whole first-level value; unspecified sibling keys are preserved; `{}` is a no-op; omitted inherits the stored modules.
   */
  modules?: {
    [k: string]:
      | {
          [k: string]: unknown | undefined;
        }
      | unknown[]
      | undefined;
  };
  /**
   * Closed author audience for holder governance (the same contract as the actor-knowledge create/patch families). Omission on this patch preserves the stored governance columns; explicit "shared" clears both. The author never supplies a holder id or a management flag. The legacy `creator_only` key is not a member of this schema and its presence is rejected (including `false`), never ignored.
   */
  audience?: SharedKnowledgeAudience | AuthorOnlyKnowledgeAudience | CharacterPrivateKnowledgeAudience;
}
export interface SharedKnowledgeAudience {
  /**
   * In-scope shared knowledge: clears holder and disclosure.
   */
  kind: "shared";
}
export interface AuthorOnlyKnowledgeAudience {
  /**
   * Resolves to the admitted controlling Creator's own holder with disclosure owner-private.
   */
  kind: "author-only";
}
export interface CharacterPrivateKnowledgeAudience {
  /**
   * Resolves to a Character this Creator owns; for a World-owned row that Character must be bound to that World.
   */
  kind: "character-private";
  /**
   * Character ID (lowercase prefix chr_ and exactly 32 hex characters)
   */
  character_id: string;
}
