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
import { makeQueryClient, renderInApp } from '@/test/test-providers';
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

      it('reopens on the saved revision so a second save uses the new one', async () => {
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

        // Production defaults: the reopened row must come from the cache the
        // save seeded, not from a refetch that would mask a missed seed.
        const user = userEvent.setup();
        await openArtifacts(user, productionQueryClient());

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        let form = await screen.findByRole('form', { name: 'Edit entry' });
        const firstName = await within(form).findByLabelText('Canonical name');
        await user.clear(firstName);
        await user.type(firstName, 'Mira Vell');
        await user.click(within(form).getByRole('button', { name: 'Save' }));

        // The save has settled only once the old form is gone: the close and
        // the cache seed happen in the same commit. Clicking Edit earlier would
        // close this draft instead of reopening the saved one.
        await waitFor(() =>
          expect(screen.queryByRole('form', { name: 'Edit entry' })).toBeNull(),
        );
        expect(saves).toHaveLength(1);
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
        expect(saves[1]).toEqual({
          expected_revision: 4,
          canonical_name: 'Mira Vale',
          summary: 'the harbor pilot',
        });
      });

      it('renders a cached editor immediately inside staleTime and the saved text after a patch', async () => {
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

        // Production defaults: `staleTime` keeps the detail fresh across a
        // cancel/reopen, so no refetch is guaranteed and the form must render
        // from the cache rather than wait for one.
        const queryClient = productionQueryClient();
        const user = userEvent.setup();
        await openArtifacts(user, queryClient);

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        let form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira');
        expect(detailCalls).toBe(1);

        await user.click(within(form).getByRole('button', { name: 'Cancel' }));
        await user.click(screen.getByRole('button', { name: 'Edit' }));

        form = screen.getByRole('form', { name: 'Edit entry' });
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira');
        expect(detailCalls).toBe(1);

        const nameInput = within(form).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vell');
        await user.click(within(form).getByRole('button', { name: 'Save' }));

        // Settle before reopening: the form disappearing proves the save's
        // close + cache seed ran, not merely that MSW received the PATCH.
        await waitFor(() =>
          expect(screen.queryByRole('form', { name: 'Edit entry' })).toBeNull(),
        );
        expect(saves).toHaveLength(1);

        await user.click(screen.getByRole('button', { name: 'Edit' }));
        form = screen.getByRole('form', { name: 'Edit entry' });
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira Vell');
        expect(detailCalls).toBe(1);

        const secondName = within(form).getByLabelText('Canonical name');
        await user.clear(secondName);
        await user.type(secondName, 'Mira Vale');
        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(saves).toHaveLength(2));
        expect(saves[1]).toEqual({
          expected_revision: 4,
          canonical_name: 'Mira Vale',
          summary: 'the harbor pilot',
        });
      });

      it('reloads the server row after a conflict instead of resubmitting the rejected revision', async () => {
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
            if (body.expected_revision !== stored.revision) {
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
        let form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira');

        // Another writer advances the row after this draft's revision was seeded.
        stored = { ...stored, revision: 4, canonical_name: 'Mira Renamed' };

        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await screen.findByText(/changed before your save was applied/);
        expect(saves).toEqual([
          { expected_revision: 3, canonical_name: 'Mira', summary: 'the harbor pilot' },
        ]);

        await user.click(within(form).getByRole('button', { name: 'Cancel' }));
        await user.click(screen.getByRole('button', { name: 'Edit' }));

        form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira Renamed');
        expect(detailCalls).toBe(2);

        const nameInput = within(form).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vale');
        await user.click(within(form).getByRole('button', { name: 'Save' }));

        await waitFor(() => expect(saves).toHaveLength(2));
        expect(saves[1]).toEqual({
          expected_revision: 4,
          canonical_name: 'Mira Vale',
          summary: 'the harbor pilot',
        });
      });

      it('keeps the next entry draft open when a previous save succeeds after the switch', async () => {
        const entryBId = 'kne_22222222222222222222222222222222';
        const entryB = {
          ...entry,
          entry_id: entryBId,
          canonical_name: 'Neri',
          holder_entry_id: 'hld_22222222222222222222222222222222',
          revision: 2,
        };
        let releaseSaveA: (() => void) | null = null;
        let detailCallsB = 0;
        const detailUrlA = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        const detailUrlB = `/v1/daemon/characters/${characterId}/knowledge/${entryBId}`;
        useArtifactsPage([
          knowledgeList([entry, entryB]),
          http.get(detailUrlA, () =>
            HttpResponse.json({ item: entry, summary: 'the harbor pilot' }),
          ),
          http.get(detailUrlB, () => {
            detailCallsB += 1;
            return HttpResponse.json({ item: entryB, summary: 'the ferry hand' });
          }),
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
        let form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira');
        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releaseSaveA).not.toBeNull());

        // The previous save is still in flight when the editor moves to B.
        await user.click(within(rowB).getByRole('button', { name: 'Edit' }));
        form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Neri');
        const nameInput = within(form).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Neri Voss');

        releaseSaveA!();

        await waitFor(() =>
          expect(
            queryClient.getQueryData<{ item: { revision: number } }>(
              queryKeys.characters.knowledge.detail(characterId, entryId),
            )?.item.revision,
          ).toBe(4),
        );
        // A's settlement never closes or rewrites the B draft.
        expect(screen.getByRole('form', { name: 'Edit entry' })).toBe(form);
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Neri Voss');
        expect(screen.queryByText(/changed before your save was applied/)).toBeNull();
        expect(
          queryClient.getQueryData<{ item: { revision: number } }>(
            queryKeys.characters.knowledge.detail(characterId, entryBId),
          )?.item.revision,
        ).toBe(2);
        expect(detailCallsB).toBe(1);
      });

      it('keeps the newly opened entry when the previous save settles in the same turn', async () => {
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

        // Same turn: click B's Edit and release A's response without an
        // intervening await, then flush.
        await act(async () => {
          fireEvent.click(within(rowB).getByRole('button', { name: 'Edit' }));
          releaseSaveA!();
          await Promise.resolve();
        });

        // A's settlement is asynchronous past the response (`onSuccess` awaits
        // cancellation before seeding): wait for it explicitly before reading
        // the UI it may touch, so a still-empty A cache cannot read as a
        // closed B draft.
        const detailKeyA = queryKeys.characters.knowledge.detail(characterId, entryId);
        await waitFor(() =>
          expect(
            queryClient.getQueryData<{ item: { revision: number } }>(detailKeyA)?.item.revision,
          ).toBe(4),
        );
        await waitFor(() =>
          expect(
            queryClient.getMutationCache().getAll().some((m) => m.state.status === 'pending'),
          ).toBe(false),
        );

        const form = await screen.findByRole(
          'form',
          { name: 'Edit entry' },
          { timeout: 2000 },
        );
        await within(form).findByDisplayValue('Neri');
      });

      it('keeps a reopened draft of the same entry and flags it stale when the old save lands', async () => {
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        let releaseSaveA: (() => void) | null = null;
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
              releaseSaveA = resolve;
            });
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
        await waitFor(() => expect(releaseSaveA).not.toBeNull());

        // Cancel and reopen the same entry while that save is still in flight.
        await user.click(within(firstForm).getByRole('button', { name: 'Cancel' }));
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const form = screen.getByRole('form', { name: 'Edit entry' });
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira');
        const nameInput = within(form).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vale');

        releaseSaveA!();

        const detailKey = queryKeys.characters.knowledge.detail(characterId, entryId);
        await waitFor(() =>
          expect(
            queryClient.getQueryData<{ item: { revision: number } }>(detailKey)?.item.revision,
          ).toBe(4),
        );
        await waitFor(() =>
          expect(
            queryClient.getMutationCache().getAll().some((m) => m.state.status === 'pending'),
          ).toBe(false),
        );

        // The old session's success seeded the row but must not close this one.
        expect(screen.getByRole('form', { name: 'Edit entry' })).toBe(form);
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira Vale');
        await screen.findByText(/changed elsewhere while you were editing/);
        expect(saves).toHaveLength(1);
      });

      it('keeps the next entry draft and cache when a previous save settles as a conflict', async () => {
        const entryBId = 'kne_22222222222222222222222222222222';
        const entryB = {
          ...entry,
          entry_id: entryBId,
          canonical_name: 'Neri',
          holder_entry_id: 'hld_22222222222222222222222222222222',
          revision: 2,
        };
        let releaseSaveA: (() => void) | null = null;
        let detailCallsB = 0;
        const detailUrlA = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        const detailUrlB = `/v1/daemon/characters/${characterId}/knowledge/${entryBId}`;
        useArtifactsPage([
          knowledgeList([entry, entryB]),
          http.get(detailUrlA, () =>
            HttpResponse.json({ item: entry, summary: 'the harbor pilot' }),
          ),
          http.get(detailUrlB, () => {
            detailCallsB += 1;
            return HttpResponse.json({ item: entryB, summary: 'the ferry hand' });
          }),
          http.patch(detailUrlA, async () => {
            await new Promise<void>((resolve) => {
              releaseSaveA = resolve;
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

        const rowA = (await screen.findByText('Mira')).closest('li') as HTMLElement | null;
        const rowB = screen.getByText('Neri').closest('li') as HTMLElement | null;
        if (!rowA || !rowB) throw new Error('knowledge rows missing');

        await user.click(within(rowA).getByRole('button', { name: 'Edit' }));
        let form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Mira');
        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await waitFor(() => expect(releaseSaveA).not.toBeNull());

        // The previous save is still in flight when the editor moves to B.
        await user.click(within(rowB).getByRole('button', { name: 'Edit' }));
        form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByDisplayValue('Neri');
        const nameInput = within(form).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Neri Voss');

        releaseSaveA!();
        await waitFor(() =>
          expect(
            queryClient.getQueryData(
              queryKeys.characters.knowledge.detail(characterId, entryId),
            ),
          ).toBeUndefined(),
        );

        // A's refusal stays with A: B keeps its draft, its cache and no error.
        expect(screen.getByRole('form', { name: 'Edit entry' })).toBe(form);
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Neri Voss');
        expect(screen.queryByText(/changed before your save was applied/)).toBeNull();
        expect(
          queryClient.getQueryData(queryKeys.characters.knowledge.detail(characterId, entryBId)),
        ).toBeDefined();
        expect(detailCallsB).toBe(1);
      });

      it('keeps the cached draft when the 409 is character_busy role contention', async () => {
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

        const queryClient = productionQueryClient();
        const user = userEvent.setup();
        await openArtifacts(user, queryClient);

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
            // Captured at request time: this read still returns the pre-save row.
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

        // The save has settled only once the form is gone: it closes in the same
        // commit that seeds the cache with the PATCH response. Releasing earlier
        // would let the stale read win the write and still pass.
        await waitFor(() =>
          expect(screen.queryByRole('form', { name: 'Edit entry' })).toBeNull(),
        );
        expect(saves).toHaveLength(1);

        releaseLateRead!();
        await waitFor(() => expect(queryClient.isFetching({ queryKey: detailKey })).toBe(0));
        expect(
          queryClient.getQueryData<{ item: { revision: number } }>(detailKey)?.item.revision,
        ).toBe(4);

        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const reopened = screen.getByRole('form', { name: 'Edit entry' });
        expect(within(reopened).getByLabelText('Canonical name')).toHaveValue('Mira Vell');
        expect(detailCalls).toBe(2);

        const secondName = within(reopened).getByLabelText('Canonical name');
        await user.clear(secondName);
        await user.type(secondName, 'Mira Vale');
        await user.click(within(reopened).getByRole('button', { name: 'Save' }));

        await waitFor(() => expect(saves).toHaveLength(2));
        expect(saves[1]).toEqual({
          expected_revision: 4,
          canonical_name: 'Mira Vale',
          summary: 'the harbor pilot',
        });
      });

      it('reloads the server row after a conflict once the Artifacts panel is reopened', async () => {
        let stored: Record<string, unknown> = { ...entry };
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
            if (body.expected_revision !== stored.revision) {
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

        stored = { ...stored, revision: 4, canonical_name: 'Mira Renamed' };
        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await screen.findByText(/changed before your save was applied/);

        // Closing the panel unmounts the whole section: no close handler runs.
        await user.click(screen.getByRole('button', { name: 'Artifacts' }));
        await waitFor(() => expect(screen.queryByRole('form', { name: 'Edit entry' })).toBeNull());

        await user.click(screen.getByRole('button', { name: 'Artifacts' }));
        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));

        const reopened = await screen.findByRole('form', { name: 'Edit entry' });
        await within(reopened).findByDisplayValue('Mira Renamed');

        const nameInput = within(reopened).getByLabelText('Canonical name');
        await user.clear(nameInput);
        await user.type(nameInput, 'Mira Vale');
        await user.click(within(reopened).getByRole('button', { name: 'Save' }));

        await waitFor(() => expect(saves).toHaveLength(2));
        expect(saves[1]).toEqual({
          expected_revision: 4,
          canonical_name: 'Mira Vale',
          summary: 'the harbor pilot',
        });
      });

      it('keeps typed text and flags a stale edit when the detail revision advances', async () => {
        let stored: Record<string, unknown> = { ...entry };
        let patched: Record<string, unknown> | null = null;
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, () =>
            HttpResponse.json({ item: stored, summary: 'the harbor pilot' }),
          ),
          http.patch(detailUrl, async ({ request }) => {
            patched = (await request.json()) as Record<string, unknown>;
            return HttpResponse.json({ item: stored, summary: 'the harbor pilot' });
          }),
        ]);

        const queryClient = makeQueryClient();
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
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira Vell');
        expect(within(form).getByLabelText('Summary')).toHaveValue('the harbor pilot');

        await user.click(within(form).getByRole('button', { name: 'Save' }));
        await waitFor(() =>
          expect(patched).toEqual({
            expected_revision: 3,
            canonical_name: 'Mira Vell',
            summary: 'the harbor pilot',
          }),
        );
      });

      it('shows the CAS refusal when the server rejects the seeded revision', async () => {
        let patched: Record<string, unknown> | null = null;
        const detailUrl = `/v1/daemon/characters/${characterId}/knowledge/${entryId}`;
        useArtifactsPage([
          knowledgeList([entry]),
          http.get(detailUrl, () =>
            HttpResponse.json({ item: entry, summary: 'the harbor pilot' }),
          ),
          http.patch(detailUrl, async ({ request }) => {
            patched = (await request.json()) as Record<string, unknown>;
            return HttpResponse.json(
              {
                success: false,
                error: {
                  code: 'owner_busy',
                  message: 'revision mismatch: expected 3, stored 4',
                  details: { conflict_code: 'knowledge_revision_conflict' },
                },
              },
              { status: 409 },
            );
          }),
        ]);

        const user = userEvent.setup();
        await openArtifacts(user);

        await screen.findByText('Mira');
        await user.click(screen.getByRole('button', { name: 'Edit' }));
        const form = await screen.findByRole('form', { name: 'Edit entry' });
        await within(form).findByLabelText('Canonical name');
        await user.click(within(form).getByRole('button', { name: 'Save' }));

        await screen.findByText(/changed before your save was applied/);
        expect(patched).toEqual({
          expected_revision: 3,
          canonical_name: 'Mira',
          summary: 'the harbor pilot',
        });
        expect(within(form).getByLabelText('Canonical name')).toHaveValue('Mira');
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
