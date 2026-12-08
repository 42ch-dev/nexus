/**
 * Strategy simulation coverage fixture — presentational acceptance for I-000416.
 *
 * The Studio section mirrors the App's three static-walk markers and the
 * Approve disclosure's Simulation coverage block. The gallery is the visual
 * acceptance surface, but this suite asserts rendered structure only: jsdom
 * does not load Tailwind, so a `.dark` class here would prove nothing about
 * theme-specific color.
 */
import { render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { CanvasSurfacesFixtures } from '@/fixtures/canvas-surfaces-fixtures';

describe('Canvas surfaces — strategy simulation coverage', () => {
  it('renders the explored, collapsed and not-reached markers together', () => {
    render(<CanvasSurfacesFixtures />);

    const variants = screen.getByTestId('canvas-simulation-variants');
    expect(within(variants).getByTestId('canvas-sim-marker-explored')).toHaveTextContent(
      'Explored (static)',
    );
    expect(within(variants).getByTestId('canvas-sim-marker-collapsed')).toHaveTextContent(
      'Collapsed branch (not expanded)',
    );
    expect(within(variants).getByTestId('canvas-sim-marker-not-reached')).toHaveTextContent(
      'Not reached (static)',
    );
  });

  it('renders the approval simulation-coverage disclosure', () => {
    render(<CanvasSurfacesFixtures />);

    const coverage = screen.getByTestId('canvas-sim-approval-coverage');
    expect(coverage).toHaveTextContent('Simulation coverage');
    expect(coverage).toHaveTextContent('Explored closure: 3 nodes');
    expect(coverage).toHaveTextContent(
      'Collapsed alternate-only: 2 nodes (entered one level, not expanded)',
    );
    expect(coverage).toHaveTextContent('pause');
    expect(coverage).toHaveTextContent('recheck');
    expect(coverage).toHaveTextContent('Judge');
    expect(coverage).toHaveTextContent('no model call');
    expect(coverage).toHaveTextContent('declared-class estimate over explored and collapsed nodes');
    expect(coverage).toHaveTextContent('effects beyond a collapsed node are not included');
    expect(coverage).toHaveTextContent('One-level bound');
  });
});
