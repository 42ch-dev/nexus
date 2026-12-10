import { useEffect, useRef, type RefObject } from 'react';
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
  /** Focus target after a confirmed shutdown removes the initiating row. */
  fallbackFocusRef?: RefObject<HTMLElement | null>;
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
  fallbackFocusRef,
  onRetry,
  onRequestShutdown,
  onConfirmOpenChange,
  onConfirmShutdown,
  testIdPrefix = 'agent-sessions',
}: AgentSessionsChromeProps) {
  const rowActionRefs = useRef(new Map<string, HTMLButtonElement>());
  const cancelFocusIdRef = useRef<string | null>(null);
  const wasConfirmingRef = useRef(false);

  useEffect(() => {
    if (confirmingSession) {
      wasConfirmingRef.current = true;
      return;
    }
    if (!wasConfirmingRef.current) return;
    wasConfirmingRef.current = false;
    const cancelId = cancelFocusIdRef.current;
    cancelFocusIdRef.current = null;
    const target =
      (cancelId ? rowActionRefs.current.get(cancelId) : undefined) ??
      fallbackFocusRef?.current;
    target?.focus();
  }, [confirmingSession, fallbackFocusRef]);

  function handleOpenChange(open: boolean) {
    if (!open) cancelFocusIdRef.current = confirmingSession?.id ?? null;
    onConfirmOpenChange(open);
  }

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
                    ref={(el) => {
                      if (el) rowActionRefs.current.set(session.id, el);
                      else rowActionRefs.current.delete(session.id);
                    }}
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
        onOpenChange={handleOpenChange}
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
