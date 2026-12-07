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
 * Render state is kept per preset so a switch shows nothing new. Ownership lives
 * in `latestRequest`, not in the visible rows: dismissing feedback clears the
 * display only, never the identity of the newest request, so an older response
 * can never be mistaken for it. A settled row is a confirmation for the visit
 * that produced it, never authoritative status: leaving the target and coming
 * back does not re-present a result that may have changed out of band.
 * A second apply for the same target and approval that already has a request in
 * flight reuses it: the duplicate never reaches the daemon, so its
 * `already_applied` refusal can never replace the real success both callers are
 * waiting on. A different approval is a genuinely new request, keeps its own
 * identity and is subject to the newest-wins guard.
 */
type TargetRow = { visit: number; state: ApplyRenderState };

export function useApplyStrategy(presetId: string) {
  const client = useNexusClient();
  const queryClient = useQueryClient();
  const [rows, setRows] = useState<Map<string, TargetRow>>(() => new Map());
  const latestRequest = useRef(new Map<string, number>());
  const inFlight = useRef(
    new Map<string, Map<string, { requestId: number; promise: Promise<AppliedStrategy> }>>(),
  );
  const visits = useRef(new Map<string, number>());
  const renderedPreset = useRef<string | null>(null);
  const requestCounter = useRef(0);

  // A preset gets a new visit each time it becomes the rendered target; a settled
  // row stamped with an earlier visit is a stale confirmation, not a status.
  if (renderedPreset.current !== presetId) {
    renderedPreset.current = presetId;
    visits.current.set(presetId, (visits.current.get(presetId) ?? 0) + 1);
  }

  const row = rows.get(presetId);
  const application =
    row === undefined ||
    (row.state.kind !== 'pending' && row.visit !== (visits.current.get(presetId) ?? 0))
      ? null
      : row.state;

  const writeIfLatest = useCallback(
    (target: string, requestId: number, state: ApplyRenderState) => {
      // Only the target's newest request may settle its row, present or dismissed.
      if (latestRequest.current.get(target) !== requestId) return;
      setRows((prev) =>
        new Map(prev).set(target, { visit: visits.current.get(target) ?? 0, state }),
      );
    },
    [],
  );

  const apply = useCallback(
    (approval: { content_hash: string }): Promise<AppliedStrategy> => {
      const target = presetId;
      const { content_hash: contentHash } = approval;
      const pending = inFlight.current.get(target)?.get(contentHash);
      if (pending !== undefined) {
        // A re-apply after dismissal must look like the request it is: pending
        // again, and the owner again, without sending a duplicate to the daemon.
        latestRequest.current.set(target, pending.requestId);
        setRows((prev) =>
          new Map(prev).set(target, {
            visit: visits.current.get(target) ?? 0,
            state: { kind: 'pending' },
          }),
        );
        return pending.promise;
      }

      const requestId = ++requestCounter.current;
      latestRequest.current.set(target, requestId);
      setRows((prev) =>
        new Map(prev).set(target, {
          visit: visits.current.get(target) ?? 0,
          state: { kind: 'pending' },
        }),
      );

      const request = (async () => {
        try {
          const applied = await client.applyStrategy(target, {
            approval_content_hash: contentHash,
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

      const byHash = inFlight.current.get(target) ?? new Map();
      byHash.set(contentHash, { requestId, promise: request });
      inFlight.current.set(target, byHash);
      void request
        .finally(() => {
          if (inFlight.current.get(target)?.get(contentHash)?.promise === request) {
            inFlight.current.get(target)?.delete(contentHash);
          }
        })
        .catch(() => {});
      return request;
    },
    [client, presetId, queryClient, writeIfLatest],
  );

  const dismissApplication = useCallback(() => {
    setRows((prev) => {
      if (!prev.has(presetId)) return prev;
      const next = new Map(prev);
      next.delete(presetId);
      return next;
    });
  }, [presetId]);

  return { application, apply, dismissApplication };
}
