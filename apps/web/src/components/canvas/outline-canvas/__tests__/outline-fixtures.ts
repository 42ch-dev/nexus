import type { ChapterSummary, WorkOutline } from '@42ch/nexus-contracts';

export function chapter(partial: Partial<ChapterSummary> = {}): ChapterSummary {
  return {
    work_id: 'wk_test',
    chapter: 1,
    volume: 1,
    title: undefined,
    slug: undefined,
    status: 'not_started',
    planned_word_count: 0,
    actual_word_count: undefined,
    outline_path: undefined,
    body_path: undefined,
    created_at: '',
    updated_at: '',
    ...partial,
  } as ChapterSummary;
}

export function outline(partial: Partial<WorkOutline> = {}): WorkOutline {
  return {
    work_id: 'wk_test',
    outline_revision: 0,
    volumes: [{ volume_id: 1, label: 'Volume 1', chapter_ids: [1, 2] }],
    timeline_events: [],
    foreshadows: [],
    scenes: [],
    beats: [],
    chapter_titles: {},
    updated_at: '',
    ...partial,
  };
}
