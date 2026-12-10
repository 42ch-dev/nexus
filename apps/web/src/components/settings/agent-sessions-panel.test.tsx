import { http, HttpResponse } from 'msw';
import { describe, expect, it, vi } from 'vitest';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';

import { AgentSessionsPanel } from '@/components/settings/agent-sessions-panel';
import { BrowserClient } from '@/lib/nexus';
import { useHandlers } from '@/test/msw-server';
import { renderInApp } from '@/test/test-providers';

const SESSIONS_URL = '/v1/daemon/agent-host/sessions';

function session(overrides: Record<string, unknown> = {}) {
  return {
    session_id: '3f6c2a90-9d2b-4c5e-8a11-7c9e0b1d2e3f',
    provider_id: 'codex',
    state: 'Ready',
    ...overrides,
  };
}

function listResponse(items: Array<Record<string, unknown>>) {
  return {
    items,
    pagination: { limit: 50, has_more: false },
  };
}

describe('AgentSessionsPanel', () => {
  it('renders the empty state without protocol jargon', async () => {
    renderInApp(<AgentSessionsPanel />, { client: new BrowserClient() });

    const panel = screen.getByTestId('settings-agent-sessions');
    expect(
      await within(panel).findByText('No live sessions'),
    ).toBeInTheDocument();
    expect(
      within(panel).getByText(/Sessions started by your creative work/i),
    ).toBeInTheDocument();
    expect(panel.textContent).not.toMatch(/\bACP\b/);
  });

  it('maps live session states, models, and accessible shutdown labels', async () => {
    useHandlers(
      http.get(SESSIONS_URL, () =>
        HttpResponse.json(
          listResponse([
            session(),
            session({
              session_id: 'b81e4d20-1a2c-4f6b-9e3d-5c7a9b0d1e2f',
              provider_id: 'claude-native',
              state: 'Busy(HostOperationId(01a2))',
              model: 'claude-sonnet-4',
            }),
          ]),
        ),
      ),
    );

    renderInApp(<AgentSessionsPanel />, { client: new BrowserClient() });

    const table = await screen.findByTestId('agent-sessions-table');
    expect(within(table).getByText('codex')).toBeInTheDocument();
    expect(within(table).getByText('Default')).toBeInTheDocument();
    expect(within(table).getByText('claude-native')).toBeInTheDocument();
    expect(within(table).getByText('Busy')).toBeInTheDocument();
    expect(within(table).getByText('claude-sonnet-4')).toBeInTheDocument();
    expect(
      within(table).getByRole('button', { name: 'Shut down session for codex' }),
    ).toBeEnabled();
  });

  it('shows a recoverable error state and loads sessions after retry', async () => {
    const user = userEvent.setup();
    let shouldFail = true;
    useHandlers(
      http.get(SESSIONS_URL, () => {
        if (shouldFail) {
          return HttpResponse.json(
            { success: false, error: { code: 'internal', message: 'offline' } },
            { status: 500 },
          );
        }
        return HttpResponse.json(listResponse([session()]));
      }),
    );

    renderInApp(<AgentSessionsPanel />, { client: new BrowserClient() });

    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(/Could not load live sessions/i);
    expect(
      screen.getByRole('button', { name: 'Refresh live sessions' }),
    ).toBeEnabled();

    shouldFail = false;
    await user.click(screen.getByRole('button', { name: 'Try again' }));

    expect(await screen.findByTestId('agent-sessions-table')).toBeInTheDocument();
    expect(screen.getByText('codex')).toBeInTheDocument();
  });

  it('refreshes externally started sessions from the empty state', async () => {
    const user = userEvent.setup();
    let items: Array<Record<string, unknown>> = [];
    useHandlers(
      http.get(SESSIONS_URL, () => HttpResponse.json(listResponse(items))),
    );

    renderInApp(<AgentSessionsPanel />, { client: new BrowserClient() });

    expect(
      await screen.findByText('No live sessions'),
    ).toBeInTheDocument();

    items = [session()];
    await user.click(
      screen.getByRole('button', { name: 'Refresh live sessions' }),
    );

    expect(await screen.findByText('codex')).toBeInTheDocument();
    expect(screen.queryByText('No live sessions')).not.toBeInTheDocument();
  });

  it('requires confirmation before shutting down a session and refreshes the list', async () => {
    const user = userEvent.setup();
    let shutDown = false;
    const deleteSpy = vi.fn();
    useHandlers(
      http.get(SESSIONS_URL, () =>
        HttpResponse.json(listResponse(shutDown ? [] : [session()])),
      ),
      http.delete(`${SESSIONS_URL}/:sessionId`, ({ params }) => {
        deleteSpy(params.sessionId);
        shutDown = true;
        return HttpResponse.json({ session_id: params.sessionId, status: 'stopped' });
      }),
    );

    renderInApp(<AgentSessionsPanel />, { client: new BrowserClient() });

    const shutdownButton = await screen.findByRole('button', {
      name: 'Shut down session for codex',
    });
    await user.click(shutdownButton);
    const dialog = screen.getByRole('dialog', { name: 'Shut down session?' });
    expect(dialog).toHaveTextContent('codex');
    expect(dialog).toHaveTextContent('3f6c2a90…2e3f');

    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(deleteSpy).not.toHaveBeenCalled();
    await waitFor(() => expect(shutdownButton).toHaveFocus());

    await user.click(shutdownButton);
    const confirmDialog = screen.getByRole('dialog', { name: 'Shut down session?' });
    await user.click(
      within(confirmDialog).getByRole('button', { name: 'Shut down' }),
    );

    await waitFor(() =>
      expect(deleteSpy).toHaveBeenCalledWith(
        '3f6c2a90-9d2b-4c5e-8a11-7c9e0b1d2e3f',
      ),
    );
    expect(
      await screen.findByText('No live sessions'),
    ).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    await waitFor(() =>
      expect(
        screen.getByRole('heading', { name: 'Live Sessions' }),
      ).toHaveFocus(),
    );
  });

  it('reconciles a shutdown for a session that is already gone', async () => {
    const user = userEvent.setup();
    let ended = false;
    useHandlers(
      http.get(SESSIONS_URL, () =>
        HttpResponse.json(listResponse(ended ? [] : [session()])),
      ),
      http.delete(`${SESSIONS_URL}/:sessionId`, () => {
        ended = true;
        return HttpResponse.json(
          {
            success: false,
            error: { code: 'not_found', message: 'session not found' },
          },
          { status: 404 },
        );
      }),
    );

    renderInApp(<AgentSessionsPanel />, { client: new BrowserClient() });

    await user.click(
      await screen.findByRole('button', { name: 'Shut down session for codex' }),
    );
    const dialog = screen.getByRole('dialog', { name: 'Shut down session?' });
    await user.click(
      within(dialog).getByRole('button', { name: 'Shut down' }),
    );

    expect(
      await screen.findByText(
        'Session is no longer running. The list has been refreshed.',
      ),
    ).toBeInTheDocument();
    expect(
      await screen.findByText('No live sessions'),
    ).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(
      screen.queryByText('Could not shut down session'),
    ).not.toBeInTheDocument();
    await waitFor(() =>
      expect(
        screen.getByRole('heading', { name: 'Live Sessions' }),
      ).toHaveFocus(),
    );
  });

  it('keeps the confirmation open and surfaces an error toast when shutdown fails', async () => {
    const user = userEvent.setup();
    useHandlers(
      http.get(SESSIONS_URL, () => HttpResponse.json(listResponse([session()]))),
      http.delete(`${SESSIONS_URL}/:sessionId`, () =>
        HttpResponse.json(
          { success: false, error: { code: 'conflict', message: 'busy' } },
          { status: 409 },
        ),
      ),
    );

    renderInApp(<AgentSessionsPanel />, { client: new BrowserClient() });

    await user.click(
      await screen.findByRole('button', { name: 'Shut down session for codex' }),
    );
    const dialog = screen.getByRole('dialog', { name: 'Shut down session?' });
    await user.click(
      within(dialog).getByRole('button', { name: 'Shut down' }),
    );

    expect(
      await screen.findByText('Could not shut down session'),
    ).toBeInTheDocument();
    expect(
      screen.getByRole('dialog', { name: 'Shut down session?' }),
    ).toBeInTheDocument();
    expect(screen.getByText('codex')).toBeInTheDocument();
  });
});
