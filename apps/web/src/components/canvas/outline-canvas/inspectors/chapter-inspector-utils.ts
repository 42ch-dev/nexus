/**
 *
 * Extracted from `chapter-inspector.tsx` so that file stays ≤240 lines
 * (V1.73 split cap, `R-V172P0-QC1-002`). Behavior is unchanged: only fields
 * that differ from the chapter's canonical values land in the patch `set`, so
 * an unchanged form produces an empty `set` and the caller treats it as a
 * no-op save. Pure + unit-testable, no React, no side effects.
 */
import type {
  ChapterStatus,
  ChapterSummary,
  OutlinePatchChapterRequest,
  WorkOutline,
} from '@42ch/nexus-contracts';

/** Local form state held by the chapter inspector's metadata fields. */
export interface ChapterMetadataForm {
  title: string;
  slug: string;
  status: ChapterStatus;
  planned: string;
  volume: string;
}

/**
 * The server's transition table, mirrored for the inspector's `<select>`:
 * exactly one automatic advance, plus the same-status no-op. Anything else
 * needs an explicit confirmation, which the canvas offers. Keep in step with
 * `crates/nexus-core/src/chapter_status.rs`.
 */
export function isChapterTransitionAllowed(from: ChapterStatus, to: ChapterStatus): boolean {
  return from === to || (from === 'not_started' && to === 'outlined');
}

/**
 * Whether the patch changes the chapter's structure (identity or lifecycle)
 * rather than its prose. A finalized chapter guards only these fields; a
 * published one guards everything.
 */
export function hasStructuralEdit(set: OutlinePatchChapterRequest['set']): boolean {
  return (
    set.slug !== undefined ||
    set.planned_word_count !== undefined ||
    set.actual_word_count !== undefined ||
    set.volume !== undefined ||
    set.status !== undefined
  );
}

/**
 * Build the patch `set` for a chapter metadata save by diffing the form
 * against the chapter's canonical outline values. Returns an empty object when
 * nothing changed (caller short-circuits). `planned`/`volume` parse to numbers;
 * non-numeric values are dropped (matches the pre-extraction behavior).
 */
export function buildChapterPatchSet(
  chapter: ChapterSummary,
  titles: Record<string, string> | undefined,
  form: ChapterMetadataForm,
  outline: WorkOutline,
): OutlinePatchChapterRequest['set'] {
  const set: OutlinePatchChapterRequest['set'] = {};

  const currentTitle = titles?.[String(chapter.chapter)] ?? chapter.title ?? '';
  if (form.title !== currentTitle) set.title = form.title;
  if (form.slug !== (chapter.slug ?? '')) set.slug = form.slug;
  // A status the server would refuse never leaves the inspector.
  if (form.status !== chapter.status && isChapterTransitionAllowed(chapter.status, form.status)) {
    set.status = form.status;
  }

  if (form.planned !== String(chapter.planned_word_count ?? '')) {
    const n = Number.parseInt(form.planned, 10);
    if (!Number.isNaN(n)) set.planned_word_count = n;
  }

  const currentVolume = outline.volumes.find((v) => v.chapter_ids.includes(chapter.chapter));
  if (form.volume !== String(currentVolume?.volume_id ?? '')) {
    const n = Number.parseInt(form.volume, 10);
    if (!Number.isNaN(n)) set.volume = n;
  }

  return set;
}
