import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { AgentSessionsFixtures } from '@/fixtures/agent-sessions-fixtures';

describe('AgentSessionsFixtures', () => {
  it('renders empty, loaded, and error gallery states with working retry', () => {
    render(<AgentSessionsFixtures />);

    expect(
      within(screen.getByTestId('agent-sessions-fixture-empty')).getByText(
        'No live sessions',
      ),
    ).toBeInTheDocument();

    const loaded = screen.getByTestId('agent-sessions-fixture-loaded');
    expect(within(loaded).getByText('codex')).toBeInTheDocument();
    expect(within(loaded).getByText('claude-native')).toBeInTheDocument();
    expect(within(loaded).getByText('Default')).toBeInTheDocument();
    expect(within(loaded).getByText('Needs attention')).toBeInTheDocument();

    const errorCard = screen.getByTestId('agent-sessions-fixture-error');
    expect(within(errorCard).getByRole('alert')).toHaveTextContent(
      /Could not load live sessions/i,
    );
    fireEvent.click(within(errorCard).getByRole('button', { name: 'Try again' }));
    expect(errorCard).toHaveTextContent('retries clicked: 1');
  });

  it('opens the destructive shutdown confirmation and removes the session on confirm', async () => {
    render(<AgentSessionsFixtures />);

    const card = screen.getByTestId('agent-sessions-fixture-confirmation');
    fireEvent.click(
      within(card).getByRole('button', { name: 'Shut down session for codex' }),
    );

    const dialog = screen.getByRole('dialog', { name: 'Shut down session?' });
    expect(dialog).toHaveTextContent('codex');
    fireEvent.click(within(dialog).getByRole('button', { name: 'Shut down' }));

    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(within(card).getByText('No live sessions')).toBeInTheDocument();
  });
});
