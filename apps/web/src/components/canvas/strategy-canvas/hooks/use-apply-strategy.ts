/**
 *
 * `POST /v1/daemon/strategies/{id}/apply` installs one already-approved
 * snapshot as the strategy's running identity. The body names the approval by
 * its content hash only, so a rollback is the same call aimed at a superseded
 * approval's hash — there is no second mechanism.
 *
 * Every refusal carries its typed `reason` in `details`: the code itself is the
 * message, so `already_applied` never renders as a generic failure. Nothing
 * auto-retries; the applied identity comes from the response, never a reload.
 */
import { useCallback, useRef, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';

import type { StrategyAppliedStatus } from '@42ch/nexus-contracts';

import { useNexusClient } from '@/lib/client-context';
import { NexusClientError } from '@/lib/nexus';
import { queryKeys } from '@/lib/nexus/query-keys';

/** One immutable apply row, as the wire returns it. */
export type AppliedStrategy = NonNullable<StrategyAppliedStatus['current_apply']>;

export type ApplyRenderState =
  | { kind: 'pending' }
  | { kind: 'applied'; applied: AppliedStrategy }
  | { kind: 'refused'; message: string };

/** The refusal's own code; only an untyped failure falls back to its message. */
export function applyRefusalMessage(error: NexusClientError): string {
  const details = (error.details ?? {}) as Record<string, unknown>;
  const reason = details.reason;
  return typeof reason === 'string' && reason !== '' ? reason : error.message;
}

/**
 * Render state is kept per preset so a switch shows nothing new and a returning
 * target sees its real outcome. Ownership lives in `latestRequest`, not in the
 * visible rows: dismissing feedback clears the display only, never the identity
 * of the newest request, so an older response can never be mistaken for it.
 * A second apply for a target that already has a request in flight reuses it:
 * the duplicate never reaches the daemon, so its `already_applied` refusal can
 * never replace the real success both callers are waiting on.
 */
export function useApplyStrategy(presetId: string) {
  const client = useNexusClient();
  const queryClient = useQueryClient();
  const [states, setStates] = useState<Record<string, ApplyRenderState>>({});
  const latestRequest = useRef<Record<string, number>>({});
  const inFlight = useRef<Record<string, Promise<AppliedStrategy>>>({});
  const requestCounter = useRef(0);

  // Derived per target, not cleared in an effect: another preset's row can never render here.
  const application = states[presetId] ?? null;

  const writeIfLatest = useCallback(
    (target: string, requestId: number, state: ApplyRenderState) => {
      // Only the target's newest request may settle its row, present or dismissed.
      if (latestRequest.current[target] !== requestId) return;
      setStates((prev) => ({ ...prev, [target]: state }));
    },
    [],
  );

  const apply = useCallback(
    (approval: { content_hash: string }): Promise<AppliedStrategy> => {
      const target = presetId;
      const pending = inFlight.current[target];
      if (pending !== undefined) return pending;

      const requestId = ++requestCounter.current;
      latestRequest.current[target] = requestId;
      setStates((prev) => ({ ...prev, [target]: { kind: 'pending' } }));

      const request = (async () => {
        try {
          const applied = await client.applyStrategy(target, {
            approval_content_hash: approval.content_hash,
          });
          // The applied query belongs to the target, so it refreshes even after a switch.
          void queryClient.invalidateQueries({ queryKey: queryKeys.strategies.applied(target) });
          writeIfLatest(target, requestId, { kind: 'applied', applied });
          return applied;
        } catch (error) {
          writeIfLatest(target, requestId, {
            kind: 'refused',
            message:
              error instanceof NexusClientError
                ? applyRefusalMessage(error)
                : error instanceof Error
                  ? error.message
                  : String(error),
          });
          throw error;
        }
      })();

      inFlight.current[target] = request;
      void request
        .finally(() => {
          if (inFlight.current[target] === request) delete inFlight.current[target];
        })
        .catch(() => {});
      return request;
    },
    [client, presetId, queryClient, writeIfLatest],
  );

  const dismissApplication = useCallback(() => {
    setStates((prev) => {
      if (!(presetId in prev)) return prev;
      const next = { ...prev };
      delete next[presetId];
      return next;
    });
  }, [presetId]);

  return { application, apply, dismissApplication };
}
