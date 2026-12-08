/**
 * A bare "simulated" badge satisfies none of these: every assertion reads a
 * trajectory value (level wording, the stubbed-judge count and ids, the effect
 * summary reading, the predicted-wait label) or the no-output-preview statement.
 */
import { fireEvent, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { renderInApp } from '@/test/test-providers';
import { simulationTrajectory } from '@/test/simulation-fixture';

import { ApproveDisclosure } from './approve-disclosure';

function renderDisclosure(
  overrides: Partial<React.ComponentProps<typeof ApproveDisclosure>> = {},
) {
  const props: React.ComponentProps<typeof ApproveDisclosure> = {
    open: true,
    onOpenChange: vi.fn(),
    status: 'ready',
    trajectory: simulationTrajectory(),
    error: null,
    onApprove: vi.fn(),
    ...overrides,
  };
  renderInApp(<ApproveDisclosure {...props} />);
  return props;
}

const approveButton = () => screen.getByRole('button', { name: 'Approve' });

describe('ApproveDisclosure — five disclosure elements', () => {
  it('1. renders simulation_level in words', () => {
    renderDisclosure();

    expect(screen.getByTestId('approve-simulation-level')).toHaveTextContent(
      'the default/linear closure is explored; a declared judge outcome that leads outside it is entered one level and marked collapsed, while a target that is also on the closure stays explored',
    );
  });

  it('2. renders the stubbed_judges count with an expandable id list', () => {
    renderDisclosure({
      trajectory: simulationTrajectory({
        stubbed_judges: ['routing', 'quality_gate'],
      }),
    });

    expect(screen.getByTestId('approve-stubbed-judges')).toHaveTextContent(
      '2 judges not evaluated (no model call)',
    );
    const details = screen
      .getByTestId('approve-stubbed-judges')
      .querySelector('details') as HTMLDetailsElement;
    expect(details.open).toBe(false);
    expect(details).toHaveTextContent('routing');
    expect(details).toHaveTextContent('quality_gate');

    fireEvent.click(screen.getByText('Show unevaluated judge ids'));
    expect(details.open).toBe(true);
  });

  it('3. labels effect_summary as a declared-class estimate, not a forecast', () => {
    renderDisclosure({
      trajectory: simulationTrajectory({ effect_summary: 'external' }),
    });

    const summary = screen.getByTestId('approve-effect-summary');
    expect(summary).toHaveTextContent('external');
    expect(summary).toHaveTextContent(/declared effect summary/i);
    expect(summary).toHaveTextContent(/declared-class estimate over explored and collapsed nodes/i);
    expect(summary).toHaveTextContent(/effects beyond a collapsed node are not included/i);
  });

  it('4. labels predicted waits and bounds the list when a judge is stubbed', () => {
    renderDisclosure({
      trajectory: simulationTrajectory({ stubbed_judges: ['routing'] }),
    });

    const waits = screen.getByTestId('approve-predicted-waits');
    expect(waits).toHaveTextContent('Predicted (static) waits: 1');
    expect(waits).toHaveTextContent('pause');
    expect(screen.getByTestId('approve-predicted-waits-bound')).toHaveTextContent(
      'include collapsed nodes themselves',
    );
  });

  it('discloses the explored closure and the alternate-only collapsed ids separately', () => {
    renderDisclosure({
      trajectory: simulationTrajectory({
        nodes_visited: ['done', 'draft', 'routing'],
        collapsed_nodes: ['pause', 'recheck'],
        predicted_waits: [{ reason: 'manual', subject: 'pause' }],
      }),
    });

    const coverage = screen.getByTestId('approve-collapsed-nodes');
    expect(coverage).toHaveTextContent('Explored closure: 3 nodes');
    expect(coverage).toHaveTextContent(
      'Collapsed alternate-only: 2 nodes (entered one level, not expanded)',
    );
    expect(coverage).toHaveTextContent('pause');
    expect(coverage).toHaveTextContent('recheck');
    expect(screen.getByTestId('approve-predicted-waits')).toHaveTextContent('pause');
  });

  it('states that nothing was collapsed when every outcome stayed on the closure', () => {
    renderDisclosure({ trajectory: simulationTrajectory({ collapsed_nodes: [] }) });

    expect(screen.getByTestId('approve-collapsed-nodes')).toHaveTextContent(
      'No collapsed nodes: every declared judge outcome of the explored judges led back into the explored closure',
    );
    // A stubbed judge alone does not warrant the one-level bound note: with nothing collapsed the
    // empty-closure copy above already says it, and no wait can be hidden behind a collapsed node.
    expect(screen.queryByTestId('approve-predicted-waits-bound')).not.toBeInTheDocument();
  });

  it('shows no bound note when no judge is stubbed', () => {
    renderDisclosure({
      trajectory: simulationTrajectory({ stubbed_judges: [] }),
    });

    const waits = screen.getByTestId('approve-predicted-waits');
    expect(waits).toHaveTextContent('Predicted (static) waits: 1');
    expect(screen.queryByTestId('approve-predicted-waits-bound')).not.toBeInTheDocument();
  });

  it('5. states that a passed simulation does not preview output', () => {
    renderDisclosure();

    expect(screen.getByTestId('approve-no-output-preview')).toHaveTextContent(
      'A passed simulation does not preview output',
    );
  });

  it('renders an out-of-contract payload without collapsed_nodes as unavailable coverage', () => {
    // Out of contract: the generated type fixes `schema_version: 2` and requires
    // `collapsed_nodes`, so no generated deserializer accepts this payload. Only this display
    // layer tolerates out-of-contract runtime data; the cast stays at the test boundary.
    const outOfContract: Record<string, unknown> = {
      ...simulationTrajectory(),
      schema_version: 1,
      simulation_level: 'reachability',
    };
    delete outOfContract.collapsed_nodes;

    renderDisclosure({ trajectory: outOfContract as never });

    expect(screen.getByTestId('approve-simulation-level')).toHaveTextContent(
      'Reachability only; judge branches not explored',
    );
    expect(screen.getByTestId('approve-simulation-level')).not.toHaveTextContent(
      /does not know this level/i,
    );
    const collapsed = screen.getByTestId('approve-collapsed-nodes');
    expect(collapsed).toHaveTextContent('Collapse coverage is unavailable');
    expect(collapsed).not.toHaveTextContent('Collapsed alternate-only: 0');
    expect(collapsed).not.toHaveTextContent('No collapsed nodes');
    expect(collapsed.querySelector('ul')).toBeNull();
    expect(screen.getByTestId('approve-stubbed-judges')).toBeInTheDocument();
    // No collapse coverage → the effect copy reports the supplied value without
    // claiming collapsed nodes were included or implying an upper bound.
    const effect = screen.getByTestId('approve-effect-summary');
    expect(effect).toHaveTextContent('as supplied by this trajectory');
    expect(effect).not.toHaveTextContent(/over explored and collapsed nodes/i);
    expect(effect).not.toHaveTextContent(/beyond a collapsed node/i);
    expect(screen.queryByTestId('approve-predicted-waits-bound')).not.toBeInTheDocument();
  });

  it('treats an unknown simulation_level as unsupported instead of assuming reachability', () => {
    renderDisclosure({
      trajectory: simulationTrajectory({ simulation_level: 'branch_explored' }),
    });

    expect(screen.getByTestId('approve-simulation-level')).toHaveTextContent(
      'branch_explored',
    );
    expect(screen.getByTestId('approve-simulation-level')).toHaveTextContent(
      /does not know this level/i,
    );
  });
});

describe('ApproveDisclosure — approval readiness', () => {
  it('enables Approve only for a fresh trajectory', () => {
    const props = renderDisclosure();

    expect(approveButton()).toBeEnabled();
    fireEvent.click(approveButton());
    expect(props.onApprove).toHaveBeenCalledTimes(1);
  });

  it('renders the stale banner from status alone', () => {
    renderDisclosure({ status: 'stale' });

    expect(screen.getByTestId('approve-stale')).toBeInTheDocument();
    expect(approveButton()).toBeDisabled();
  });

  it('keeps the stale banner visible while a replacement walk runs', () => {
    renderDisclosure({ status: 'running', isStale: true });

    expect(screen.getByTestId('approve-stale')).toBeInTheDocument();
    expect(screen.getByText('Running the static simulation…')).toBeInTheDocument();
  });

  it('shows the trajectory as stale and disables Approve after a revision change', () => {
    renderDisclosure({ status: 'stale', isStale: true });

    expect(screen.getByTestId('approve-stale')).toBeInTheDocument();
    expect(screen.getByTestId('approve-simulation-level')).toBeInTheDocument();
    expect(approveButton()).toBeDisabled();
  });

  it('shows a stale alert and disables Approve when the trajectory describes another document', () => {
    const props = renderDisclosure({ trajectoryMismatch: true });

    expect(screen.getByTestId('approve-stale')).toBeInTheDocument();
    expect(approveButton()).toBeDisabled();
    fireEvent.click(approveButton());
    expect(props.onApprove).not.toHaveBeenCalled();
  });

  it('keeps a failed simulation distinct from "not simulated" and not approval-ready', () => {
    renderDisclosure({ status: 'failed', trajectory: null, error: new Error('judge collision') });

    expect(screen.getByTestId('approve-simulate-failed')).toHaveTextContent('judge collision');
    expect(screen.queryByTestId('approve-not-simulated')).not.toBeInTheDocument();
    expect(approveButton()).toBeDisabled();
  });

  it('reports the not-simulated candidate and disables Approve', () => {
    renderDisclosure({ status: 'idle', trajectory: null });

    expect(screen.getByTestId('approve-not-simulated')).toBeInTheDocument();
    expect(screen.queryByTestId('approve-simulate-failed')).not.toBeInTheDocument();
    expect(approveButton()).toBeDisabled();
  });

  it('offers a re-run for a stale trajectory', () => {
    const onRun = vi.fn();
    renderDisclosure({ status: 'stale', onRun });

    expect(screen.getByTestId('approve-stale')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Run simulation' }));
    expect(onRun).toHaveBeenCalledTimes(1);
  });

  it('disables Approve, and names why, when no approval write path is wired', () => {
    renderDisclosure({ onApprove: undefined });

    expect(approveButton()).toBeDisabled();
    expect(screen.getByTestId('approve-unavailable')).toHaveTextContent('I-000415');
    expect(screen.getByTestId('approve-simulation-level')).toBeInTheDocument();
  });

  it('names a non-Error, non-string throw instead of swallowing it', () => {
    renderDisclosure({ status: 'failed', trajectory: null, error: { code: 'walk_refused' } });

    expect(screen.getByTestId('approve-simulate-failed')).toHaveTextContent('walk_refused');
  });
});
