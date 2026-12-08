/**
 *
 * The disclosure is only useful if a creator can open it from the open
 * strategy. One action must walk the document the surface displays — the
 * applied document, or the compose working document when composing — and open
 * the existing disclosure with the real trajectory; a refused walk lands on the
 * same failed state.
 */
import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import { delay, http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { StrategyCanvas } from '@/components/canvas/strategy-canvas';
import { BrowserClient } from '@/lib/nexus';
import { useHandlers } from '@/test/msw-server';
import { candidateDocument, simulationTrajectory } from '@/test/simulation-fixture';
import { renderInApp } from '@/test/test-providers';

const applied = vi.hoisted(() => ({ current: undefined as unknown }));
const shellProps = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));

vi.mock('@/components/canvas/strategy-canvas/hooks/use-strategy-applied', async () => {
  const { candidateDocument } = await import('@/test/simulation-fixture');
  const fallback = candidateDocument({ id: 'novel-writing' });
  return {
    useStrategyApplied: () => ({
      data: {
        current_apply: {
          apply_id: 'app_1',
          approval_id: 'apr_42',
          content_hash: 'hash-1',
          applied_at: '2026-11-13T01:00:00Z',
          supersedes_apply_id: null,
        },
        newest_approval: null,
        applied_document: (applied.current ?? fallback) as typeof fallback,
        applied_document_refusal: null,
      },
      isLoading: false,
      isError: false,
      error: null,
      isPending: false,
      refetch: () => Promise.resolve(undefined),
    }),
  };
});
vi.mock('@/components/canvas/canvas-shell', () => ({
  CanvasShell: (props: Record<string, unknown>) => {
    shellProps.current = props;
    return null;
  },
  useNodeChangeHandler: () => () => {},
}));

vi.mock('@/components/canvas/strategy-canvas/hooks/use-strategy-canvas', () => ({
  useStrategyCanvas: () => ({
    parsed: undefined,
    revision: 1,
    activeSession: null,
    creatorId: 'c1',
    activeScheduleId: undefined,
    form: { label: '', description: '', nextTarget: '', promptBody: '' },
    setForm: () => {},
    activeSection: 'state',
    setActiveSection: () => {},
  }),
}));

vi.mock('@/components/canvas/strategy-canvas/inspectors/state-inspector', () => ({
  StateInspector: () => null,
}));
vi.mock('@/components/canvas/strategy-canvas/inspectors/edge-inspector', () => ({
  EdgeInspector: () => null,
}));
vi.mock('@/components/canvas/strategy-canvas/inspectors/prompt-inspector', () => ({
  PromptInspector: () => null,
}));
vi.mock('@/components/canvas/strategy-canvas/inspector-panel', () => ({
  InspectorPanel: () => null,
}));
vi.mock('@/components/canvas/strategy-canvas/state-machine', () => ({
  ValidationPanel: () => null,
  RevisionBadge: () => null,
  ArtifactsList: () => null,
  originalFormOf: () => ({ label: '', description: '', nextTarget: '', promptBody: '' }),
  templateRefOf: () => undefined,
  isSectionDirty: () => false,
}));
vi.mock('@/components/canvas/strategy-alt-view', () => ({
  StrategyAltView: () => null,
}));
vi.mock('@/components/canvas/strategy-nodes', () => ({
  strategyNodeTypes: {},
}));
vi.mock('@/components/canvas/idea-input', () => ({
  IdeaInput: () => null,
}));

const STRATEGY_ID = 'novel-writing';
const SIMULATE_PATH = `/v1/daemon/strategies/${STRATEGY_ID}/simulate`;

function renderCanvas(onApproveCandidate?: () => void) {
  renderInApp(
    <StrategyCanvas presetId={STRATEGY_ID} onApproveCandidate={onApproveCandidate} />,
    { client: new BrowserClient() },
  );
}

afterEach(() => {
  cleanup();
  applied.current = undefined;
});

describe('StrategyCanvas — Simulate action', () => {
  it('walks the applied document and opens the disclosure with the trajectory', async () => {
    const appliedDocument = candidateDocument({ id: STRATEGY_ID });
    applied.current = appliedDocument;
    const simulateBodies: unknown[] = [];
    useHandlers(
      http.post(SIMULATE_PATH, async ({ request }) => {
        simulateBodies.push(await request.json());
        return HttpResponse.json(simulationTrajectory());
      }),
    );

    renderCanvas();
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));

    await waitFor(() => expect(screen.getByTestId('approve-simulation-level')).toBeInTheDocument());
    expect(simulateBodies).toEqual([{ document: appliedDocument }]);
    expect(screen.getByTestId('approve-simulation-level')).toHaveTextContent(
      'Judge branch reachability',
    );
    expect(screen.getByTestId('approve-stubbed-judges')).toBeInTheDocument();
    expect(screen.getByTestId('approve-effect-summary')).toBeInTheDocument();
    expect(screen.getByTestId('approve-predicted-waits')).toBeInTheDocument();
    expect(screen.getByTestId('approve-no-output-preview')).toBeInTheDocument();
  });

  it('uses the existing failed state when the walk is refused', async () => {
    useHandlers(
      http.post(SIMULATE_PATH, () =>
        HttpResponse.json(
          { error: { code: 'invalid_input', message: 'Document is not simulatable' } },
          { status: 400 },
        ),
      ),
    );

    renderCanvas();
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));

    await waitFor(() => expect(screen.getByTestId('approve-simulate-failed')).toBeInTheDocument());
    expect(screen.queryByTestId('approve-simulation-level')).not.toBeInTheDocument();
  });

  it('re-opens a fresh trajectory without walking it again', async () => {
    const simulate = vi.fn(() => HttpResponse.json(simulationTrajectory()));
    useHandlers(http.post(SIMULATE_PATH, simulate));

    renderCanvas();
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));
    await waitFor(() => expect(screen.getByTestId('approve-simulation-level')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: 'Close dialog' }));
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));
    await waitFor(() => expect(screen.getByTestId('approve-simulation-level')).toBeInTheDocument());

    expect(simulate).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId('approve-stale')).not.toBeInTheDocument();
  });

  it('walks the applied document the surface displays, not the installed preset', async () => {
    const base = candidateDocument({ id: STRATEGY_ID });
    const appliedDocument = candidateDocument({
      id: STRATEGY_ID,
      nodes: [...base.nodes, { id: 'applied-only', kind: 'outer_state', effect_class: 'pure' }],
    });
    applied.current = appliedDocument;

    const simulateBodies: unknown[] = [];
    useHandlers(
      http.post(SIMULATE_PATH, async ({ request }) => {
        simulateBodies.push(await request.json());
        return HttpResponse.json(simulationTrajectory({ collapsed_nodes: [] }));
      }),
    );

    renderCanvas(() => {});
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));
    await waitFor(() => expect(screen.getByTestId('approve-simulation-level')).toBeInTheDocument());
    await waitFor(() =>
      expect((shellProps.current.nodes as unknown[] | undefined)?.length).toBeGreaterThan(0),
    );

    // The POST body is the displayed applied document, not a fetched installed preset.
    expect(simulateBodies).toEqual([{ document: appliedDocument }]);

    const nodes = shellProps.current.nodes as Array<{
      id: string;
      data: Record<string, unknown>;
    }>;
    expect(nodes.map((node) => node.id)).toContain('applied-only');
    // Coverage markers describe the document that was walked.
    expect(
      nodes
        .filter((node) => node.data.simulated === true)
        .map((node) => node.id)
        .sort(),
    ).toEqual(['done', 'draft', 'routing']);
    expect(shellProps.current.summaryText).toContain('Simulated nodes:');

    // The trajectory matches the displayed document, so it is current and approvable.
    expect(screen.queryByTestId('approve-stale')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Approve' })).toBeEnabled();
  });

  it('re-walks the displayed document when the applied document moved on between opens', async () => {
    const walkedEntries: string[] = [];
    useHandlers(
      http.post(SIMULATE_PATH, async ({ request }) => {
        const body = (await request.json()) as { document: { entry: string } };
        walkedEntries.push(body.document.entry);
        if (walkedEntries.length === 2) await delay(100);
        return HttpResponse.json(simulationTrajectory());
      }),
    );

    renderCanvas();
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));
    await waitFor(() => expect(screen.getByTestId('approve-simulation-level')).toBeInTheDocument());

    applied.current = candidateDocument({ id: STRATEGY_ID, entry: 'routing' });
    fireEvent.click(screen.getByRole('button', { name: 'Close dialog' }));
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));

    await waitFor(() => expect(screen.getByTestId('approve-stale')).toBeInTheDocument());
    expect(screen.getByText('Running the static simulation…')).toBeInTheDocument();

    await waitFor(() =>
      expect(screen.queryByTestId('approve-stale')).not.toBeInTheDocument(),
    );
    expect(walkedEntries).toEqual(['draft', 'routing']);
  });

  it('keeps a trajectory walked from a previous applied document stale and unapprovable', async () => {
    applied.current = candidateDocument({ id: STRATEGY_ID });
    const simulate = vi.fn(() => HttpResponse.json(simulationTrajectory()));
    useHandlers(http.post(SIMULATE_PATH, simulate));

    const { rerender } = renderInApp(
      <StrategyCanvas presetId={STRATEGY_ID} onApproveCandidate={() => {}} />,
      { client: new BrowserClient() },
    );
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));
    await waitFor(() => expect(screen.getByTestId('approve-simulation-level')).toBeInTheDocument());
    expect(screen.getByRole('button', { name: 'Approve' })).toBeEnabled();

    // A newer apply lands: the retained snapshot describes the superseded document.
    applied.current = candidateDocument({ id: STRATEGY_ID, entry: 'routing' });
    rerender(<StrategyCanvas presetId={STRATEGY_ID} onApproveCandidate={() => {}} />);

    expect(screen.getByTestId('approve-stale')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Approve' })).toBeDisabled();

    // Re-running walks the displayed document and the mismatch clears.
    fireEvent.click(screen.getByRole('button', { name: 'Run simulation' }));
    await waitFor(() => expect(simulate).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(screen.queryByTestId('approve-stale')).not.toBeInTheDocument());
    expect(screen.getByRole('button', { name: 'Approve' })).toBeEnabled();
  });


  it('re-opens a fresh candidate trajectory without walking it again', async () => {
    const simulate = vi.fn(() => HttpResponse.json(simulationTrajectory()));
    useHandlers(http.post(SIMULATE_PATH, simulate));

    renderInApp(
      <StrategyCanvas
        presetId={STRATEGY_ID}
        candidate={candidateDocument({ id: STRATEGY_ID, revision: 1 })}
      />,
      { client: new BrowserClient() },
    );
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));
    await waitFor(() => expect(screen.getByTestId('approve-simulation-level')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: 'Close dialog' }));
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));
    await waitFor(() => expect(screen.getByTestId('approve-simulation-level')).toBeInTheDocument());

    expect(simulate).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId('approve-stale')).not.toBeInTheDocument();
  });

  it('re-runs a stale trajectory instead of offering a dead control', async () => {
    const simulate = vi.fn(() => HttpResponse.json(simulationTrajectory()));
    useHandlers(http.post(SIMULATE_PATH, simulate));

    const { rerender } = renderInApp(
      <StrategyCanvas
        presetId={STRATEGY_ID}
        candidate={candidateDocument({ id: STRATEGY_ID, revision: 1 })}
      />,
      { client: new BrowserClient() },
    );
    fireEvent.click(screen.getByRole('button', { name: 'Simulate…' }));
    await waitFor(() => expect(simulate).toHaveBeenCalledTimes(1));

    rerender(
      <StrategyCanvas
        presetId={STRATEGY_ID}
        candidate={candidateDocument({ id: STRATEGY_ID, entry: 'routing' })}
      />,
    );
    await waitFor(() => expect(screen.getByTestId('approve-stale')).toBeInTheDocument());

    // The applied view displays the new candidate too, so the re-walk describes it.
    applied.current = candidateDocument({ id: STRATEGY_ID, entry: 'routing' });
    fireEvent.click(screen.getByRole('button', { name: 'Run simulation' }));
    await waitFor(() => expect(simulate).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(screen.queryByTestId('approve-stale')).not.toBeInTheDocument());
  });
});
