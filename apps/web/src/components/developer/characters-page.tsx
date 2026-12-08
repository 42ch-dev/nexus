/**
 * `/characters` is the single owner of the character surface: the list, the
 * create form (name + owned World for the atomic initial binding) and the
 * per-character binding panel all live here once (T6). T7 adds the authoring
 * surfaces for the selected character — pending review, memory review drain,
 * fragments, SOUL narrative and ToM beliefs — behind the row's `Artifacts`
 * action; T8 adds the knowledge browser/editor with the character-scoped
 * read/update/delete vs admitted-principal create split. Archive/restore are
 * deliberately absent — the wire contract notes product surfaces never
 * archive a Character, so the list is usable without them.
 *
 * Markup pattern follows `sessions-page.tsx`: app wiring (queries, router
 * reads, i18n copy) in this file, presentational pieces from `@/components/ui`.
 */
import { useEffect, useRef, useState, type FormEvent } from 'react';
import { RefreshCw } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { skipToken, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import type {
  AddKnowledgeEntryRequest,
  CaptureCharacterPendingReviewRequest,
  CharacterDetail,
  CharacterMemoryFragmentInfo,
  KnowledgeEntryDetail,
  KnowledgeViewItem,
  RecordCharacterTomRequest,
  UpdateKnowledgeEntryRequest,
} from '@42ch/nexus-contracts';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select } from '@/components/ui/select';
import { EmptyState, ErrorState, LoadingState } from '@/components/ui/states';
import { Textarea } from '@/components/ui/textarea';
import { useNexusClient } from '@/lib/client-context';
import { humanizeStatus, shortId } from '@/lib/format';
import { NexusClientError } from '@/lib/nexus';
import { queryKeys } from '@/lib/nexus/query-keys';

/** `/characters` page entry — the registry's `load` target. */
export function CharactersPage() {
  const { t } = useTranslation('characters');
  const client = useNexusClient();
  const qc = useQueryClient();

  const characters = useQuery({
    queryKey: queryKeys.characters.list(),
    queryFn: () => client.listCharacters(),
  });
  const create = useMutation({
    mutationFn: (request: { display_name: string; world_id: string }) =>
      client.createCharacter(request),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.characters.lists() });
    },
  });

  const [name, setName] = useState('');
  const [worldId, setWorldId] = useState('');
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [artifactId, setArtifactId] = useState<string | null>(null);

  const submitCreate = (event: FormEvent) => {
    event.preventDefault();
    const display_name = name.trim();
    const world_id = worldId.trim();
    if (!display_name || !world_id) return;
    create.mutate(
      { display_name, world_id },
      {
        onSuccess: () => {
          setName('');
          setWorldId('');
        },
      },
    );
  };

  const items = characters.data?.items ?? [];

  return (
    <div className="flex flex-col gap-4">
      <Card className="shadow-card">
        <CardHeader>
          <div className="flex items-center justify-between gap-2">
            <div>
              <CardTitle>{t('title')}</CardTitle>
              <CardDescription>{t('description')}</CardDescription>
            </div>
            <Button
              type="button"
              variant="tertiary"
              size="small"
              onClick={() => characters.refetch()}
              disabled={characters.isFetching}
              aria-label={t('refreshAria')}
            >
              <RefreshCw
                className={`h-4 w-4 ${characters.isFetching ? 'animate-spin' : ''}`}
                aria-hidden
              />
              {t('refresh')}
            </Button>
          </div>
        </CardHeader>
        <CardContent className="flex flex-col gap-4">
          <form onSubmit={submitCreate} className="flex flex-col gap-3" aria-label={t('create.title')}>
            <p className="text-copy-14 font-medium">{t('create.title')}</p>
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="flex flex-col gap-1">
                <Label htmlFor="character-name">{t('create.nameLabel')}</Label>
                <Input
                  id="character-name"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder={t('create.namePlaceholder')}
                />
              </div>
              <div className="flex flex-col gap-1">
                <Label htmlFor="character-world">{t('create.worldLabel')}</Label>
                <Input
                  id="character-world"
                  value={worldId}
                  onChange={(e) => setWorldId(e.target.value)}
                  placeholder={t('create.worldPlaceholder')}
                />
              </div>
            </div>
            <div className="flex items-center gap-3">
              <Button type="submit" size="small" disabled={create.isPending}>
                {create.isPending ? t('create.submitting') : t('create.submit')}
              </Button>
              {create.isError && (
                <p role="alert" className="text-copy-13 text-red-700">
                  {t('createError')}
                </p>
              )}
            </div>
          </form>

          {characters.isError ? (
            <ErrorState
              title={t('errorTitle')}
              description={t('errorDescription')}
              onRetry={() => characters.refetch()}
            />
          ) : characters.isLoading ? (
            <LoadingState label={t('loading')} />
          ) : items.length === 0 ? (
            <EmptyState title={t('emptyTitle')} description={t('emptyDescription')} />
          ) : (
            <ul className="flex flex-col divide-y rounded-card border">
              {items.map((c) => (
                <li
                  key={c.character_id}
                  className="flex items-center justify-between gap-2 px-4 py-3"
                >
                  <div>
                    <p className="text-copy-14 font-medium">{c.display_name}</p>
                    <p className="text-copy-13 text-gray-600">
                      {shortId(c.character_id)} · {humanizeStatus(c.status)}
                    </p>
                  </div>
                  <div className="flex items-center gap-2">
                    <Button
                      type="button"
                      variant="tertiary"
                      size="small"
                      onClick={() =>
                        setArtifactId(artifactId === c.character_id ? null : c.character_id)
                      }
                    >
                      {t('list.artifactsAction')}
                    </Button>
                    <Button
                      type="button"
                      variant="tertiary"
                      size="small"
                      onClick={() =>
                        setSelectedId(selectedId === c.character_id ? null : c.character_id)
                      }
                    >
                      {t('list.bindingsAction')}
                    </Button>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </CardContent>
      </Card>

      {selectedId &&
        (() => {
          const selected = items.find((c) => c.character_id === selectedId);
          return selected ? (
            <BindingsPanel
              key={`bindings:${selected.character_id}`}
              character={selected}
              onClose={() => setSelectedId(null)}
            />
          ) : null;
        })()}

      {artifactId &&
        (() => {
          const selected = items.find((c) => c.character_id === artifactId);
          return selected ? (
            <CharacterArtifactsPanel
              key={`artifacts:${selected.character_id}`}
              character={selected}
            />
          ) : null;
        })()}
    </div>
  );
}

/** Per-character World bindings: list + add (POST /v1/daemon/characters/:id/bindings). */
function BindingsPanel({
  character,
  onClose,
}: {
  character: CharacterDetail['character'];
  onClose: () => void;
}) {
  const { t } = useTranslation('characters');
  const client = useNexusClient();
  const qc = useQueryClient();

  const bindings = useQuery({
    queryKey: queryKeys.characters.bindings.list(character.character_id),
    queryFn: () => client.listCharacterBindings(character.character_id),
  });
  const addBinding = useMutation({
    mutationFn: (request: { world_id: string; world_sheet_entry_id?: string }) =>
      client.addCharacterBinding(character.character_id, request),
    onSuccess: () => {
      void qc.invalidateQueries({
        queryKey: queryKeys.characters.bindings.lists(),
      });
    },
  });

  const [worldId, setWorldId] = useState('');
  const [sheetId, setSheetId] = useState('');

  const submitBind = (event: FormEvent) => {
    event.preventDefault();
    const world_id = worldId.trim();
    if (!world_id) return;
    const sheet = sheetId.trim();
    addBinding.mutate(
      sheet ? { world_id, world_sheet_entry_id: sheet } : { world_id },
      {
        onSuccess: () => {
          setWorldId('');
          setSheetId('');
        },
      },
    );
  };

  const items = bindings.data?.items ?? [];

  return (
    <Card className="shadow-card" data-testid="bindings-panel">
      <CardHeader>
        <div className="flex items-center justify-between gap-2">
          <div>
            <CardTitle>{t('bindings.title', { name: character.display_name })}</CardTitle>
          </div>
          <Button type="button" variant="tertiary" size="small" onClick={onClose}>
            {t('bindings.close')}
          </Button>
        </div>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        {bindings.isError ? (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('bindings.error')}
          </p>
        ) : bindings.isLoading ? (
          <LoadingState label={t('bindings.loading')} />
        ) : items.length === 0 ? (
          <EmptyState title={t('bindings.empty')} description="" />
        ) : (
          <ul className="flex flex-col divide-y rounded-card border">
            {items.map((b) => (
              <li key={b.binding_id} className="flex items-center justify-between gap-2 px-4 py-3">
                <p className="text-copy-14">{b.world_id}</p>
                <p className="text-copy-13 text-gray-600">
                  {b.world_sheet_entry_id ? shortId(b.world_sheet_entry_id) : '—'}
                </p>
              </li>
            ))}
          </ul>
        )}

        <form onSubmit={submitBind} className="flex flex-col gap-3" aria-label={t('bindings.addTitle')}>
          <p className="text-copy-14 font-medium">{t('bindings.addTitle')}</p>
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="flex flex-col gap-1">
              <Label htmlFor="binding-world">{t('bindings.worldLabel')}</Label>
              <Input
                id="binding-world"
                value={worldId}
                onChange={(e) => setWorldId(e.target.value)}
                placeholder={t('bindings.worldPlaceholder')}
              />
            </div>
            <div className="flex flex-col gap-1">
              <Label htmlFor="binding-sheet">{t('bindings.sheetLabel')}</Label>
              <Input
                id="binding-sheet"
                value={sheetId}
                onChange={(e) => setSheetId(e.target.value)}
                placeholder={t('bindings.sheetPlaceholder')}
              />
            </div>
          </div>
          <div className="flex items-center gap-3">
            <Button type="submit" size="small" disabled={addBinding.isPending}>
              {addBinding.isPending ? t('bindings.submitting') : t('bindings.submit')}
            </Button>
            {addBinding.isError && (
              <p role="alert" className="text-copy-13 text-red-700">
                {t('bindError')}
              </p>
            )}
          </div>
        </form>
      </CardContent>
    </Card>
  );
}

function CharacterArtifactsPanel({ character }: { character: CharacterDetail['character'] }) {
  return (
    <div className="flex flex-col gap-4">
      <PendingReviewSection character={character} />
      <ReviewSection characterId={character.character_id} />
      <FragmentsSection characterId={character.character_id} />
      <SoulSection characterId={character.character_id} />
      <TomSection character={character} />
      <KnowledgeSection character={character} />
    </div>
  );
}

/** Pending review queue: count + list + capture + delete. */
function PendingReviewSection({ character }: { character: CharacterDetail['character'] }) {
  const { t } = useTranslation('characters');
  const client = useNexusClient();
  const qc = useQueryClient();
  const characterId = character.character_id;

  const pending = useQuery({
    queryKey: queryKeys.characters.memory.pendingList(characterId),
    queryFn: () => client.listCharacterPendingReviews(characterId),
  });
  const count = useQuery({
    queryKey: queryKeys.characters.memory.count(characterId),
    queryFn: () => client.countCharacterPendingReviews(characterId),
  });
  const capture = useMutation({
    mutationFn: (request: CaptureCharacterPendingReviewRequest) =>
      client.captureCharacterPendingReview(characterId, request),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.characters.memory.pendingLists() });
      void qc.invalidateQueries({ queryKey: queryKeys.characters.memory.count(characterId) });
    },
  });
  const remove = useMutation({
    mutationFn: (pendingId: string) => client.deleteCharacterPendingReview(characterId, pendingId),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.characters.memory.pendingLists() });
      void qc.invalidateQueries({ queryKey: queryKeys.characters.memory.count(characterId) });
    },
  });

  const [sessionId, setSessionId] = useState('');
  const [digest, setDigest] = useState('');
  const [taskKind, setTaskKind] = useState('');
  const [bindingId, setBindingId] = useState('');

  const submitCapture = (event: FormEvent) => {
    event.preventDefault();
    const session_id = sessionId.trim();
    const raw_digest = digest.trim();
    if (!session_id || !raw_digest) return;
    const task_kind = taskKind.trim();
    const binding_id = bindingId.trim();
    capture.mutate(
      {
        pending_id: crypto.randomUUID(),
        session_id,
        raw_digest,
        ...(task_kind ? { task_kind } : {}),
        ...(binding_id ? { binding_id } : {}),
      },
      {
        onSuccess: () => {
          setSessionId('');
          setDigest('');
          setTaskKind('');
          setBindingId('');
        },
      },
    );
  };

  const items = pending.data?.items ?? [];

  return (
    <Card className="shadow-card">
      <CardHeader>
        <CardTitle>{t('pending.title', { name: character.display_name })}</CardTitle>
        {count.data && <CardDescription>{t('pending.count', { count: count.data.count })}</CardDescription>}
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        {pending.isError ? (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('pending.error')}
          </p>
        ) : pending.isLoading ? (
          <LoadingState label={t('pending.loading')} />
        ) : items.length === 0 ? (
          <EmptyState title={t('pending.empty')} description="" />
        ) : (
          <ul className="flex flex-col divide-y rounded-card border">
            {items.map((p) => (
              <li
                key={p.pending_id}
                className="flex items-center justify-between gap-2 px-4 py-3"
              >
                <div>
                  <p className="text-copy-14">{p.raw_digest}</p>
                  <p className="text-copy-13 text-gray-600">
                    {p.task_kind} · {shortId(p.session_id)}
                  </p>
                </div>
                <Button
                  type="button"
                  variant="tertiary"
                  size="small"
                  disabled={remove.isPending}
                  onClick={() => remove.mutate(p.pending_id)}
                >
                  {t('pending.delete')}
                </Button>
              </li>
            ))}
          </ul>
        )}
        {remove.isError && (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('pending.deleteError')}
          </p>
        )}

        <form onSubmit={submitCapture} className="flex flex-col gap-3" aria-label={t('pending.captureTitle')}>
          <p className="text-copy-14 font-medium">{t('pending.captureTitle')}</p>
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="flex flex-col gap-1">
              <Label htmlFor="pending-session">{t('pending.sessionLabel')}</Label>
              <Input
                id="pending-session"
                value={sessionId}
                onChange={(e) => setSessionId(e.target.value)}
                placeholder={t('pending.sessionPlaceholder')}
              />
            </div>
            <div className="flex flex-col gap-1">
              <Label htmlFor="pending-kind">{t('pending.kindLabel')}</Label>
              <Input
                id="pending-kind"
                value={taskKind}
                onChange={(e) => setTaskKind(e.target.value)}
                placeholder={t('pending.kindPlaceholder')}
              />
            </div>
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="pending-digest">{t('pending.digestLabel')}</Label>
            <Textarea
              id="pending-digest"
              value={digest}
              onChange={(e) => setDigest(e.target.value)}
              placeholder={t('pending.digestPlaceholder')}
            />
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="pending-binding">{t('pending.bindingLabel')}</Label>
            <Input
              id="pending-binding"
              value={bindingId}
              onChange={(e) => setBindingId(e.target.value)}
              placeholder={t('pending.bindingPlaceholder')}
            />
          </div>
          <div className="flex items-center gap-3">
            <Button type="submit" size="small" disabled={capture.isPending}>
              {capture.isPending ? t('pending.submitting') : t('pending.submit')}
            </Button>
            {capture.isError && (
              <p role="alert" className="text-copy-13 text-red-700">
                {t('pending.captureError')}
              </p>
            )}
          </div>
        </form>
      </CardContent>
    </Card>
  );
}

/** Memory review drain: one bounded batch through the shared review pipeline. */
function ReviewSection({ characterId }: { characterId: string }) {
  const { t } = useTranslation('characters');
  const client = useNexusClient();
  const qc = useQueryClient();

  const review = useMutation({
    mutationFn: () => client.reviewCharacterMemory(characterId, {}),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.characters.memory.pendingLists() });
      void qc.invalidateQueries({ queryKey: queryKeys.characters.memory.count(characterId) });
      void qc.invalidateQueries({ queryKey: queryKeys.characters.memory.fragments(characterId) });
      void qc.invalidateQueries({ queryKey: queryKeys.characters.soul.narrative(characterId) });
    },
  });

  const result = review.data;

  return (
    <Card className="shadow-card">
      <CardHeader>
        <CardTitle>{t('review.title')}</CardTitle>
        <CardDescription>{t('review.description')}</CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        <div className="flex items-center gap-3">
          <Button type="button" size="small" disabled={review.isPending} onClick={() => review.mutate()}>
            {review.isPending ? t('review.running') : t('review.run')}
          </Button>
          {review.isError && (
            <p role="alert" className="text-copy-13 text-red-700">
              {t('review.error')}
            </p>
          )}
        </div>
        {result && (
          <>
            <p className="text-copy-14">
              {t('review.result', {
                promoted: result.promoted,
                fragmented: result.fragmented,
                dropped: result.dropped,
                processed: result.processed ?? 0,
              })}
            </p>
            {result.has_more && <p className="text-copy-13 text-gray-600">{t('review.more')}</p>}
          </>
        )}
      </CardContent>
    </Card>
  );
}

/** Binding-local memory fragments: list + explicit revision-checked promotion. */
function FragmentsSection({ characterId }: { characterId: string }) {
  const { t } = useTranslation('characters');
  const client = useNexusClient();
  const qc = useQueryClient();

  const fragments = useQuery({
    queryKey: queryKeys.characters.memory.fragments(characterId),
    queryFn: () => client.listCharacterMemoryFragments(characterId),
  });
  const promote = useMutation({
    mutationFn: (fragment: CharacterMemoryFragmentInfo) =>
      client.promoteCharacterFragment(characterId, fragment.fragment_id, {
        expected_revision: fragment.revision,
      }),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.characters.memory.fragments(characterId) });
    },
  });

  const items = fragments.data?.fragments ?? [];

  return (
    <Card className="shadow-card">
      <CardHeader>
        <CardTitle>{t('fragments.title')}</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        {fragments.isError ? (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('fragments.error')}
          </p>
        ) : fragments.isLoading ? (
          <LoadingState label={t('fragments.loading')} />
        ) : items.length === 0 ? (
          <EmptyState title={t('fragments.empty')} description="" />
        ) : (
          <ul className="flex flex-col divide-y rounded-card border">
            {items.map((f) => (
              <li
                key={f.fragment_id}
                className="flex items-center justify-between gap-2 px-4 py-3"
              >
                <div>
                  <p className="text-copy-14">{f.summary}</p>
                  <p className="text-copy-13 text-gray-600">
                    {f.keywords.join(', ')} · rev {f.revision}
                  </p>
                </div>
                {f.binding_id && (
                  <Button
                    type="button"
                    variant="tertiary"
                    size="small"
                    disabled={promote.isPending}
                    onClick={() => promote.mutate(f)}
                  >
                    {t('fragments.promote')}
                  </Button>
                )}
              </li>
            ))}
          </ul>
        )}
        {promote.isError && (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('fragments.promoteError')}
          </p>
        )}
      </CardContent>
    </Card>
  );
}

/** SOUL narrative: read the cache; regenerate explicitly on demand. */
function SoulSection({ characterId }: { characterId: string }) {
  const { t } = useTranslation('characters');
  const client = useNexusClient();
  const qc = useQueryClient();

  const soul = useQuery({
    queryKey: queryKeys.characters.soul.narrative(characterId),
    queryFn: () => client.reflectCharacterSoul(characterId, { force_regenerate: false }),
  });
  const regenerate = useMutation({
    mutationFn: () => client.reflectCharacterSoul(characterId, { force_regenerate: true }),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.characters.soul.narrative(characterId) });
    },
  });

  const data = soul.data;

  return (
    <Card className="shadow-card">
      <CardHeader>
        <div className="flex items-center justify-between gap-2">
          <div>
            <CardTitle>{t('soul.title')}</CardTitle>
          </div>
          <Button
            type="button"
            variant="tertiary"
            size="small"
            disabled={regenerate.isPending}
            onClick={() => regenerate.mutate()}
          >
            {regenerate.isPending ? t('soul.regenerating') : t('soul.regenerate')}
          </Button>
        </div>
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        {soul.isError ? (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('soul.error')}
          </p>
        ) : soul.isLoading ? (
          <LoadingState label={t('soul.loading')} />
        ) : data ? (
          <>
            <p className="text-copy-13 text-gray-600">
              {t('soul.state', { state: data.state })} ·{' '}
              {t('soul.stats', {
                count: data.current_fragment_count,
                keywords: data.current_distinct_keyword_count,
              })}
            </p>
            {data.narrative ? (
              <p className="text-copy-14">{data.narrative}</p>
            ) : data.state === 'insufficient_data' ? (
              <p className="text-copy-14">{t('soul.insufficient')}</p>
            ) : (
              <p className="text-copy-14">{t('soul.ungenerated')}</p>
            )}
          </>
        ) : null}
        {regenerate.isError && (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('soul.regenerateError')}
          </p>
        )}
      </CardContent>
    </Card>
  );
}

function TomSection({ character }: { character: CharacterDetail['character'] }) {
  const { t } = useTranslation('characters');
  const client = useNexusClient();
  const qc = useQueryClient();
  const characterId = character.character_id;

  const bindings = useQuery({
    queryKey: queryKeys.characters.bindings.list(characterId),
    queryFn: () => client.listCharacterBindings(characterId),
  });
  const [bindingId, setBindingId] = useState('');
  const binding = (bindings.data?.items ?? []).find((b) => b.binding_id === bindingId);
  const scope = binding ? { binding_id: binding.binding_id, world_id: binding.world_id } : null;

  const tom = useQuery({
    queryKey: queryKeys.characters.tom.list(characterId, scope ?? {}),
    queryFn: () => client.listCharacterTom(characterId, scope!),
    enabled: scope !== null,
  });
  // The binding scope travels with the request so a late retry or settlement
  // cannot re-read a selection the user has since changed.
  const record = useMutation({
    mutationFn: (request: RecordCharacterTomRequest) =>
      client.recordCharacterTom(characterId, request),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.characters.tom.lists() });
    },
  });

  const [carrierId, setCarrierId] = useState('');
  const [revision, setRevision] = useState('');
  const [holder, setHolder] = useState('');
  const [proposition, setProposition] = useState('');
  const [order, setOrder] = useState('');

  const submitRecord = (event: FormEvent) => {
    event.preventDefault();
    if (!scope) return;
    const carrier_entry_id = carrierId.trim();
    const holderValue = holder.trim();
    const propositionValue = proposition.trim();
    const expected_revision = Number.parseInt(revision, 10);
    const orderValue = Number.parseInt(order, 10);
    if (!carrier_entry_id || !holderValue || !propositionValue || Number.isNaN(expected_revision) || Number.isNaN(orderValue))
      return;
    record.mutate(
      {
        binding_id: scope.binding_id,
        world_id: scope.world_id,
        carrier_entry_id,
        expected_revision,
        holder: holderValue,
        proposition: propositionValue,
        order: orderValue,
      },
      {
        onSuccess: () => {
          setCarrierId('');
          setRevision('');
          setHolder('');
          setProposition('');
          setOrder('');
        },
      },
    );
  };

  const items = tom.data?.items ?? [];
  const bindingItems = bindings.data?.items ?? [];

  return (
    <Card className="shadow-card">
      <CardHeader>
        <CardTitle>{t('tom.title')}</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        {bindings.isError ? (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('tom.bindingsError')}
          </p>
        ) : bindings.isLoading ? (
          <LoadingState label={t('tom.bindingsLoading')} />
        ) : bindingItems.length === 0 ? (
          <EmptyState title={t('tom.noBindings')} description="" />
        ) : (
          <div className="flex flex-col gap-1">
            <Label htmlFor="tom-binding">{t('tom.bindingLabel')}</Label>
            <Select
              id="tom-binding"
              value={bindingId}
              onChange={(e) => setBindingId(e.target.value)}
            >
              <option value="">{t('tom.selectBinding')}</option>
              {bindingItems.map((b) => (
                <option key={b.binding_id} value={b.binding_id}>
                  {b.world_id} ({shortId(b.binding_id)})
                </option>
              ))}
            </Select>
          </div>
        )}

        {scope &&
          (tom.isError ? (
            <p role="alert" className="text-copy-13 text-red-700">
              {t('tom.error')}
            </p>
          ) : tom.isLoading ? (
            <LoadingState label={t('tom.loading')} />
          ) : items.length === 0 ? (
            <EmptyState title={t('tom.empty')} description="" />
          ) : (
            <ul className="flex flex-col divide-y rounded-card border">
              {items.map((row) => (
                <li
                  key={`${row.carrier_entry_id}:${row.row_ordinal}`}
                  className="flex items-center justify-between gap-2 px-4 py-3"
                >
                  <div>
                    <p className="text-copy-14">{row.proposition}</p>
                    <p className="text-copy-13 text-gray-600">
                      L{row.order} · {shortId(row.holder)}
                      {row.truth ? ` · ${row.truth}` : ''}
                    </p>
                  </div>
                </li>
              ))}
            </ul>
          ))}

        {scope && (
          <form onSubmit={submitRecord} className="flex flex-col gap-3" aria-label={t('tom.recordTitle')}>
            <p className="text-copy-14 font-medium">{t('tom.recordTitle')}</p>
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="flex flex-col gap-1">
                <Label htmlFor="tom-carrier">{t('tom.carrierLabel')}</Label>
                <Input
                  id="tom-carrier"
                  value={carrierId}
                  onChange={(e) => setCarrierId(e.target.value)}
                  placeholder={t('tom.carrierPlaceholder')}
                />
              </div>
              <div className="flex flex-col gap-1">
                <Label htmlFor="tom-revision">{t('tom.revisionLabel')}</Label>
                <Input
                  id="tom-revision"
                  inputMode="numeric"
                  value={revision}
                  onChange={(e) => setRevision(e.target.value)}
                  placeholder="0"
                />
              </div>
              <div className="flex flex-col gap-1">
                <Label htmlFor="tom-holder">{t('tom.holderLabel')}</Label>
                <Input
                  id="tom-holder"
                  value={holder}
                  onChange={(e) => setHolder(e.target.value)}
                  placeholder={characterId}
                />
              </div>
              <div className="flex flex-col gap-1">
                <Label htmlFor="tom-order">{t('tom.orderLabel')}</Label>
                <Input
                  id="tom-order"
                  inputMode="numeric"
                  value={order}
                  onChange={(e) => setOrder(e.target.value)}
                  placeholder="1"
                />
              </div>
            </div>
            <div className="flex flex-col gap-1">
              <Label htmlFor="tom-proposition">{t('tom.propositionLabel')}</Label>
              <Textarea
                id="tom-proposition"
                value={proposition}
                onChange={(e) => setProposition(e.target.value)}
                placeholder={t('tom.propositionPlaceholder')}
              />
            </div>
            <div className="flex items-center gap-3">
              <Button type="submit" size="small" disabled={record.isPending}>
                {record.isPending ? t('tom.submitting') : t('tom.submit')}
              </Button>
              {record.isError && (
                <p role="alert" className="text-copy-13 text-red-700">
                  {t('tom.recordError')}
                </p>
              )}
            </div>
          </form>
        )}
      </CardContent>
    </Card>
  );
}

/**
 * Save lifecycle for one knowledge entry, held in the query cache so closing
 * the Artifacts panel (which unmounts the section) cannot forget that a save is
 * still on the wire or that this entry's seeded revision was refused.
 */
interface KnowledgeSaveState {
  inFlight: number;
  /** Highest seeded revision the server refused as stale; -1 when none. */
  rejectedRevision: number;
}

const EMPTY_SAVE_STATE: KnowledgeSaveState = { inFlight: 0, rejectedRevision: -1 };

/**
 * Edit sessions are opaque and module-scoped: a per-mount counter restarts at 0,
 * so a settlement from an unmounted section could carry the same id as the
 * remounted section's first session and close its fresh draft.
 */
let lastEditSessionId = 0;
const allocateEditSessionId = () => {
  lastEditSessionId += 1;
  return lastEditSessionId;
};

/**
 * Only a refused `expected_revision` is a stale edit. The same 409 also carries
 * role contention (`character_busy`), which says nothing about the row's
 * revision and must not evict or relabel the draft.
 */
const isRevisionConflict = (error: unknown) => {
  if (!(error instanceof NexusClientError) || error.status !== 409) return false;
  const details = error.details as { conflict_code?: unknown } | null | undefined;
  return details?.conflict_code === 'knowledge_revision_conflict';
};

function audienceFor(value: string, characterId: string) {
  return value === 'author-only'
    ? ({ kind: 'author-only' } as const)
    : value === 'character-private'
      ? ({ kind: 'character-private', character_id: characterId } as const)
      : ({ kind: 'shared' } as const);
}

/**
 * Keyed by entry only: a background detail refetch (a revision the author never
 * asked for) must not remount this form and drop typed text. `seededRevision`
 * is the revision that seeded the visible text — the cached detail at mount, or
 * the saved row after a patch — so a newer detail revision is a stale notice
 * and the save keeps the seeded revision for the server CAS to refuse rather
 * than silently overwriting the newer entry.
 */
function KnowledgeEditForm({
  characterId,
  detail,
  liveRevision,
  rejectedRevision,
  saving,
  error,
  onSave,
  onCancel,
}: {
  characterId: string;
  detail: KnowledgeEntryDetail;
  /** The revision currently on the server; `detail` keeps the seeded text. */
  liveRevision: number;
  /** Persisted refusal for this entry; a draft seeded at or below it cannot save. */
  rejectedRevision: number;
  saving: boolean;
  error: unknown;
  onSave: (request: UpdateKnowledgeEntryRequest) => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation('characters');
  const [seededRevision] = useState(detail.item.revision);
  const isStale = liveRevision !== seededRevision;
  const conflict = isRevisionConflict(error);
  // A refused revision stays refused until a genuinely newer detail is loaded.
  const blockedByRejection = seededRevision <= rejectedRevision;
  // The refusal alert already carries the recovery instruction; the status
  // line is for the non-conflict states, and a blocked draft explains the
  // refusal instead of claiming a background edit happened.
  const statusNotice = conflict
    ? null
    : blockedByRejection
      ? t('knowledge.editBlocked')
      : isStale
        ? t('knowledge.editStale')
        : null;

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const readField = (name: string) => {
      const value = fields.get(name);
      return typeof value === 'string' ? value : '';
    };
    const canonical_name = readField('canonical_name').trim();
    if (!canonical_name) return;
    const summary = readField('summary').trim();
    const audienceValue = readField('audience');
    onSave({
      expected_revision: seededRevision,
      canonical_name,
      summary: summary === '' ? null : summary,
      ...(audienceValue ? { audience: audienceFor(audienceValue, characterId) } : {}),
    });
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-3" aria-label={t('knowledge.editTitle')}>
      <p className="text-copy-14 font-medium">{t('knowledge.editTitle')}</p>
      {statusNotice && (
        <p role="status" className="text-copy-13 text-amber-700">
          {statusNotice}
        </p>
      )}
      <div className="flex flex-col gap-1">
        <Label htmlFor="knowledge-edit-name">{t('knowledge.nameLabel')}</Label>
        <Input
          id="knowledge-edit-name"
          name="canonical_name"
          defaultValue={detail.item.canonical_name}
        />
      </div>
      <div className="flex flex-col gap-1">
        <Label htmlFor="knowledge-edit-summary">{t('knowledge.summaryLabel')}</Label>
        <Textarea id="knowledge-edit-summary" name="summary" defaultValue={detail.summary ?? ''} />
      </div>
      <div className="flex flex-col gap-1">
        <Label htmlFor="knowledge-edit-audience">{t('knowledge.audienceLabel')}</Label>
        <Select id="knowledge-edit-audience" name="audience" defaultValue="">
          <option value="">{t('knowledge.audienceKeep')}</option>
          <option value="shared">{t('knowledge.audienceShared')}</option>
          <option value="author-only">{t('knowledge.audienceAuthorOnly')}</option>
          <option value="character-private">{t('knowledge.audienceCharacterPrivate')}</option>
        </Select>
      </div>
      <div className="flex items-center gap-3">
        <Button
          type="submit"
          size="small"
          disabled={saving || isStale || conflict || blockedByRejection}
        >
          {saving ? t('knowledge.saving') : t('knowledge.save')}
        </Button>
        <Button type="button" variant="tertiary" size="small" onClick={onCancel}>
          {t('knowledge.cancel')}
        </Button>
        {conflict ? (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('knowledge.editConflict')}
          </p>
        ) : error ? (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('knowledge.editError')}
          </p>
        ) : null}
      </div>
    </form>
  );
}

function KnowledgeSection({ character }: { character: CharacterDetail['character'] }) {
  const { t } = useTranslation('characters');
  const client = useNexusClient();
  const qc = useQueryClient();
  const characterId = character.character_id;

  const knowledge = useQuery({
    queryKey: queryKeys.characters.knowledge.list(characterId),
    queryFn: () => client.listCharacterKnowledge(characterId),
  });

  const [editingId, setEditingId] = useState<string | null>(null);
  // The draft's own copy of the detail. Holding it here keeps an open form
  // rendered when the cached row is evicted underneath it (revision conflict),
  // so the typed text and the refusal stay on screen.
  const [openDetail, setOpenDetail] = useState<KnowledgeEntryDetail | null>(null);
  // Settling callbacks are not tied to the render they were born in: a save for
  // entry A can land after the editor moved to another entry — or after a cancel
  // and reopen of the same entry. Both the open entry and an edit-session id are
  // latched in the same tick as the state change (never from render, never from
  // a passive effect) so a settlement can tell its own session apart.
  const editingRef = useRef<string | null>(null);
  const sessionRef = useRef(0);
  // Save lifecycle is cache data observed without fetching: the query has no
  // queryFn and is disabled, so `setQueryData` (from this section or from one
  // that already unmounted) is the only writer, and an invalidate/refetch can
  // never commit a stale snapshot over a newer settlement.
  const readSaveState = (entryId: string) =>
    qc.getQueryData<KnowledgeSaveState>(queryKeys.characters.knowledge.saveState(characterId, entryId)) ??
    EMPTY_SAVE_STATE;
  const writeSaveState = (
    entryId: string,
    update: (state: KnowledgeSaveState) => KnowledgeSaveState,
  ) => {
    qc.setQueryData<KnowledgeSaveState>(
      queryKeys.characters.knowledge.saveState(characterId, entryId),
      update(readSaveState(entryId)),
    );
  };
  const saveStateQuery = useQuery<KnowledgeSaveState>({
    queryKey: queryKeys.characters.knowledge.saveState(characterId, editingId ?? ''),
    queryFn: skipToken,
    staleTime: Infinity,
  });
  const saveState = saveStateQuery.data ?? EMPTY_SAVE_STATE;
  // A failure belongs to the execution that produced it, keyed by its edit
  // session: a late settlement from an older session must neither replace nor
  // clear the error of the session on screen.
  const [failuresBySession, setFailuresBySession] = useState<
    Record<number, { entryId: string; error: unknown }>
  >({});
  const openEntry = (entryId: string | null) => {
    sessionRef.current = allocateEditSessionId();
    editingRef.current = entryId;
    setFailuresBySession({});
    setEditingId(entryId);
  };
  const detailKey = queryKeys.characters.knowledge.detail(characterId, editingId ?? '');
  const detail = useQuery({
    queryKey: detailKey,
    queryFn: () => client.getCharacterKnowledge(characterId, editingId!),
    enabled: editingId !== null,
  });
  useEffect(() => {
    if (editingId && detail.data) setOpenDetail(detail.data);
  }, [editingId, detail.data]);

  useEffect(() => {
    if (!editingId || !detail.data) return;
    const key = queryKeys.characters.knowledge.saveState(characterId, editingId);
    const cached = qc.getQueryData<KnowledgeSaveState>(key);
    if (cached && cached.rejectedRevision >= 0 && detail.data.item.revision > cached.rejectedRevision) {
      qc.setQueryData<KnowledgeSaveState>(key, { ...cached, rejectedRevision: -1 });
    }
  }, [characterId, detail.data, editingId, qc]);

  const patch = useMutation({
    // The entry and the edit session travel with the request so a save that
    // settles after the editor moved — to another entry or to a fresh draft of
    // the same entry — cannot seed, close or evict the wrong session.
    mutationFn: ({
      entryId,
      request,
    }: {
      entryId: string;
      sessionId: number;
      request: UpdateKnowledgeEntryRequest;
    }) => client.patchCharacterKnowledge(characterId, entryId, request),
    onMutate: ({ entryId, sessionId }) => {
      setFailuresBySession((failures) => {
        if (!(sessionId in failures)) return failures;
        const rest = { ...failures };
        delete rest[sessionId];
        return rest;
      });
      writeSaveState(entryId, (state) => ({ ...state, inFlight: state.inFlight + 1 }));
    },
    onSettled: (_data, _error, { entryId }) => {
      writeSaveState(entryId, (state) => ({
        ...state,
        inFlight: Math.max(0, state.inFlight - 1),
      }));
    },
    onSuccess: async (saved, { entryId, sessionId }) => {
      const savedKey = queryKeys.characters.knowledge.detail(characterId, entryId);
      // A detail read started before the save would land after it and overwrite
      // the saved row; cancel it before seeding the cache.
      await qc.cancelQueries({ queryKey: savedKey });
      qc.setQueryData(savedKey, saved);
      // The seed still lands for the saved entry, so a newer draft of it sees
      // the saved revision and flags itself stale instead of silently winning.
      if (editingRef.current === entryId && sessionRef.current === sessionId) {
        setOpenDetail(null);
        openEntry(null);
      }
      void qc.invalidateQueries({ queryKey: queryKeys.characters.knowledge.lists() });
    },
    onError: (error, { entryId, sessionId, request }) => {
      setFailuresBySession((failures) => ({ ...failures, [sessionId]: { entryId, error } }));
      // Evict at the refusal, not at session end: the Artifacts panel can be
      // closed (unmounting this section) or the entry switched without a close
      // handler running, and the evicted row must never seed another save.
      if (!isRevisionConflict(error)) return;
      writeSaveState(entryId, (state) => ({
        ...state,
        rejectedRevision: Math.max(state.rejectedRevision, request.expected_revision),
      }));
      qc.removeQueries({ queryKey: queryKeys.characters.knowledge.detail(characterId, entryId) });
    },
  });
  const remove = useMutation({
    mutationFn: (entry: KnowledgeViewItem) =>
      client.deleteCharacterKnowledge(characterId, entry.entry_id, {
        expected_revision: entry.revision,
      }),
    onSuccess: (_data, entry) => {
      if (editingRef.current === entry.entry_id) openEntry(null);
      void qc.invalidateQueries({
        queryKey: queryKeys.characters.knowledge.detail(characterId, entry.entry_id),
      });
      void qc.invalidateQueries({ queryKey: queryKeys.characters.knowledge.lists() });
    },
  });
  const create = useMutation({
    mutationFn: (request: AddKnowledgeEntryRequest) => client.createActorKnowledgeEntry(request),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.characters.knowledge.lists() });
    },
  });

  const [createName, setCreateName] = useState('');
  const [createSummary, setCreateSummary] = useState('');
  const [createAudience, setCreateAudience] = useState('shared');

  const submitCreate = (event: FormEvent) => {
    event.preventDefault();
    const canonical_name = createName.trim();
    if (!canonical_name) return;
    const summary = createSummary.trim();
    create.mutate(
      {
        owner_kind: 'character',
        character_id: characterId,
        block_type: 'character',
        canonical_name,
        ...(summary ? { summary } : {}),
        audience: audienceFor(createAudience, characterId),
      },
      {
        onSuccess: () => {
          setCreateName('');
          setCreateSummary('');
          setCreateAudience('shared');
        },
      },
    );
  };

  // A mutation error belongs to the edit session that produced it: opening or
  // closing the editor starts a clean one.
  const closeEdit = () => {
    patch.reset();
    setOpenDetail(null);
    openEntry(null);
  };

  const toggleEdit = (entryId: string) => {
    if (editingId === entryId) {
      closeEdit();
      return;
    }
    patch.reset();
    setOpenDetail(null);
    openEntry(entryId);
  };

  const items = knowledge.data?.items ?? [];

  return (
    <Card className="shadow-card">
      <CardHeader>
        <CardTitle>{t('knowledge.title', { name: character.display_name })}</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        {knowledge.isError ? (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('knowledge.error')}
          </p>
        ) : knowledge.isLoading ? (
          <LoadingState label={t('knowledge.loading')} />
        ) : items.length === 0 ? (
          <EmptyState title={t('knowledge.empty')} description="" />
        ) : (
          <ul className="flex flex-col divide-y rounded-card border">
            {items.map((entry) => (
              <li
                key={entry.entry_id}
                className="flex items-center justify-between gap-2 px-4 py-3"
              >
                <div>
                  <p className="text-copy-14">{entry.canonical_name}</p>
                  <p className="text-copy-13 text-gray-600">
                    {entry.block_type} · rev {entry.revision}
                    {entry.disclosure ? ` · ${entry.disclosure}` : ''}
                  </p>
                </div>
                <div className="flex items-center gap-2">
                  <Button
                    type="button"
                    variant="tertiary"
                    size="small"
                    onClick={() => toggleEdit(entry.entry_id)}
                  >
                    {t('knowledge.edit')}
                  </Button>
                  <Button
                    type="button"
                    variant="tertiary"
                    size="small"
                    disabled={remove.isPending}
                    onClick={() => remove.mutate(entry)}
                  >
                    {t('knowledge.delete')}
                  </Button>
                </div>
              </li>
            ))}
          </ul>
        )}
        {remove.isError && (
          <p role="alert" className="text-copy-13 text-red-700">
            {t('knowledge.deleteError')}
          </p>
        )}

        {editingId &&
          (() => {
            const formDetail = detail.data ?? openDetail;
            if (formDetail) {
              // Only the session on screen may show its own failure.
              const failure = failuresBySession[sessionRef.current];
              const currentFailure =
                failure && failure.entryId === formDetail.item.entry_id ? failure.error : null;
              return (
                <KnowledgeEditForm
                  key={formDetail.item.entry_id}
                  characterId={characterId}
                  detail={formDetail}
                  liveRevision={detail.data?.item.revision ?? formDetail.item.revision}
                  saving={saveState.inFlight > 0}
                  rejectedRevision={saveState.rejectedRevision}
                  error={currentFailure}
                  onSave={(request) =>
                    patch.mutate({
                      entryId: formDetail.item.entry_id,
                      sessionId: sessionRef.current,
                      request,
                    })
                  }
                  onCancel={closeEdit}
                />
              );
            }
            return detail.isError ? (
              <p role="alert" className="text-copy-13 text-red-700">
                {t('knowledge.editLoadError')}
              </p>
            ) : (
              <LoadingState label={t('knowledge.editLoading')} />
            );
          })()}

        <form
          onSubmit={submitCreate}
          className="flex flex-col gap-3"
          aria-label={t('knowledge.createTitle')}
        >
          <p className="text-copy-14 font-medium">{t('knowledge.createTitle')}</p>
          <div className="flex flex-col gap-1">
            <Label htmlFor="knowledge-create-name">{t('knowledge.nameLabel')}</Label>
            <Input
              id="knowledge-create-name"
              value={createName}
              onChange={(e) => setCreateName(e.target.value)}
              placeholder={t('knowledge.namePlaceholder')}
            />
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="knowledge-create-summary">{t('knowledge.summaryLabel')}</Label>
            <Textarea
              id="knowledge-create-summary"
              value={createSummary}
              onChange={(e) => setCreateSummary(e.target.value)}
              placeholder={t('knowledge.summaryPlaceholder')}
            />
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="knowledge-create-audience">{t('knowledge.audienceLabel')}</Label>
            <Select
              id="knowledge-create-audience"
              value={createAudience}
              onChange={(e) => setCreateAudience(e.target.value)}
            >
              <option value="shared">{t('knowledge.audienceShared')}</option>
              <option value="author-only">{t('knowledge.audienceAuthorOnly')}</option>
              <option value="character-private">
                {t('knowledge.audienceCharacterPrivate')}
              </option>
            </Select>
          </div>
          <div className="flex items-center gap-3">
            <Button type="submit" size="small" disabled={create.isPending}>
              {create.isPending ? t('knowledge.creating') : t('knowledge.createSubmit')}
            </Button>
            {create.isError && (
              <p role="alert" className="text-copy-13 text-red-700">
                {t('knowledge.createError')}
              </p>
            )}
          </div>
        </form>
      </CardContent>
    </Card>
  );
}
