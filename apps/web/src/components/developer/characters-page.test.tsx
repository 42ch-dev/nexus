/**
 * The list keeps the server's order; create posts `{ display_name, world_id }`
 * to POST /v1/daemon/characters and refreshes the list; the bindings panel
 * opens per character and adds a World binding via
 * POST /v1/daemon/characters/:id/bindings. Archive/restore are not surfaced
 * (product surfaces never archive a Character — see the wire contract).
 *
 * T7 covers one scoped test per artifact kind behind the row's `Artifacts`
 * action: pending review (capture/list/count/delete), the memory review
 * drain, fragments (list + promote), the SOUL narrative (read + regenerate)
 * and ToM beliefs (list + record, gated on a selected binding). T8 adds the
 * knowledge surface: character-scoped list/get/patch/delete plus creation
 * through the admitted-principal route, with the address split pinned in a
 * test and every `expected_revision` taken from the listed row.
 */
import { http, HttpResponse, type RequestHandler } from 'msw';
import { beforeEach, describe, expect, it } from 'vitest';
import { QueryClient } from '@tanstack/react-query';

import { CharactersPage } from '@/components/developer/characters-page';
import { i18n } from '@/lib/i18n/config';
import { BrowserClient } from '@/lib/nexus';
import { queryKeys } from '@/lib/nexus/query-keys';
import { useHandlers } from '@/test/msw-server';
import { renderInApp } from '@/test/test-providers';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent, { type UserEvent } from '@testing-library/user-event';

const PAGINATION = { limit: 20, has_more: false };

interface CharacterItem {
  schema_version: number;
  character_id: string;
  owner_creator_id: string;
  display_name: string;
  status: 'active' | 'archived';
  persona: Record<string, unknown>;
  revision: number;
  created_at: string;
  updated_at: string;
}

function character(overrides: Partial<CharacterItem> = {}): CharacterItem {
  return {
    schema_version: 1,
    character_id: 'chr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    owner_creator_id: 'creator-a',
    display_name: 'Aria',
    status: 'active',
    persona: {},
    revision: 0,
    created_at: '2026-11-01T00:00:00Z',
    updated_at: '2026-11-01T00:00:00Z',
    ...overrides,
  };
}

function stringField(body: unknown, key: string): string | undefined {
  if (body && typeof body === 'object' && key in body) {
    const value = (body as Record<string, unknown>)[key];
    return typeof value === 'string' ? value : undefined;
  }
  return undefined;
}

const asCreateBody = (body: unknown) => ({
  display_name: stringField(body, 'display_name'),
  world_id: stringField(body, 'world_id'),
});

const asBindBody = (body: unknown) => ({
  world_id: stringField(body, 'world_id'),
});

function renderPage(queryClient?: QueryClient) {
  return renderInApp(<CharactersPage />, { client: new BrowserClient(), queryClient });
}

beforeEach(async () => {
  await i18n.changeLanguage('en');
});

describe('CharactersPage', () => {
  it('lists characters in the server order', async () => {
    useHandlers(
      http.get('/v1/daemon/characters', () =>
        HttpResponse.json({
          items: [
            character({ character_id: 'chr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', display_name: 'Second' }),
            character({ character_id: 'chr_cccccccccccccccccccccccccccccccc', display_name: 'First' }),
          ],
          pagination: PAGINATION,
        }),
      ),
    );

    renderPage();

    const rows = await screen.findAllByText(/Second|First/);
    expect(rows.map((r) => r.textContent)).toEqual(['Second', 'First']);
  });

  it('creates a character with display name and owned world, then refreshes the list', async () => {
    let posted: { display_name: string | undefined; world_id: string | undefined } | null = null;
    useHandlers(
      http.get('/v1/daemon/characters', () =>
        HttpResponse.json({
          items: posted?.display_name
            ? [character({ display_name: posted.display_name })]
            : [],
          pagination: PAGINATION,
        }),
      ),
      http.post('/v1/daemon/characters', async ({ request }) => {
        posted = asCreateBody(await request.json());
        return HttpResponse.json({
          character: character({ display_name: posted.display_name ?? '' }),
        });
      }),
    );

    const user = userEvent.setup();
    renderPage();

    await screen.findByText('No characters yet');
    await user.type(screen.getByLabelText('Display name'), 'Nova');
    await user.type(screen.getByLabelText('World'), 'wld_owned1');
    await user.click(screen.getByRole('button', { name: 'Create' }));

    await waitFor(() =>
      expect(posted).toEqual({ display_name: 'Nova', world_id: 'wld_owned1' }),
    );
    await screen.findByText('Nova');
  });

  it('lists and adds World bindings for the selected character', async () => {
    let bound: { world_id: string | undefined } | null = null;
    const characterId = 'chr_dddddddddddddddddddddddddddddddd';
    useHandlers(
      http.get('/v1/daemon/characters', () =>
        HttpResponse.json({
          items: [character({ character_id: characterId, display_name: 'Aria' })],
          pagination: PAGINATION,
        }),
      ),
      http.get(`/v1/daemon/characters/${characterId}/bindings`, () =>
        HttpResponse.json({
          items: bound?.world_id
            ? [
                {
                  schema_version: 1,
                  binding_id: 'awb_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee',
                  character_id: characterId,
                  world_id: bound.world_id,
                  status: 'active',
                  revision: 0,
                  created_at: '2026-11-01T00:00:00Z',
                  updated_at: '2026-11-01T00:00:00Z',
                },
              ]
            : [],
          pagination: PAGINATION,
        }),
      ),
      http.post(`/v1/daemon/characters/${characterId}/bindings`, async ({ request }) => {
        bound = asBindBody(await request.json());
        return HttpResponse.json({
          binding: {
            schema_version: 1,
            binding_id: 'awb_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee',
            character_id: characterId,
            world_id: bound.world_id ?? '',
            status: 'active',
            revision: 0,
            created_at: '2026-11-01T00:00:00Z',
            updated_at: '2026-11-01T00:00:00Z',
          },
        });
      }),
    );

    const user = userEvent.setup();
    renderPage();

    await user.click(await screen.findByRole('button', { name: 'Bindings' }));
    await screen.findByText('This character is not bound to any world.');

    await user.type(screen.getByLabelText('World ID'), 'wld_realm2');
    await user.click(screen.getByRole('button', { name: 'Bind' }));

    await waitFor(() => expect(bound).toEqual({ world_id: 'wld_realm2' }));
    await screen.findByText('wld_realm2');
  });

  describe('artifact surfaces (T7)', () => {
    const characterId = 'chr_dddddddddddddddddddddddddddddddd';
    const binding = {
      schema_version: 1,
      binding_id: 'awb_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee',
      character_id: characterId,
      world_id: 'wld_realm1',
      status: 'active',
      revision: 0,
      created_at: '2026-11-01T00:00:00Z',
      updated_at: '2026-11-01T00:00:00Z',
    };
    const SOUL_BASE = {
      character_id: characterId,
      stale: false,
      current_fragment_count: 0,
      current_distinct_keyword_count: 0,
      min_fragment_count: 10,
      min_distinct_keyword_count: 20,
    };

    function artifactsBaseline() {
      return [
        http.get(`/v1/daemon/characters/${characterId}/bindings`, () =>
          HttpResponse.json({ items: [], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${characterId}/memory/pending-review`, () =>
          HttpResponse.json({ items: [], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${characterId}/memory/pending-review/count`, () =>
          HttpResponse.json({ count: 0 }),
        ),
        http.get(`/v1/daemon/characters/${characterId}/memory/fragments`, () =>
          HttpResponse.json({ fragments: [], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${characterId}/knowledge`, () =>
          HttpResponse.json({ items: [], pagination: PAGINATION }),
        ),
        http.post(`/v1/daemon/characters/${characterId}/soul/reflect`, () =>
          HttpResponse.json({ ...SOUL_BASE, state: 'ungenerated' }),
        ),
      ];
    }

    function useArtifactsPage(handlers: RequestHandler[] = []) {
      useHandlers(
        http.get('/v1/daemon/characters', () =>
          HttpResponse.json({
            items: [character({ character_id: characterId, display_name: 'Aria' })],
            pagination: PAGINATION,
          }),
        ),
        ...handlers,
        ...artifactsBaseline(),
      );
    }

    async function openArtifacts(user: UserEvent, queryClient?: QueryClient) {
      renderPage(queryClient);
      await user.click(await screen.findByRole('button', { name: 'Artifacts' }));
    }

    it('captures, lists, counts and deletes pending review digests', async () => {
      let rows: object[] = [];
      let captured: { pending_id: unknown; session_id: unknown; raw_digest: unknown } | null = null;
      let deleted: string | null = null;
      useArtifactsPage([
        http.get(`/v1/daemon/characters/${characterId}/memory/pending-review`, () =>
          HttpResponse.json({ items: rows, pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${characterId}/memory/pending-review/count`, () =>
          HttpResponse.json({ count: rows.length }),
        ),
        http.post(`/v1/daemon/characters/${characterId}/memory/pending-review`, async ({ request }) => {
          const body = (await request.json()) as Record<string, unknown>;
          captured = {
            pending_id: body.pending_id,
            session_id: body.session_id,
            raw_digest: body.raw_digest,
          };
          rows = [
            {
              pending_id: 'pending-1',
              session_id: body.session_id,
              character_id: characterId,
              task_kind: 'unknown',
              raw_digest: body.raw_digest,
              created_at: '2026-11-10T00:00:00Z',
              source_operation_id: null,
            },
          ];
          return HttpResponse.json({ success: true, pending_id: 'pending-1' });
        }),
        http.delete(
          `/v1/daemon/characters/${characterId}/memory/pending-review/pending-1`,
          () => {
            deleted = 'pending-1';
            rows = [];
            return HttpResponse.json({ success: true, pending_id: 'pending-1' });
          },
        ),
      ]);

      const user = userEvent.setup();
      await openArtifacts(user);

      await screen.findByText('No pending digests.');
      await user.type(screen.getByLabelText('Session ID'), 'ses_1234');
      await user.type(screen.getByLabelText('Raw digest'), 'The party crossed the bridge.');
      await user.click(screen.getByRole('button', { name: 'Capture' }));

      await waitFor(() =>
        expect(captured).toEqual({
          pending_id: expect.any(String),
          session_id: 'ses_1234',
          raw_digest: 'The party crossed the bridge.',
        }),
      );
      await screen.findByText('The party crossed the bridge.');
      await screen.findByText('1 pending');

      await user.click(screen.getByRole('button', { name: 'Delete' }));
      await waitFor(() => expect(deleted).toBe('pending-1'));
      await screen.findByText('No pending digests.');
    });

    it('drains one review batch and reports the classifier counts', async () => {
      let drained = false;
      useArtifactsPage([
        http.post(`/v1/daemon/characters/${characterId}/memory/review`, async ({ request }) => {
          drained = true;
          expect(await request.json()).toEqual({});
          return HttpResponse.json({
            promoted: 2,
            fragmented: 1,
            dropped: 0,
            processed: 3,
            has_more: true,
          });
        }),
      ]);

      const user = userEvent.setup();
      await openArtifacts(user);

      await user.click(await screen.findByRole('button', { name: 'Run review' }));
      await waitFor(() => expect(drained).toBe(true));
      await screen.findByText('Promoted 2 · fragmented 1 · dropped 0 · processed 3');
      await screen.findByText('More remains — run review again.');
    });

    it('lists fragments and promotes one with its observed revision', async () => {
      let fragments: object[] = [
        {
          fragment_id: 'frg_11111111111111111111111111111111',
          session_id: 'ses_1234',
          character_id: characterId,
          binding_id: binding.binding_id,
          summary: 'The bridge toll doubled.',
          keywords: ['bridge', 'toll'],
          created_at: '2026-11-10T00:00:00Z',
          revision: 3,
        },
      ];
      let promoted: { fragment_id: string; expected_revision: unknown } | null = null;
      useArtifactsPage([
        http.get(`/v1/daemon/characters/${characterId}/memory/fragments`, () =>
          HttpResponse.json({ fragments, pagination: PAGINATION }),
        ),
        http.post(
          `/v1/daemon/characters/${characterId}/memory/fragments/frg_11111111111111111111111111111111:promote`,
          async ({ request }) => {
            promoted = {
              fragment_id: 'frg_11111111111111111111111111111111',
              expected_revision: (await request.json() as Record<string, unknown>).expected_revision,
            };
            fragments = [];
            return HttpResponse.json({
              fragment: { fragment_id: 'frg_11111111111111111111111111111111', summary: 'The bridge toll doubled.' },
            });
          },
        ),
      ]);

      const user = userEvent.setup();
      await openArtifacts(user);

      await screen.findByText('The bridge toll doubled.');
      await user.click(screen.getByRole('button', { name: 'Promote' }));

      await waitFor(() =>
        expect(promoted).toEqual({
          fragment_id: 'frg_11111111111111111111111111111111',
          expected_revision: 3,
        }),
      );
      await screen.findByText('No fragments yet.');
    });

    it('reads the SOUL narrative and regenerates it on demand', async () => {
      const seen: boolean[] = [];
      let regenerated = false;
      useArtifactsPage([
        http.post(`/v1/daemon/characters/${characterId}/soul/reflect`, async ({ request }) => {
          const body = (await request.json()) as Record<string, unknown>;
          seen.push(body.force_regenerate === true);
          if (body.force_regenerate) regenerated = true;
          return HttpResponse.json({
            ...SOUL_BASE,
            state: 'current',
            narrative: regenerated ? 'A new reflection.' : 'Aria keeps to the road.',
            current_fragment_count: 12,
            current_distinct_keyword_count: 25,
          });
        }),
      ]);

      const user = userEvent.setup();
      await openArtifacts(user);

      await screen.findByText('Aria keeps to the road.');
      expect(seen).toEqual([false]);

      await user.click(screen.getByRole('button', { name: 'Regenerate' }));
      await screen.findByText('A new reflection.');
      await waitFor(() => expect(seen).toEqual([false, true, false]));
    });

    it('never lists ToM beliefs without a binding selected', async () => {
      let tomCalls = 0;
      useArtifactsPage([
        http.get(`/v1/daemon/characters/${characterId}/tom`, () => {
          tomCalls += 1;
          return HttpResponse.json({ items: [], pagination: PAGINATION });
        }),
      ]);

      const user = userEvent.setup();
      await openArtifacts(user);

      await screen.findByText('Bind the character to a world before reading beliefs.');
      expect(tomCalls).toBe(0);
    });

    it('lists ToM beliefs for the selected binding and records a new belief', async () => {
      let tomCalls = 0;
      let listedWith: { binding_id: string | null; world_id: string | null } | null = null;
      let recorded: Record<string, unknown> | null = null;
      useArtifactsPage([
        http.get(`/v1/daemon/characters/${characterId}/bindings`, () =>
          HttpResponse.json({ items: [binding], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${characterId}/tom`, ({ request }) => {
          tomCalls += 1;
          const url = new URL(request.url);
          listedWith = {
            binding_id: url.searchParams.get('binding_id'),
            world_id: url.searchParams.get('world_id'),
          };
          return HttpResponse.json({
            items: [
              {
                carrier_entry_id: 'kne_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                row_ordinal: 0,
                holder: characterId,
                proposition: 'The bridge is unsafe.',
                order: 1,
                truth: 'True',
              },
            ],
            pagination: PAGINATION,
          });
        }),
        http.post(`/v1/daemon/characters/${characterId}/tom`, async ({ request }) => {
          recorded = (await request.json()) as Record<string, unknown>;
          return HttpResponse.json({
            carrier_entry_id: 'kne_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
            revision: 1,
            mind_state_id: 'mind_cccccccccccccccccccccccccccccccc',
          });
        }),
      ]);

      const user = userEvent.setup();
      await openArtifacts(user);

      await screen.findByLabelText('Binding');
      expect(tomCalls).toBe(0);

      await user.selectOptions(screen.getByLabelText('Binding'), binding.binding_id);
      await screen.findByText('The bridge is unsafe.');
      expect(tomCalls).toBe(1);
      expect(listedWith).toEqual({ binding_id: binding.binding_id, world_id: 'wld_realm1' });

      await user.type(screen.getByLabelText('Carrier entry ID'), 'kne_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb');
      await user.type(screen.getByLabelText('Carrier revision'), '0');
      await user.type(screen.getByLabelText('Holder (character ID)'), characterId);
      await user.type(screen.getByLabelText('Proposition'), 'The toll keeper lies.');
      await user.type(screen.getByLabelText('Order (1 = self, 2 = other)'), '1');
      await user.click(screen.getByRole('button', { name: 'Record' }));

      await waitFor(() =>
        expect(recorded).toEqual({
          world_id: 'wld_realm1',
          binding_id: binding.binding_id,
          carrier_entry_id: 'kne_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
          expected_revision: 0,
          holder: characterId,
          proposition: 'The toll keeper lies.',
          order: 1,
        }),
      );
    });

    describe('knowledge surface (T8)', () => {
      const entryId = 'kne_11111111111111111111111111111111';
      const entry = {
        entry_id: entryId,
        owner: { kind: 'character', id: characterId },
        holder_entry_id: 'hld_11111111111111111111111111111111',
        disclosure: 'owner-private',
        block_type: 'character',
        canonical_name: 'Mira',
        status: 'confirmed',
        revision: 3,
        created_at: '2026-11-10T00:00:00Z',
      };
      const knowledgeList = (items: object[]) =>
        http.get(`/v1/daemon/characters/${characterId}/knowledge`, () =>
          HttpResponse.json({ items, pagination: PAGINATION }),
        );

      // Production defaults (`apps/web/src/main.tsx`): a reopened detail is
      // fresh within `staleTime`, so the cache decides what the form shows.
      const productionQueryClient = () =>
        new QueryClient({
          defaultOptions: {
            queries: { retry: 1, refetchOnWindowFocus: false, staleTime: 15_000 },
            mutations: { retry: false },
          },
        });

      it('lists knowledge entries for the character', async () => {
        useArtifactsPage([knowledgeList([entry])]);

        const user = userEvent.setup();
        await openArtifacts(user);

        await screen.findByText('Mira');
        await screen.findByText('character · rev 3 · owner-private');
      });

      it('reads one entry and patches name/summary/audience under the list revision', async () => {
        let detailCalls = 0;
        let patched: Record<string, unknown> | null = null;
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(`/v1/daemon/characters/${characterId}/knowledge/${entryId}`, () => {
            detailCalls += 1;
            return HttpResponse.json({ item: entry, summary: 'the harbor pilot' });
          }),
          http.patch(`/v1/daemon/characters/${characterId}/knowledge/${entryId}`, async ({ request }) => {
            patched = (await request.json()) as Record<string, unknown>;
            return HttpResponse.json({
              item: { ...entry, revision: 4 },
              summary: 'the harbor pilot',
            });
          }),
        ]);

        const user = userEvent.setup();
        await openArtifacts(user);

        await screen.findByText('Mira');
        expect(detailCalls).toBe(0);
        await user.click(screen.getByRole('button', { name: 'Edit' }));

        const form = await screen.findByRole('form', { name: 'Edit entry' });
        await waitFor(() => expect(detailCalls).toBe(1));
        const nameInput = within(form).getByLabelText('Canonical name');
        expect(nameInput).toHaveValue('Mira');
        expect(within(form).getByLabelText('Summary')).toHaveValue('the harbor pilot');

        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vell');
        await user.selectOptions(within(form).getByLabelText('Audience'), 'shared');
        await user.click(within(form).getByRole('button', { name: 'Save' }));

        await waitFor(() =>
          expect(patched).toEqual({
            expected_revision: 3,
            canonical_name: 'Mira Vell',
            summary: 'the harbor pilot',
            audience: { kind: 'shared' },
          }),
        );
      });

      it('reopens on the saved revision seeded into the cache and saves again under it', async () => {
        let detailCalls = 0;
        let stored: Record<string, unknown> = { ...entry };
        const saves: Record<string, unknown>[] = [];
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, () => {
            detailCalls += 1;
            return HttpResponse.json({ item: stored, summary: 'the harbor pilot' });
          }),
          http.patch(detailUrl, async ({ request }) => {
            const body = (await request.json()) as Record<string, unknown>;
            saves.push(body);
            stored = {
              ...stored,
              revision: (stored.revision as number) + 1,
              canonical_name: String(body.canonical_name),
            };
            return HttpResponse.json({ item: stored, summary: 'the harbor pilot' });
          }),
        ]);

        const user = userEvent.setup();
        await openArtifacts(user, productionQueryClient());

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        let form = await screen.findByRole('form', { name: 'Edit entry' });
        const nameInput = await within(form).findByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vell');
        await user.click(within(form).getByRole('button', { name: 'Save' }));

        await waitFor(() =>
          expect(screen.queryByRole('form', { name: 'Edit entry' })).toBeNull(),
        );
        expect(saves[0]).toEqual({
          expected_revision: 3,
          canonical_name: 'Mira Vell',
          summary: 'the harbor pilot',
        });

        await user.click(screen.getByRole('button', { name: 'Edit' }));
        form = screen.getByRole('form', { name: 'Edit entry' });
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira Vell');
        expect(detailCalls).toBe(1);

        const secondName = within(form).getByLabelText('Canonical name');
        await user.clear(secondName);
        await user.type(secondName, 'Mira Vale');
        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(saves).toHaveLength(2));
        expect(saves[1]).toMatchObject({ expected_revision: 4, canonical_name: 'Mira Vale' });
      });

      it('keeps typed text and flags a stale edit when the detail revision advances', async () => {
        let stored: Record<string, unknown> = { ...entry };
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, () =>
            HttpResponse.json({ item: stored, summary: 'the harbor pilot' }),
          ),
        ]);

        const queryClient = productionQueryClient();
        const user = userEvent.setup();
        await openArtifacts(user, queryClient);

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const form = await screen.findByRole('form', { name: 'Edit entry' });
        const nameInput = await within(form).findByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vell');

        stored = { ...stored, revision: 4, canonical_name: 'Mira Renamed' };
        await queryClient.refetchQueries({ queryKey: queryKeys.characters.knowledge.details() });

        await screen.findByText(/changed elsewhere while you were editing/);
        expect(screen.queryByText(/changed before your save was applied/)).toBeNull();
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira Vell');
        // A frozen expected_revision must not be resubmitted, and the settle
        // must have happened first: the label is 'Save', not 'Saving…'.
        await waitFor(() =>
          expect(within(form).getByRole('button', { name: 'Save' })).toBeDisabled(),
        );
      });

      it('shows the stale-save refusal and reloads the server row on reopen', async () => {
        let stored: Record<string, unknown> = { ...entry };
        let refuseOnce = true;
        const saves: Record<string, unknown>[] = [];
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, () =>
            HttpResponse.json({ item: stored, summary: 'the harbor pilot' }),
          ),
          http.patch(detailUrl, async ({ request }) => {
            const body = (await request.json()) as Record<string, unknown>;
            saves.push(body);
            if (refuseOnce) {
              refuseOnce = false;
              return HttpResponse.json(
                {
                  success: false,
                  error: {
                    code: 'owner_busy',
                    message: 'revision mismatch',
                    details: { conflict_code: 'knowledge_revision_conflict' },
                  },
                },
                { status: 409 },
              );
            }
            stored = {
              ...stored,
              revision: (stored.revision as number) + 1,
              canonical_name: String(body.canonical_name),
            };
            return HttpResponse.json({ item: stored, summary: 'the harbor pilot' });
          }),
        ]);

        const queryClient = productionQueryClient();
        const user = userEvent.setup();
        await openArtifacts(user, queryClient);

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira');

        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await screen.findByText(/changed before your save was applied/);
        expect(screen.queryByText(/changed elsewhere while you were editing/)).toBeNull();
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira');
        await waitFor(() =>
          expect(within(form).getByRole('button', { name: 'Save' })).toBeDisabled(),
        );

        // Remount the section: the refusal must not follow the new session, and
        // the refused revision must stay blocked while the row is still at it.
        await user.click(screen.getByRole('button', { name: 'Artifacts' }));
        await waitFor(() => expect(screen.queryByRole('form', { name: 'Edit entry' })).toBeNull());
        await user.click(screen.getByRole('button', { name: 'Artifacts' }));
        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));

        const reopened = await screen.findByRole('form', { name: 'Edit entry' });
        await within(reopened).findByDisplayValue('Mira');
        expect(screen.queryByText(/changed before your save was applied/)).toBeNull();
        // The blocked copy explains the refusal; it does not claim a background edit.
        await within(reopened).findByText(/revision was refused by the server/);
        expect(screen.queryByText(/changed elsewhere while you were editing/)).toBeNull();
        // A workspace-wide invalidation must not synthesize an empty lifecycle.
        await act(async () => {
          await queryClient.invalidateQueries();
        });
        await waitFor(() =>
          expect(within(reopened).getByRole('button', { name: 'Save' })).toBeDisabled(),
        );

        // A genuinely newer row unblocks a fresh draft of the same entry.
        stored = { ...stored, revision: 4, canonical_name: 'Mira Renamed' };
        await queryClient.refetchQueries({ queryKey: queryKeys.characters.knowledge.details() });
        await user.click(within(reopened).getByRole('button', { name: 'Cancel' }));
        await user.click(screen.getByRole('button', { name: 'Edit' }));

        const fresh = await screen.findByRole('form', { name: 'Edit entry' });
        await within(fresh).findByDisplayValue('Mira Renamed');
        const nameInput = within(fresh).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vale');
        await user.click(within(fresh).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(saves).toHaveLength(2));
        expect(saves[1]).toMatchObject({ expected_revision: 4, canonical_name: 'Mira Vale' });
      });

      it('keeps the draft and cache when the 409 is character_busy role contention', async () => {
        let detailCalls = 0;
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, () => {
            detailCalls += 1;
            return HttpResponse.json({ item: entry, summary: 'the harbor pilot' });
          }),
          http.patch(detailUrl, () =>
            HttpResponse.json(
              {
                success: false,
                error: {
                  code: 'owner_busy',
                  message: 'character is held by another writer',
                  details: { conflict_code: 'character_busy' },
                },
              },
              { status: 409 },
            ),
          ),
        ]);

        const user = userEvent.setup();
        await openArtifacts(user, productionQueryClient());

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira');
        await user.click(within(form).getByRole('button', { name: 'Save' }));

        await screen.findByText('Could not update the entry.');
        expect(screen.queryByText(/changed before your save was applied/)).toBeNull();

        await user.click(within(form).getByRole('button', { name: 'Cancel' }));
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const reopened = screen.getByRole('form', { name: 'Edit entry' });
        expect(within(reopened).getByLabelText('Canonical name')).toHaveValue('Mira');
        expect(detailCalls).toBe(1);
      });

      it('keeps the next entry draft when a previous save settles after the switch', async () => {
        const entryBId = 'kne_22222222222222222222222222222222';
        const entryB = {
          ...entry,
          entry_id: entryBId,
          canonical_name: 'Neri',
          holder_entry_id: 'hld_22222222222222222222222222222222',
          revision: 2,
        };
        let releaseSaveA: (() => void) | null = null;
        const detailUrlA = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        const detailUrlB = `/v1/daemon/characters/${characterId}/knowledge/${entryBId}`;
        useArtifactsPage([
          knowledgeList([entry, entryB]),
          http.get(detailUrlA, () =>
            HttpResponse.json({ item: entry, summary: 'the harbor pilot' }),
          ),
          http.get(detailUrlB, () =>
            HttpResponse.json({ item: entryB, summary: 'the ferry hand' }),
          ),
          http.patch(detailUrlA, async ({ request }) => {
            const body = (await request.json()) as Record<string, unknown>;
            await new Promise<void>((resolve) => {
              releaseSaveA = resolve;
            });
            return HttpResponse.json({
              item: { ...entry, revision: 4, canonical_name: String(body.canonical_name) },
              summary: 'the harbor pilot',
            });
          }),
        ]);

        const queryClient = productionQueryClient();
        const user = userEvent.setup();
        await openArtifacts(user, queryClient);

        const rowA = (await screen.findByText('Mira')).closest('li') as HTMLElement | null;
        const rowB = screen.getByText('Neri').closest('li') as HTMLElement | null;
        if (!rowA || !rowB) throw new Error('knowledge rows missing');

        await user.click(within(rowA).getByRole('button', { name: 'Edit' }));
        const formA = await screen.findByRole('form', { name: 'Edit entry' });
        await within(formA).findByDisplayValue('Mira');
        await user.click(within(formA).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releaseSaveA).not.toBeNull());

        // Same turn: open B and release A's response with no await between.
        await act(async () => {
          fireEvent.click(within(rowB).getByRole('button', { name: 'Edit' }));
          releaseSaveA!();
          await Promise.resolve();
        });

        const form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Neri');
        const nameInput = within(form).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Neri Voss');
        // A's in-flight save is keyed by A; B's own Save stays available.
        expect(within(form).getByRole('button', { name: 'Save' })).toBeEnabled();

        await waitFor(() =>
          expect(
            queryClient.getQueryData<{ item: { revision: number } }>(
              queryKeys.characters.knowledge.detail(characterId, entryId),
            )?.item.revision,
          ).toBe(4),
        );
        expect(screen.getByRole('form', { name: 'Edit entry' })).toBe(form);
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Neri Voss');
        expect(screen.queryByText(/changed before your save was applied/)).toBeNull();
      });

      it('keeps the saved revision when an earlier detail read resolves after the save', async () => {
        let detailCalls = 0;
        let releaseLateRead: (() => void) | null = null;
        let stored: Record<string, unknown> = { ...entry };
        const saves: Record<string, unknown>[] = [];
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, async () => {
            detailCalls += 1;
            const body = { item: stored, summary: 'the harbor pilot' };
            if (detailCalls === 2) {
              await new Promise<void>((resolve) => {
                releaseLateRead = resolve;
              });
            }
            return HttpResponse.json(body);
          }),
          http.patch(detailUrl, async ({ request }) => {
            const body = (await request.json()) as Record<string, unknown>;
            saves.push(body);
            stored = {
              ...stored,
              revision: (stored.revision as number) + 1,
              canonical_name: String(body.canonical_name),
            };
            return HttpResponse.json({ item: stored, summary: 'the harbor pilot' });
          }),
        ]);

        const detailKey = queryKeys.characters.knowledge.detail(characterId, entryId);
        const queryClient = productionQueryClient();
        const user = userEvent.setup();
        await openArtifacts(user, queryClient);

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const form = await screen.findByRole('form', { name: 'Edit entry' });
        const nameInput = await within(form).findByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vell');

        void queryClient.refetchQueries({ queryKey: queryKeys.characters.knowledge.details() });
        await waitFor(() => expect(releaseLateRead).not.toBeNull());
        await user.click(within(form).getByRole('button', { name: 'Save' }));

        // Released only after the save settled (the editor closes with the seed).
        await waitFor(() =>
          expect(screen.queryByRole('form', { name: 'Edit entry' })).toBeNull(),
        );
        releaseLateRead!();
        await waitFor(() => expect(queryClient.isFetching({ queryKey: detailKey })).toBe(0));

        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const reopened = screen.getByRole('form', { name: 'Edit entry' });
        expect(within(reopened).getByLabelText('Canonical name')).toHaveValue('Mira Vell');
        expect(detailCalls).toBe(2);

        const secondName = within(reopened).getByLabelText('Canonical name');
        await user.clear(secondName);
        await user.type(secondName, 'Mira Vale');
        await user.click(within(reopened).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(saves).toHaveLength(2));
        expect(saves[1]).toMatchObject({ expected_revision: 4, canonical_name: 'Mira Vale' });
      });

      it('keeps a reopened draft of the same entry when the old save lands', async () => {
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        const releases: Array<() => void> = [];
        let stored: Record<string, unknown> = { ...entry };
        const saves: Record<string, unknown>[] = [];
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, () =>
            HttpResponse.json({ item: stored, summary: 'the harbor pilot' }),
          ),
          http.patch(detailUrl, async ({ request }) => {
            const body = (await request.json()) as Record<string, unknown>;
            saves.push(body);
            const attempt = saves.length;
            await new Promise<void>((resolve) => {
              releases.push(resolve);
            });
            if (attempt === 2) {
              return HttpResponse.json(
                { success: false, error: { code: 'internal', message: 'write failed' } },
                { status: 500 },
              );
            }
            stored = {
              ...stored,
              revision: (stored.revision as number) + 1,
              canonical_name: String(body.canonical_name),
            };
            return HttpResponse.json({ item: stored, summary: 'the harbor pilot' });
          }),
        ]);

        const queryClient = productionQueryClient();
        const user = userEvent.setup();
        await openArtifacts(user, queryClient);

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const firstForm = await screen.findByRole('form', { name: 'Edit entry' });
        const firstName = await within(firstForm).findByLabelText('Canonical name');
        await user.clear(firstName);
        await user.type(firstName, 'Mira Vell');
        await user.click(within(firstForm).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releases).toHaveLength(1));

        // Same section: cancel and reopen the entry while that save is on the wire.
        await user.click(within(firstForm).getByRole('button', { name: 'Cancel' }));
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const form = screen.getByRole('form', { name: 'Edit entry' });
        const nameInput = within(form).getByLabelText('Canonical name');
        expect(nameInput).toHaveValue('Mira');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vale');
        // This save is genuinely on the wire: the explicit in-flight label.
        expect(within(form).getByRole('button', { name: 'Saving…' })).toBeDisabled();

        releases[0]();

        // The old session's success must not close or overwrite this draft.
        await screen.findByText(/changed elsewhere while you were editing/);
        expect(screen.getByRole('form', { name: 'Edit entry' })).toBe(form);
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira Vale');
        await waitFor(() =>
          expect(within(form).getByRole('button', { name: 'Save' })).toBeDisabled(),
        );
        expect(saves).toHaveLength(1);

        // A section remount must not forget an in-flight save, and a workspace
        // invalidation must not synthesize an empty lifecycle.
        await user.click(within(form).getByRole('button', { name: 'Cancel' }));
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const freshForm = screen.getByRole('form', { name: 'Edit entry' });
        await within(freshForm).findByDisplayValue('Mira Vell');
        const freshName = within(freshForm).getByLabelText('Canonical name');
        await user.clear(freshName);
        await user.type(freshName, 'Mira Vale II');
        await user.click(within(freshForm).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releases).toHaveLength(2));

        await user.click(screen.getByRole('button', { name: 'Artifacts' }));
        await waitFor(() => expect(screen.queryByRole('form', { name: 'Edit entry' })).toBeNull());
        await user.click(screen.getByRole('button', { name: 'Artifacts' }));
        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const remounted = await screen.findByRole('form', { name: 'Edit entry' });
        await within(remounted).findByDisplayValue('Mira Vell');
        await act(async () => {
          await queryClient.invalidateQueries();
        });
        // Still on the wire after the remount: the explicit in-flight label.
        expect(within(remounted).getByRole('button', { name: 'Saving…' })).toBeDisabled();

        releases[1]();

        // The unmounted instance's failure settlement must reach this panel:
        // the in-flight count clears and Save comes back (no stale row, no refusal).
        await waitFor(() => expect(saves).toHaveLength(2));
        await waitFor(() =>
          expect(within(remounted).getByRole('button', { name: 'Save' })).toBeEnabled(),
        );
        expect(within(remounted).getByLabelText('Canonical name')).toHaveValue('Mira Vell');
        expect(screen.queryByText(/changed elsewhere while you were editing/)).toBeNull();
        expect(screen.queryByText(/changed before your save was applied/)).toBeNull();
      });

      it('keeps a save settlement when a workspace invalidation races it', async () => {
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        const releases: Array<() => void> = [];
        const saves: Record<string, unknown>[] = [];
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, () =>
            HttpResponse.json({ item: entry, summary: 'the harbor pilot' }),
          ),
          http.patch(detailUrl, async ({ request }) => {
            const body = (await request.json()) as Record<string, unknown>;
            saves.push(body);
            await new Promise<void>((resolve) => {
              releases.push(resolve);
            });
            return HttpResponse.json(
              { success: false, error: { code: 'internal', message: 'write failed' } },
              { status: 500 },
            );
          }),
        ]);

        const queryClient = productionQueryClient();
        const user = userEvent.setup();
        await openArtifacts(user, queryClient);

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira');

        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releases).toHaveLength(1));

        // The invalidation is started while inFlight is 1, then the request is
        // released; awaiting the invalidation does not await that PATCH.
        const saveKey = queryKeys.characters.knowledge.saveState(characterId, entryId);
        const invalidation = queryClient.invalidateQueries();
        // The lifecycle has no queryFn: an invalidation never starts a fetch that
        // could commit a stale inFlight snapshot over the settlement.
        expect(queryClient.isFetching({ queryKey: saveKey })).toBe(0);
        releases[0]();
        await invalidation;
        // Wait for the settlement itself (bounded), not for a fixed microtask.
        await waitFor(() =>
          expect(within(form).getByRole('button', { name: 'Save' })).toBeEnabled(),
        );
        expect(saves).toHaveLength(1);

        // A new in-flight save survives an invalidation in the other order.
        const nameInput = within(form).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vale');
        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releases).toHaveLength(2));

        await act(async () => {
          await queryClient.invalidateQueries();
        });
        expect(within(form).getByRole('button', { name: 'Saving…' })).toBeDisabled();

        releases[1]();
        await waitFor(() =>
          expect(within(form).getByRole('button', { name: 'Save' })).toBeEnabled(),
        );
      });

      it('keeps a fresh session when an old save settles after a remount', async () => {
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        const releases: Array<() => void> = [];
        let stored: Record<string, unknown> = { ...entry };
        const saves: Record<string, unknown>[] = [];
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, () =>
            HttpResponse.json({ item: stored, summary: 'the harbor pilot' }),
          ),
          http.patch(detailUrl, async ({ request }) => {
            const body = (await request.json()) as Record<string, unknown>;
            saves.push(body);
            await new Promise<void>((resolve) => {
              releases.push(resolve);
            });
            stored = {
              ...stored,
              revision: (stored.revision as number) + 1,
              canonical_name: String(body.canonical_name),
            };
            return HttpResponse.json({ item: stored, summary: 'the harbor pilot' });
          }),
        ]);

        const user = userEvent.setup();
        await openArtifacts(user, productionQueryClient());

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const firstForm = await screen.findByRole('form', { name: 'Edit entry' });
        const firstName = await within(firstForm).findByLabelText('Canonical name');
        await user.clear(firstName);
        await user.type(firstName, 'Mira Vell');
        await user.click(within(firstForm).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releases).toHaveLength(1));

        // Unmount the whole section and open a new session of the same entry: its
        // id must not collide with the pending save's session id.
        await user.click(screen.getByRole('button', { name: 'Artifacts' }));
        await waitFor(() => expect(screen.queryByRole('form', { name: 'Edit entry' })).toBeNull());
        await user.click(screen.getByRole('button', { name: 'Artifacts' }));
        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));

        const form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira');
        const nameInput = within(form).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vale');

        releases[0]();

        // The old success seeds the row but must not close this new session.
        await within(form).findByText(/changed elsewhere while you were editing/);
        expect(screen.getByRole('form', { name: 'Edit entry' })).toBe(form);
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira Vale');
        expect(saves).toHaveLength(1);
      });

      it('keeps a newer draft clean when an older session is refused', async () => {
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        const releases: Array<() => void> = [];
        let stored: Record<string, unknown> = { ...entry };
        const saves: Record<string, unknown>[] = [];
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, () =>
            HttpResponse.json({ item: stored, summary: 'the harbor pilot' }),
          ),
          http.patch(detailUrl, async ({ request }) => {
            const body = (await request.json()) as Record<string, unknown>;
            saves.push(body);
            await new Promise<void>((resolve) => {
              releases.push(resolve);
            });
            return HttpResponse.json(
              {
                success: false,
                error: {
                  code: 'owner_busy',
                  message: 'revision mismatch',
                  details: { conflict_code: 'knowledge_revision_conflict' },
                },
              },
              { status: 409 },
            );
          }),
        ]);

        const queryClient = productionQueryClient();
        const user = userEvent.setup();
        await openArtifacts(user, queryClient);

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        let form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira');
        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releases).toHaveLength(1));

        // The server row moves on while that save is still gated; reopening the
        // entry loads the newer revision as a fresh session.
        await user.click(within(form).getByRole('button', { name: 'Cancel' }));
        stored = { ...stored, revision: 4, canonical_name: 'Mira Renamed' };
        // Drop the cached row so the reopen loads the newer server revision.
        queryClient.removeQueries({
          queryKey: queryKeys.characters.knowledge.detail(characterId, entryId),
        });
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira Renamed');
        const nameInput = within(form).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vale');

        releases[0]();

        // The old refusal belongs to the old session: no alert, no blocked copy,
        // and the rejected revision (3) is below this draft's seed (4).
        await waitFor(() =>
          expect(within(form).getByRole('button', { name: 'Save' })).toBeEnabled(),
        );
        expect(screen.queryByText(/changed before your save was applied/)).toBeNull();
        expect(screen.queryByText(/revision was refused by the server/)).toBeNull();
        expect(screen.queryByText(/changed elsewhere while you were editing/)).toBeNull();
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira Vale');
        expect(saves).toHaveLength(1);
      });

      it('keeps the current session error when an older session fails late', async () => {
        const entryBId = 'kne_33333333333333333333333333333333';
        const entryB = {
          ...entry,
          entry_id: entryBId,
          canonical_name: 'Neri',
          holder_entry_id: 'hld_33333333333333333333333333333333',
          revision: 2,
        };
        const detailUrlA = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        const detailUrlB = `/v1/daemon/characters/${characterId}/knowledge/${entryBId}`;
        const releasesA: Array<() => void> = [];
        const releasesB: Array<() => void> = [];
        useArtifactsPage([
          knowledgeList([entry, entryB]),
          http.get(detailUrlA, () =>
            HttpResponse.json({ item: entry, summary: 'the harbor pilot' }),
          ),
          http.get(detailUrlB, () =>
            HttpResponse.json({ item: entryB, summary: 'the ferry hand' }),
          ),
          http.patch(detailUrlA, async ({ request }) => {
            await request.json();
            await new Promise<void>((resolve) => {
              releasesA.push(resolve);
            });
            return HttpResponse.json(
              {
                success: false,
                error: {
                  code: 'owner_busy',
                  message: 'revision mismatch',
                  details: { conflict_code: 'knowledge_revision_conflict' },
                },
              },
              { status: 409 },
            );
          }),
          http.patch(detailUrlB, async ({ request }) => {
            await request.json();
            await new Promise<void>((resolve) => {
              releasesB.push(resolve);
            });
            return HttpResponse.json(
              { success: false, error: { code: 'internal', message: 'write failed' } },
              { status: 500 },
            );
          }),
        ]);

        const queryClient = productionQueryClient();
        const user = userEvent.setup();
        await openArtifacts(user, queryClient);

        const rowA = (await screen.findByText('Mira')).closest('li') as HTMLElement | null;
        const rowB = screen.getByText('Neri').closest('li') as HTMLElement | null;
        if (!rowA || !rowB) throw new Error('knowledge rows missing');

        await user.click(within(rowA).getByRole('button', { name: 'Edit' }));
        const formA = await screen.findByRole('form', { name: 'Edit entry' });
        await within(formA).findByDisplayValue('Mira');
        await user.click(within(formA).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releasesA).toHaveLength(1));

        // The editor moves to B while A's save is still on the wire.
        await user.click(within(rowB).getByRole('button', { name: 'Edit' }));
        const formB = await screen.findByRole('form', { name: 'Edit entry' });
        await within(formB).findByDisplayValue('Neri');
        await user.click(within(formB).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releasesB).toHaveLength(1));

        releasesB[0]();
        await within(formB).findByText('Could not update the entry.');

        // The older session's refusal must not erase B's own error. Wait for A's
        // settlement itself (mutation idle + its detail row evicted) before
        // reading B, so a slow callback cannot make this pass by accident.
        const detailKeyA = queryKeys.characters.knowledge.detail(characterId, entryId);
        releasesA[0]();
        await waitFor(() => expect(queryClient.getQueryData(detailKeyA)).toBeUndefined());
        await waitFor(() =>
          expect(
            queryClient.getMutationCache().getAll().some((m) => m.state.status === 'pending'),
          ).toBe(false),
        );
        await within(formB).findByText('Could not update the entry.');
        expect(screen.queryByText(/changed before your save was applied/)).toBeNull();
        expect(within(formB).getByLabelText('Canonical name')).toHaveValue('Neri');

        // Switching back to A opens a new session: the old alert is not replayed.
        await user.click(within(rowA).getByRole('button', { name: 'Edit' }));
        const formA2 = await screen.findByRole('form', { name: 'Edit entry' });
        await within(formA2).findByDisplayValue('Mira');
        expect(screen.queryByText(/changed before your save was applied/)).toBeNull();
      });

      it('deletes an entry with the list revision as a query member', async () => {
        let deletedUrl = '';
        useArtifactsPage([
          knowledgeList([entry]),
          http.delete(`/v1/daemon/characters/${characterId}/knowledge/${entryId}`, ({ request }) => {
            deletedUrl = request.url;
            return new HttpResponse(null, { status: 204 });
          }),
        ]);

        const user = userEvent.setup();
        await openArtifacts(user);

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Delete' }));

        await waitFor(() => expect(deletedUrl).not.toBe(''));
        const url = new URL(deletedUrl);
        expect(url.pathname).toBe(`/v1/daemon/characters/${characterId}/knowledge/${entryId}`);
        expect(url.searchParams.get('expected_revision')).toBe('3');
      });

      it('creates an entry through the admitted-principal route, not the character path', async () => {
        let createdUrl = '';
        let createdBody: Record<string, unknown> | null = null;
        let characterPathPosts = 0;
        useArtifactsPage([
          http.post(`/v1/daemon/characters/${characterId}/knowledge`, () => {
            characterPathPosts += 1;
            return HttpResponse.json({ item: entry }, { status: 201 });
          }),
          http.post('/v1/daemon/actor-knowledge/entries', async ({ request }) => {
            createdUrl = request.url;
            createdBody = (await request.json()) as Record<string, unknown>;
            return HttpResponse.json({ item: entry }, { status: 201 });
          }),
        ]);

        const user = userEvent.setup();
        await openArtifacts(user);

        const form = await screen.findByRole('form', { name: 'Create entry' });
        await user.type(within(form).getByLabelText('Canonical name'), 'Mira');
        await user.type(within(form).getByLabelText('Summary'), 'the harbor pilot');
        await user.click(within(form).getByRole('button', { name: 'Create' }));

        await waitFor(() => expect(createdBody).not.toBeNull());
        expect(new URL(createdUrl).pathname).toBe('/v1/daemon/actor-knowledge/entries');
        expect(createdBody).toEqual({
          owner_kind: 'character',
          character_id: characterId,
          block_type: 'character',
          canonical_name: 'Mira',
          summary: 'the harbor pilot',
          audience: { kind: 'shared' },
        });
        expect(characterPathPosts).toBe(0);
      });
    });
  });

  describe('cross-character isolation (F-001/F-002 regression guard)', () => {
    const charA = 'chr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
    const charB = 'chr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';
    const entryA = {
      entry_id: 'kne_11111111111111111111111111111111',
      owner: { kind: 'character', id: charA },
      holder_entry_id: 'hld_11111111111111111111111111111111',
      disclosure: 'owner-private',
      block_type: 'character',
      canonical_name: 'Mira',
      status: 'confirmed',
      revision: 3,
      created_at: '2026-11-10T00:00:00Z',
    };
    const SOUL = (character_id: string) => ({
      character_id,
      stale: false,
      state: 'ungenerated',
      current_fragment_count: 0,
      current_distinct_keyword_count: 0,
      min_fragment_count: 10,
      min_distinct_keyword_count: 20,
    });

    it('drops per-character panel state and never reads the cross pair', async () => {
      const bDetailReads: string[] = [];
      useHandlers(
        http.get('/v1/daemon/characters', () =>
          HttpResponse.json({
            items: [
              character({ character_id: charA, display_name: 'Aria' }),
              character({ character_id: charB, display_name: 'Bex' }),
            ],
            pagination: PAGINATION,
          }),
        ),
        http.get(`/v1/daemon/characters/${charA}/bindings`, () =>
          HttpResponse.json({ items: [], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${charB}/bindings`, () =>
          HttpResponse.json({ items: [], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${charA}/memory/pending-review`, () =>
          HttpResponse.json({ items: [], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${charA}/memory/pending-review/count`, () =>
          HttpResponse.json({ count: 0 }),
        ),
        http.get(`/v1/daemon/characters/${charB}/memory/pending-review`, () =>
          HttpResponse.json({ items: [], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${charB}/memory/pending-review/count`, () =>
          HttpResponse.json({ count: 0 }),
        ),
        http.get(`/v1/daemon/characters/${charA}/memory/fragments`, () =>
          HttpResponse.json({ fragments: [], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${charB}/memory/fragments`, () =>
          HttpResponse.json({ fragments: [], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${charA}/knowledge`, () =>
          HttpResponse.json({ items: [entryA], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${charB}/knowledge`, () =>
          HttpResponse.json({ items: [], pagination: PAGINATION }),
        ),
        http.get(`/v1/daemon/characters/${charA}/knowledge/${entryA.entry_id}`, () =>
          HttpResponse.json({ item: entryA, summary: 'the harbor pilot' }),
        ),
        http.get(`/v1/daemon/characters/${charB}/knowledge/:entryId`, ({ params }) => {
          bDetailReads.push(String(params.entryId));
          return HttpResponse.json({ item: entryA, summary: '' });
        }),
        http.post(`/v1/daemon/characters/${charA}/soul/reflect`, () =>
          HttpResponse.json(SOUL(charA)),
        ),
        http.post(`/v1/daemon/characters/${charB}/soul/reflect`, () =>
          HttpResponse.json(SOUL(charB)),
        ),
      );

      const user = userEvent.setup();
      renderPage();

      const ariaRow = (await screen.findByText('Aria')).closest('li') as HTMLElement | null;
      const bexRow = screen.getByText('Bex').closest('li') as HTMLElement | null;
      if (!ariaRow || !bexRow) throw new Error('character rows missing');

      await user.click(within(ariaRow).getByRole('button', { name: 'Bindings' }));
      await screen.findByText('World bindings — Aria');
      await user.type(screen.getByLabelText('World ID'), 'wld-from-aria');

      await user.click(within(ariaRow).getByRole('button', { name: 'Artifacts' }));
      await screen.findByText('Pending review — Aria');
      await user.type(screen.getByLabelText('Raw digest'), 'digest-from-aria');
      await screen.findByText('Mira');
      await user.click(screen.getByRole('button', { name: 'Edit' }));
      const editForm = await screen.findByRole('form', { name: 'Edit entry' });
      await within(editForm).findByDisplayValue('Mira');

      await user.click(within(bexRow).getByRole('button', { name: 'Bindings' }));
      await screen.findByText('World bindings — Bex');
      expect(screen.getByLabelText('World ID')).toHaveValue('');
      await user.click(within(bexRow).getByRole('button', { name: 'Artifacts' }));
      await screen.findByText('Pending review — Bex');

      expect(screen.getByLabelText('Raw digest')).toHaveValue('');
      expect(screen.queryByRole('form', { name: 'Edit entry' })).toBeNull();
      expect(screen.queryByText('Mira')).toBeNull();
      await screen.findByText('No knowledge entries yet.');
      await waitFor(() => expect(bDetailReads).toEqual([]));
    });
  });
});
