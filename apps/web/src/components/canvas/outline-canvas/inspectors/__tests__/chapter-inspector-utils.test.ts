import { describe, expect, it } from 'vitest';

import type { ChapterStatus } from '@42ch/nexus-contracts';

import {
  buildChapterPatchSet,
  hasStructuralEdit,
  isChapterTransitionAllowed,
} from '../chapter-inspector-utils';
import type { ChapterMetadataForm } from '../chapter-inspector-utils';

const ALL: ChapterStatus[] = ['not_started', 'outlined', 'draft', 'finalized', 'published'];

describe('isChapterTransitionAllowed', () => {
  it('allows only not_started -> outlined automatically, plus a same-status no-op', () => {
    const allowed = ALL.flatMap((from) =>
      ALL.filter((to) => isChapterTransitionAllowed(from, to)).map((to) => `${from}->${to}`),
    );
    expect(allowed).toEqual([
      'not_started->not_started',
      'not_started->outlined',
      'outlined->outlined',
      'draft->draft',
      'finalized->finalized',
      'published->published',
    ]);
  });
});

describe('hasStructuralEdit', () => {
  it('counts identity and lifecycle fields, not prose or title', () => {
    expect(hasStructuralEdit({ slug: 'a' })).toBe(true);
    expect(hasStructuralEdit({ planned_word_count: 3 })).toBe(true);
    expect(hasStructuralEdit({ actual_word_count: 3 })).toBe(true);
    expect(hasStructuralEdit({ volume: 1 })).toBe(true);
    expect(hasStructuralEdit({ status: 'outlined' })).toBe(true);
    expect(hasStructuralEdit({ title: 'T' })).toBe(false);
    expect(hasStructuralEdit({ content: 'prose' })).toBe(false);
    expect(hasStructuralEdit({})).toBe(false);
  });
});

describe('buildChapterPatchSet', () => {
  const outline = { volumes: [] } as never;
  const chapter = {
    chapter: 1,
    status: 'not_started',
    title: 'Old',
    slug: 'old-slug',
    planned_word_count: 0,
  } as never;

  function form(overrides: Partial<ChapterMetadataForm> = {}): ChapterMetadataForm {
    return { title: 'Old', slug: 'old-slug', status: 'not_started', planned: '0', volume: '', ...overrides };
  }

  it('drops a status the server would refuse', () => {
    const set = buildChapterPatchSet(chapter, undefined, form({ status: 'finalized' }), outline);
    expect(set.status).toBeUndefined();
  });

  it('keeps the one automatic advance', () => {
    const set = buildChapterPatchSet(chapter, undefined, form({ status: 'outlined' }), outline);
    expect(set.status).toBe('outlined');
  });

  it('keeps prose and title edits of a finalized chapter free of structural fields', () => {
    const finalized = { ...(chapter as object), status: 'finalized' } as never;
    const set = buildChapterPatchSet(
      finalized,
      undefined,
      form({ title: 'New', status: 'finalized' }),
      outline,
    );
    expect(set.title).toBe('New');
    expect(hasStructuralEdit(set)).toBe(false);
  });
});
