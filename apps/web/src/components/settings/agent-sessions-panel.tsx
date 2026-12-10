import { useId, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { SessionListResponse } from '@42ch/nexus-contracts';
import { RefreshCw } from 'lucide-react';
import { Button, useToast } from '@42ch/nexus-ui';

import {
  useAgentHostSessions,
  useShutdownAgentHostSession,
} from '@/api/queries';
import {
  AgentSessionsChrome,
  type AgentSessionView,
} from '@/components/settings/presentational/agent-sessions-chrome';
import { shortId } from '@/lib/format';
import { NexusClientError } from '@/lib/nexus';

type AgentHostSessionSummary = SessionListResponse['items'][number];

type SessionStateKey =
  | 'created'
  | 'starting'
  | 'ready'
  | 'busy'
  | 'cancelling'
  | 'stopping'
  | 'stopped'
  | 'error_recoverable'
  | 'error_terminal';

const STATE_KEYS: readonly SessionStateKey[] = [
  'created',
  'starting',
  'ready',
  'busy',
  'cancelling',
  'stopping',
  'stopped',
  'error_recoverable',
  'error_terminal',
];

/** Rust Debug states arrive as `Ready` or `Busy(HostOperationId(...))`; JS providers send `Ready`/`Busy`. */
function normalizeStateKey(state: string): SessionStateKey | null {
  const base = state
    .split('(')[0]
    .replace(/([a-z])([A-Z])/g, '$1_$2')
    .toLowerCase();
  return (STATE_KEYS as readonly string[]).includes(base)
    ? (base as SessionStateKey)
    : null;
}

function stateTone(key: SessionStateKey | null): AgentSessionView['stateTone'] {
  switch (key) {
    case 'ready':
      return 'running';
    case 'starting':
    case 'busy':
    case 'cancelling':
      return 'queued';
    case 'error_recoverable':
    case 'error_terminal':
      return 'error';
    default:
      return 'neutral';
  }
}

export function toAgentSessionView(
  session: AgentHostSessionSummary,
  stateLabel: (key: SessionStateKey | 'unknown') => string,
): AgentSessionView {
  const key = normalizeStateKey(session.state);
  return {
    id: session.session_id,
    shortId: shortId(session.session_id),
    provider: session.provider_id,
    stateLabel: stateLabel(key ?? 'unknown'),
    stateTone: stateTone(key),
    model: session.model,
  };
}

export function AgentSessionsPanel() {
  const { t } = useTranslation('settings');
  const headingId = useId();
  const headingRef = useRef<HTMLHeadingElement>(null);
  const { toast } = useToast();
  const sessionsQuery = useAgentHostSessions({ limit: 50 });
  const shutdown = useShutdownAgentHostSession();
  const [confirmingSession, setConfirmingSession] = useState<AgentSessionView | null>(null);

  const stateLabel = useMemo(
    () => (key: SessionStateKey | 'unknown') => t(`agent.sessions.states.${key}`),
    [t],
  );
  const sessions = useMemo(
    () => (sessionsQuery.data?.items ?? []).map((item) => toAgentSessionView(item, stateLabel)),
    [sessionsQuery.data?.items, stateLabel],
  );
  const status = sessionsQuery.isLoading
    ? 'loading'
    : sessionsQuery.isError
      ? 'error'
      : sessions.length === 0
        ? 'empty'
        : 'ready';

  async function handleConfirmShutdown() {
    if (!confirmingSession) return;
    try {
      await shutdown.mutateAsync(confirmingSession.id);
      setConfirmingSession(null);
    } catch (error) {
      if (
        error instanceof NexusClientError &&
        (error.status === 404 || error.code === 'not_found')
      ) {
        setConfirmingSession(null);
        toast({ variant: 'info', title: t('agent.sessions.alreadyGone') });
      }
      // Other failures surface via the mutation's onError toast; keep the dialog open to retry or cancel.
    }
  }

  return (
    <section
      aria-labelledby={headingId}
      className="flex flex-col gap-3 border-t border-gray-alpha-200 pt-4"
      data-testid="settings-agent-sessions"
    >
      <div className="flex items-start justify-between gap-4">
        <div className="flex flex-col gap-1">
          <h4
            id={headingId}
            ref={headingRef}
            tabIndex={-1}
            className="text-heading-16 font-heading text-gray-1000"
          >
            {t('agent.sessions.title')}
          </h4>
          <p className="text-copy-14 text-gray-900">{t('agent.sessions.helper')}</p>
        </div>
        <Button
          type="button"
          variant="tertiary"
          size="small"
          onClick={() => void sessionsQuery.refetch()}
          disabled={sessionsQuery.isFetching}
          aria-label={t('agent.sessions.refreshAria')}
        >
          <RefreshCw
            className={`h-4 w-4 ${sessionsQuery.isFetching ? 'animate-spin' : ''}`}
            aria-hidden
          />
          {t('agent.sessions.refresh')}
        </Button>
      </div>
      <AgentSessionsChrome
        status={status}
        sessions={sessions}
        fallbackFocusRef={headingRef}
        pendingSessionId={shutdown.isPending ? (shutdown.variables ?? null) : null}
        confirmingSession={confirmingSession}
        onRetry={() => void sessionsQuery.refetch()}
        onRequestShutdown={setConfirmingSession}
        onConfirmOpenChange={(open) => {
          if (!open) setConfirmingSession(null);
        }}
        onConfirmShutdown={() => void handleConfirmShutdown()}
        copy={{
          loadingLabel: t('agent.sessions.loading'),
          errorTitle: t('agent.sessions.loadError'),
          retryLabel: t('agent.sessions.retry'),
          emptyTitle: t('agent.sessions.emptyTitle'),
          emptyHint: t('agent.sessions.emptyHint'),
          agentColumn: t('agent.sessions.agentColumn'),
          statusColumn: t('agent.sessions.statusColumn'),
          modelColumn: t('agent.sessions.modelColumn'),
          sessionColumn: t('agent.sessions.sessionColumn'),
          defaultModel: t('agent.sessions.defaultModel'),
          shutdownLabel: t('agent.sessions.shutdown'),
          shutdownAriaLabel: (session) =>
            t('agent.sessions.shutdownAria', { agent: session.provider }),
          confirmTitle: t('agent.sessions.confirmTitle'),
          confirmDescription: (session) =>
            t('agent.sessions.confirmBody', {
              agent: session.provider,
              sessionId: session.shortId,
            }),
          confirmAction: t('agent.sessions.confirmAction'),
          cancelLabel: t('agent.sessions.cancel'),
        }}
      />
    </section>
  );
}
