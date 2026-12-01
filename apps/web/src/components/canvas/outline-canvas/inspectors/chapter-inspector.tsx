/**
 * V1.75 A3 mounts the outline-content editor below the metadata fields).
 *
 * Edits chapter outline metadata (title/slug/status/planned words/volume) via
 * `patch_outline_chapter`, with prev/next volume moves. V1.75 closes the V1.65
 * prose-editing parity gap by mounting `ChapterOutlineContentEditor`. Published
 * chapters are read-only.
 */
import { useEffect, useState } from 'react';
import { AlertTriangle, ChevronLeft, ChevronRight, Save } from 'lucide-react';

import { useTranslation } from 'react-i18next';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';

import { STATUS_OPTIONS } from '../graph-projection';
import { ChapterOutlineContentEditor } from './chapter-outline-content-editor';
import {
  buildChapterPatchSet,
  hasStructuralEdit,
  isChapterTransitionAllowed,
} from './chapter-inspector-utils';
import { INPUT_CLASS, MetaField } from './chapter-meta-field';
import type {
  ChapterStatus,
  ChapterSummary,
  OutlinePatchChapterRequest,
  WorkOutline,
} from '@42ch/nexus-contracts';

interface ChapterInspectorProps {
  workId: string;
  outline: WorkOutline;
  chapter: ChapterSummary | null;
  baseRevision: number;
  onPatchChapter: (chapter: number, request: OutlinePatchChapterRequest) => void;
  onMove: (chapterId: number, volumeId: number) => void;
  patchIsPending: boolean;
  isConflicting: boolean;
  /** Monotonic counter the orchestrator bumps to request an editor reset after
   * a refetch (e.g. following conflict resolution). */
  contentVersion: number;
}

export function ChapterInspector({
  workId,
  outline,
  chapter,
  baseRevision,
  onPatchChapter,
  onMove,
  patchIsPending,
  isConflicting,
  contentVersion,
}: ChapterInspectorProps) {
  const { t } = useTranslation('canvas');
  const titles = outline.chapter_titles as Record<string, string> | undefined;
  const [title, setTitle] = useState('');
  const [slug, setSlug] = useState('');
  const [status, setStatus] = useState<ChapterStatus>('not_started');
  const [planned, setPlanned] = useState('');
  const [volume, setVolume] = useState('');

  useEffect(() => {
    if (!chapter) return;
    setTitle(titles?.[String(chapter.chapter)] ?? chapter.title ?? '');
    setSlug(chapter.slug ?? '');
    setStatus(chapter.status);
    setPlanned(String(chapter.planned_word_count ?? ''));
    const currentVolume = outline.volumes.find((v) =>
      v.chapter_ids.includes(chapter.chapter),
    );
    setVolume(String(currentVolume?.volume_id ?? ''));
  }, [chapter, outline.volumes, titles]);

  if (!chapter) {
    return (
      <Card>
        <CardContent className="py-12 text-center text-copy-14 text-gray-700">
          {t('chapterInspector.empty')}
        </CardContent>
      </Card>
    );
  }

  const isPublished = chapter.status === 'published';
  const isFinalized = chapter.status === 'finalized';
  const currentVolume = outline.volumes.find((v) => v.chapter_ids.includes(chapter.chapter));
  const currentVolumeIndex = currentVolume
    ? outline.volumes.findIndex((v) => v.volume_id === currentVolume.volume_id)
    : -1;

  function save() {
    if (!chapter) return;
    const set = buildChapterPatchSet(
      chapter,
      titles,
      { title, slug, status, planned, volume },
      outline,
    );
    if (Object.keys(set).length === 0) return;

    // A finalized chapter guards its structure, not its prose: the outline
    // editor must stay usable for prose and title, and answer the server's
    // confirmation only when metadata actually changes.
    const needsConfirmation = isFinalized && hasStructuralEdit(set);
    if (needsConfirmation && !window.confirm(t('chapterInspector.finalizedConfirm'))) {
      return;
    }

    onPatchChapter(chapter.chapter, {
      work_id: workId,
      chapter_id: chapter.chapter,
      base_revision: baseRevision,
      set,
      ...(needsConfirmation ? { confirm_structural_edit: true } : {}),
    });
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle>{t('chapterInspector.title')}</CardTitle>
        <CardDescription>
          {t('chapterInspector.description', { chapter: chapter.chapter })}
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-3">
        {isPublished ? (
          <div className="rounded-card border border-red-700/30 bg-red-700/10 p-3 text-copy-13 text-red-1000">
            <AlertTriangle className="mr-1.5 inline h-4 w-4" aria-hidden />
            {t('chapterInspector.publishedWarning')}
          </div>
        ) : null}

        <MetaField label={t('chapterInspector.field.title')}>
          <input type="text" value={title} onChange={(e) => setTitle(e.target.value)} disabled={isPublished} className={INPUT_CLASS} />
        </MetaField>

        <MetaField label={t('chapterInspector.field.slug')}>
          <input type="text" value={slug} onChange={(e) => setSlug(e.target.value)} disabled={isPublished} className={INPUT_CLASS} />
        </MetaField>

        <div className="grid grid-cols-2 gap-3">
          <MetaField label={t('chapterInspector.field.status')}>
            <select
              value={status}
              onChange={(e) => setStatus(e.target.value as ChapterStatus)}
              disabled={isPublished}
              className={INPUT_CLASS}
            >
              {STATUS_OPTIONS.map((o) => (
                <option
                  key={o.value}
                  value={o.value}
                  disabled={!isChapterTransitionAllowed(chapter.status, o.value)}
                >
                  {t(o.labelKey)}
                </option>
              ))}
            </select>
          </MetaField>

          <MetaField label={t('chapterInspector.field.plannedWords')}>
            <input type="number" value={planned} onChange={(e) => setPlanned(e.target.value)} disabled={isPublished} className={INPUT_CLASS} />
          </MetaField>
        </div>

        <MetaField label={t('chapterInspector.field.volume')}>
          <select
            value={volume}
            onChange={(e) => {
              const next = Number.parseInt(e.target.value, 10);
              if (!Number.isNaN(next)) setVolume(String(next));
            }}
            disabled={isPublished}
            className={INPUT_CLASS}
          >
            <option value="">{t('chapterInspector.volume.unassigned')}</option>
            {outline.volumes.map((v) => (
              <option key={v.volume_id} value={v.volume_id}>
                {v.label.trim() || t('chapter.volume', { volume: v.volume_id })}
              </option>
            ))}
          </select>
        </MetaField>

        <div className="flex items-center gap-2 pt-1">
          {currentVolumeIndex > 0 ? (
            <Button
              variant="secondary"
              size="small"
              onClick={() =>
                onMove(chapter.chapter, outline.volumes[currentVolumeIndex - 1].volume_id)
              }
              disabled={isPublished}
            >
              <ChevronLeft className="h-4 w-4" aria-hidden /> {t('chapterInspector.movePrevVolume')}
            </Button>
          ) : null}
          {currentVolumeIndex >= 0 && currentVolumeIndex < outline.volumes.length - 1 ? (
            <Button
              variant="secondary"
              size="small"
              onClick={() =>
                onMove(chapter.chapter, outline.volumes[currentVolumeIndex + 1].volume_id)
              }
              disabled={isPublished}
            >
              {t('chapterInspector.moveNextVolume')} <ChevronRight className="h-4 w-4" aria-hidden />
            </Button>
          ) : null}
          <Button
            variant="primary"
            size="small"
            onClick={save}
            disabled={isPublished}
            className="ml-auto"
          >
            <Save className="h-4 w-4" aria-hidden /> {t('chapterInspector.save')}
          </Button>
        </div>

        <div className="border-t border-gray-alpha-400 pt-3">
          <ChapterOutlineContentEditor
            workId={workId}
            chapterNumber={chapter.chapter}
            baseRevision={baseRevision}
            volume={currentVolume?.volume_id}
            disabled={isPublished}
            onPatchChapter={onPatchChapter}
            patchIsPending={patchIsPending}
            isConflicting={isConflicting}
            contentVersion={contentVersion}
          />
        </div>
      </CardContent>
    </Card>
  );
}
