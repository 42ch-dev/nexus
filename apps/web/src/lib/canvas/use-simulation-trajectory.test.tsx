import { fireEvent, screen, waitFor } from '@testing-library/react';
import { delay, http, HttpResponse } from 'msw';
import { describe, expect, it, vi } from 'vitest';

import type { WorkflowDocument } from '@42ch/nexus-contracts';

import { BrowserClient } from '@/lib/nexus';
import { useHandlers } from '@/test/msw-server';
import { candidateDocument, simulationTrajectory } from '@/test/simulation-fixture';
import { renderInApp } from '@/test/test-providers';

import { useSimulationTrajectory } from './use-simulation-trajectory';

const SIMULATE_PATH = '/v1/daemon/strategies/:strategyId/simulate';

function Harness({ entry = 'draft' }: { entry?: string }) {
  const candidate = candidateDocument({ entry });
  const simulation = useSimulationTrajectory(candidate);
  return (
    <div>
      <span data-testid="status">{simulation.status}</span>
      <span data-testid="level">{simulation.trajectory?.simulation_level ?? 'none'}</span>
      <button type="button" onClick={() => void simulation.run(candidate)}>
        Run
      </button>
    </div>
  );
}

function MutableHarness({ doc }: { doc: WorkflowDocument }) {
  const simulation = useSimulationTrajectory(doc);
  return (
    <div>
      <span data-testid="status">{simulation.status}</span>
      <button type="button" onClick={() => void simulation.run(doc)}>
        Run
      </button>
    </div>
  );
}

function DetachedHarness() {
  const doc = candidateDocument();
  const simulation = useSimulationTrajectory(undefined);
  return (
    <div>
      <span data-testid="status">{simulation.status}</span>
      <button type="button" onClick={() => void simulation.run(doc)}>
        Run
      </button>
    </div>
  );
}

describe('useSimulationTrajectory', () => {
  it('posts the candidate and exposes the returned trajectory', async () => {
    let requestBody: unknown = null;
    useHandlers(
      http.post(SIMULATE_PATH, async ({ request }) => {
        requestBody = await request.json();
        return HttpResponse.json(simulationTrajectory());
      }),
    );

    renderInApp(<Harness />, { client: new BrowserClient() });
    expect(screen.getByTestId('status')).toHaveTextContent('idle');

    fireEvent.click(screen.getByRole('button', { name: 'Run' }));

    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('ready'));
    expect(screen.getByTestId('level')).toHaveTextContent('reachability');
    expect(requestBody).toMatchObject({ document: { id: 'user/demo', entry: 'draft' } });
  });

  it('marks the trajectory stale when the candidate content changes after the run', async () => {
    useHandlers(http.post(SIMULATE_PATH, () => HttpResponse.json(simulationTrajectory())));

    const view = renderInApp(<Harness />, { client: new BrowserClient() });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('ready'));

    view.rerender(<Harness entry="routing" />);

    expect(screen.getByTestId('status')).toHaveTextContent('stale');
  });

  it('makes no staleness claim when no candidate is supplied', async () => {
    useHandlers(http.post(SIMULATE_PATH, () => HttpResponse.json(simulationTrajectory())));

    renderInApp(<DetachedHarness />, { client: new BrowserClient() });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));

    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('ready'));
  });

  it('reports a refused simulate as failed, not as a never-simulated candidate', async () => {
    useHandlers(
      http.post(SIMULATE_PATH, () =>
        HttpResponse.json(
          { error: { code: 'invalid_input', message: 'judge has no default edge' } },
          { status: 400 },
        ),
      ),
    );

    renderInApp(<Harness />, { client: new BrowserClient() });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));

    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('failed'));
    expect(screen.getByTestId('level')).toHaveTextContent('none');
  });

  it('keeps the retained trajectory when a re-run is refused, and succeeds on retry', async () => {
    let posts = 0;
    useHandlers(
      http.post(SIMULATE_PATH, () => {
        posts += 1;
        return posts === 2
          ? HttpResponse.json(
              { error: { code: 'unavailable', message: 'walk refused' } },
              { status: 503 },
            )
          : HttpResponse.json(simulationTrajectory());
      }),
    );

    renderInApp(<Harness />, { client: new BrowserClient() });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('ready'));

    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('failed'));
    expect(screen.getByTestId('level')).toHaveTextContent('reachability');

    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('ready'));
    expect(posts).toBe(3);
  });

  it('reports a document it cannot canonicalise as failed, then accepts a valid one', async () => {
    const posts = vi.fn(() => HttpResponse.json(simulationTrajectory()));
    useHandlers(http.post(SIMULATE_PATH, posts));

    // A BigInt has no JSON form, so the identity taken before the POST throws.
    const unserialisable = {
      ...candidateDocument(),
      meta: { ...candidateDocument().meta, extra: 1n },
    } as unknown as WorkflowDocument;

    const view = renderInApp(<MutableHarness doc={unserialisable} />, {
      client: new BrowserClient(),
    });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));

    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('failed'));
    expect(posts).not.toHaveBeenCalled();

    view.rerender(<MutableHarness doc={candidateDocument()} />);
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('ready'));
    expect(posts).toHaveBeenCalledTimes(1);
  });

  it('ignores a second run while a walk is in flight', async () => {
    const posts = vi.fn(async () => {
      await delay(50);
      return HttpResponse.json(simulationTrajectory());
    });
    useHandlers(http.post(SIMULATE_PATH, posts));

    renderInApp(<Harness />, { client: new BrowserClient() });
    const run = screen.getByRole('button', { name: 'Run' });
    fireEvent.click(run);
    fireEvent.click(run);

    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('ready'));
    expect(posts).toHaveBeenCalledTimes(1);
  });

  it('records the identity taken before the request, not the document after it', async () => {
    const doc = candidateDocument();
    useHandlers(
      http.post(SIMULATE_PATH, async () => {
        doc.entry = 'routing';
        return HttpResponse.json(simulationTrajectory());
      }),
    );

    renderInApp(<MutableHarness doc={doc} />, { client: new BrowserClient() });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));

    await waitFor(() => expect(screen.getByTestId('status')).toHaveTextContent('stale'));
  });
});
