import {
  Badge,
  Button,
  ConfirmDialog,
  ListStateContainer,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@42ch/nexus-ui';

/** View model for one live agent-host session row; mapped from generated contracts by the caller. */
export interface AgentSessionView {
  id: string;
  shortId: string;
  provider: string;
  stateLabel: string;
  stateTone: 'neutral' | 'running' | 'queued' | 'warning' | 'error';
  model?: string;
}

export interface AgentSessionsCopy {
  loadingLabel: string;
  errorTitle: string;
  retryLabel: string;
  emptyTitle: string;
  emptyHint: string;
  agentColumn: string;
  statusColumn: string;
  modelColumn: string;
  sessionColumn: string;
  defaultModel: string;
  shutdownLabel: string;
  shutdownAriaLabel: (session: AgentSessionView) => string;
  confirmTitle: string;
  confirmDescription: (session: AgentSessionView) => string;
  confirmAction: string;
  cancelLabel: string;
}

export interface AgentSessionsChromeProps {
  status: 'loading' | 'error' | 'empty' | 'ready';
  sessions: readonly AgentSessionView[];
  copy: AgentSessionsCopy;
  confirmingSession?: AgentSessionView | null;
  pendingSessionId?: string | null;
  onRetry: () => void;
  onRequestShutdown: (session: AgentSessionView) => void;
  onConfirmOpenChange: (open: boolean) => void;
  onConfirmShutdown: () => void;
  testIdPrefix?: string;
}

/**
 * Presentational live-session table + shutdown confirmation.
 * Caller owns i18n copy, query state, and the shutdown mutation; no daemon,
 * contract, or router imports so Design Studio can render the same chrome.
 */
export function AgentSessionsChrome({
  status,
  sessions,
  copy,
  confirmingSession = null,
  pendingSessionId = null,
  onRetry,
  onRequestShutdown,
  onConfirmOpenChange,
  onConfirmShutdown,
  testIdPrefix = 'agent-sessions',
}: AgentSessionsChromeProps) {
  return (
    <div data-testid={`${testIdPrefix}-chrome`}>
      <ListStateContainer
        status={status}
        loadingLabel={copy.loadingLabel}
        errorTitle={copy.errorTitle}
        retryLabel={copy.retryLabel}
        retry={onRetry}
        emptyTitle={copy.emptyTitle}
        emptyHint={copy.emptyHint}
      >
        <Table data-testid={`${testIdPrefix}-table`}>
          <TableHeader>
            <TableRow>
              <TableHead>{copy.agentColumn}</TableHead>
              <TableHead>{copy.statusColumn}</TableHead>
              <TableHead>{copy.modelColumn}</TableHead>
              <TableHead>{copy.sessionColumn}</TableHead>
              <TableHead>
                <span className="sr-only">{copy.shutdownLabel}</span>
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {sessions.map((session) => (
              <TableRow
                key={session.id}
                data-testid={`${testIdPrefix}-row-${session.id}`}
              >
                <TableCell className="font-medium">{session.provider}</TableCell>
                <TableCell>
                  <Badge variant={session.stateTone}>{session.stateLabel}</Badge>
                </TableCell>
                <TableCell className="text-gray-900">
                  {session.model ?? copy.defaultModel}
                </TableCell>
                <TableCell>
                  <code
                    className="text-label-12-mono text-gray-900"
                    title={session.id}
                  >
                    {session.shortId}
                  </code>
                </TableCell>
                <TableCell className="text-right">
                  <Button
                    type="button"
                    variant="tertiary"
                    size="small"
                    disabled={pendingSessionId !== null}
                    aria-label={copy.shutdownAriaLabel(session)}
                    data-testid={`${testIdPrefix}-shutdown-${session.id}`}
                    onClick={() => onRequestShutdown(session)}
                  >
                    {copy.shutdownLabel}
                  </Button>
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </ListStateContainer>
      <ConfirmDialog
        open={confirmingSession !== null}
        onOpenChange={onConfirmOpenChange}
        title={copy.confirmTitle}
        description={
          confirmingSession ? copy.confirmDescription(confirmingSession) : undefined
        }
        confirmLabel={copy.confirmAction}
        cancelLabel={copy.cancelLabel}
        destructive
        pending={pendingSessionId !== null}
        onConfirm={onConfirmShutdown}
      />
    </div>
  );
}
