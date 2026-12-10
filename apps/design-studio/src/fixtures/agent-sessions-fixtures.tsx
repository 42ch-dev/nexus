import { useState, type ReactNode } from 'react';

import {
  AgentSessionsChrome,
  type AgentSessionView,
  type AgentSessionsCopy,
} from '@web-settings/agent-sessions-chrome';

const COPY: AgentSessionsCopy = {
  loadingLabel: 'Loading sessions…',
  errorTitle: 'Could not load live sessions. Check that the local service is running, then try again.',
  retryLabel: 'Try again',
  emptyTitle: 'No live sessions',
  emptyHint: 'Sessions started by your creative work will appear here.',
  agentColumn: 'Agent',
  statusColumn: 'Status',
  modelColumn: 'Model',
  sessionColumn: 'Session',
  defaultModel: 'Default',
  shutdownLabel: 'Shut down',
  shutdownAriaLabel: (session) => `Shut down session for ${session.provider}`,
  confirmTitle: 'Shut down session?',
  confirmDescription: (session) =>
    `This stops the session for ${session.provider} (${session.shortId}) and cancels any task running in it.`,
  confirmAction: 'Shut down',
  cancelLabel: 'Cancel',
};

const SAMPLE_SESSIONS: readonly AgentSessionView[] = [
  {
    id: '3f6c2a90-9d2b-4c5e-8a11-7c9e0b1d2e3f',
    shortId: '3f6c2a90…2e3f',
    provider: 'codex',
    stateLabel: 'Ready',
    stateTone: 'running',
    model: 'gpt-5.2-codex',
  },
  {
    id: 'b81e4d20-1a2c-4f6b-9e3d-5c7a9b0d1e2f',
    shortId: 'b81e4d20…1e2f',
    provider: 'claude-native',
    stateLabel: 'Busy',
    stateTone: 'queued',
  },
  {
    id: '0a1b2c3d-4e5f-4a6b-8c9d-0e1f2a3b4c5d',
    shortId: '0a1b2c3d…4c5d',
    provider: 'dsh-native',
    stateLabel: 'Needs attention',
    stateTone: 'error',
    model: 'deepseek-v3.2',
  },
];

function FixtureCard({
  title,
  description,
  testId,
  children,
}: {
  title: string;
  description: string;
  testId: string;
  children: ReactNode;
}) {
  return (
    <div
      className="rounded-card border border-gray-alpha-200 bg-background-100 p-4"
      data-testid={testId}
    >
      <h4 className="text-heading-16 font-heading text-gray-1000 mb-1">{title}</h4>
      <p className="text-copy-13 text-gray-700 mb-4">{description}</p>
      <div className="bg-background-200 rounded-card p-6">{children}</div>
    </div>
  );
}

function ConfirmationFixture() {
  const [sessions, setSessions] = useState<readonly AgentSessionView[]>([
    SAMPLE_SESSIONS[0],
  ]);
  const [confirming, setConfirming] = useState<AgentSessionView | null>(null);

  function confirmShutdown() {
    if (!confirming) return;
    setSessions((prev) => prev.filter((row) => row.id !== confirming.id));
    setConfirming(null);
  }

  return (
    <AgentSessionsChrome
      status={sessions.length === 0 ? 'empty' : 'ready'}
      sessions={sessions}
      copy={COPY}
      confirmingSession={confirming}
      onRetry={() => undefined}
      onRequestShutdown={setConfirming}
      onConfirmOpenChange={(open) => {
        if (!open) setConfirming(null);
      }}
      onConfirmShutdown={confirmShutdown}
    />
  );
}

/**
 * Studio gallery for the Settings live-session list (`@web-settings/agent-sessions-chrome`):
 * empty, loaded, error, and interactive shutdown-confirmation states.
 */
export function AgentSessionsFixtures() {
  const [retryCount, setRetryCount] = useState(0);

  return (
    <div className="space-y-6" data-testid="agent-sessions-fixtures">
      <FixtureCard
        title="Empty"
        description="No live sessions — empty-state title and first-action hint."
        testId="agent-sessions-fixture-empty"
      >
        <AgentSessionsChrome
          status="empty"
          sessions={[]}
          copy={COPY}
          onRetry={() => undefined}
          onRequestShutdown={() => undefined}
          onConfirmOpenChange={() => undefined}
          onConfirmShutdown={() => undefined}
        />
      </FixtureCard>

      <FixtureCard
        title="Loaded"
        description="Live sessions across providers with Ready, Busy, and Needs attention badges; missing model falls back to Default."
        testId="agent-sessions-fixture-loaded"
      >
        <AgentSessionsChrome
          status="ready"
          sessions={SAMPLE_SESSIONS}
          copy={COPY}
          onRetry={() => undefined}
          onRequestShutdown={() => undefined}
          onConfirmOpenChange={() => undefined}
          onConfirmShutdown={() => undefined}
        />
      </FixtureCard>

      <FixtureCard
        title="Error"
        description={`Load failure with a recoverable retry action (retries clicked: ${retryCount}).`}
        testId="agent-sessions-fixture-error"
      >
        <AgentSessionsChrome
          status="error"
          sessions={[]}
          copy={COPY}
          onRetry={() => setRetryCount((count) => count + 1)}
          onRequestShutdown={() => undefined}
          onConfirmOpenChange={() => undefined}
          onConfirmShutdown={() => undefined}
        />
      </FixtureCard>

      <FixtureCard
        title="Shutdown confirmation"
        description="Choose Shut down on the session row to open the destructive ConfirmDialog; confirming closes the dialog and removes the session."
        testId="agent-sessions-fixture-confirmation"
      >
        <ConfirmationFixture />
      </FixtureCard>
    </div>
  );
}
