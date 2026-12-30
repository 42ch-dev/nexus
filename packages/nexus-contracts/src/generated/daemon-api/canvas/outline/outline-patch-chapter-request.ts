/**
 * @generated AUTO-GENERATED FROM JSON SCHEMA — DO NOT MODIFY MANUALLY
 * Source: schemas/ (JSON Schema wire contracts)
 * Generator: json-schema-to-typescript (tooling/codegen/src/ts-gen.ts)
 */

/**
 * Request body for POST /v1/daemon/works/{work_id}/chapters/{chapter_id}/patch (V1.72). Edits chapter-level metadata exposed on the outline canvas.
 */
export interface OutlinePatchChapterRequest {
  /**
   * Work identifier from the URL path. Must match the path parameter.
   */
  work_id: string;
  /**
   * Chapter number from the URL path. Must match the path parameter.
   */
  chapter_id: number;
  /**
   * Revision observed by the client on the last canonical read.
   */
  base_revision: number;
  /**
   * Fields to update on the chapter. At least one property must be provided.
   */
  set: NexusOutlinePatchChapterSet;
  /**
   * Must be true when mutating the structure (slug, word counts, volume, status) of a finalized chapter. Prose and title edits of a finalized chapter do not require it.
   */
  confirm_structural_edit?: boolean;
}
/**
 * Fields to update on a chapter via the outline canvas patch route (V1.72).
 */
export interface NexusOutlinePatchChapterSet {
  /**
   * Display title for the chapter (UI-only; persisted in the work outline frontmatter).
   */
  title?: string;
  /**
   * Filename slug for the chapter.
   */
  slug?: string;
  /**
   * Planned word count for the chapter.
   */
  planned_word_count?: number;
  /**
   * Actual word count for the chapter, if known.
   */
  actual_word_count?: number;
  /**
   * Volume binding for the chapter.
   */
  volume?: number;
  /**
   * Lifecycle status. Only `not_started -> outlined` advances automatically; any other change requires `confirm_structural_edit: true`. A `published` chapter is protected: no patch route may mutate it, and `published` is never a patch target.
   */
  status?: "not_started" | "outlined" | "draft" | "finalized" | "published";
  /**
   * Chapter outline prose notes — the rich-text outline content for this chapter (V1.75 canvas-pivot parity-close). Replaces the V1.65 whole-document editor's per-chapter outline content. Persisted to the chapter's outline_path markdown file under the same outline_revision CAS; MUST NOT mutate body_path.
   */
  content?: string;
}
