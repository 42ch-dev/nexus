/**
 *
 * `POST /v1/daemon/strategies/{id}/apply` installs one already-approved
 * snapshot as the strategy's running identity. The body names the approval by
 * its content hash only, so a rollback is the same call aimed at a superseded
 * approval's hash — there is no second mechanism.
 *
 * Every refusal carries its typed `reason` in `details`; each named reason has
 * its own recovery copy, and an unnamed one keeps the envelope's human message.
 * Nothing auto-retries; the applied identity comes from the response, never a reload.
 */
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';

import type { StrategyAppliedStatus } from '@42ch/nexus-contracts';

import { useNexusClient } from '@/lib/client-context';
import { i18n } from '@/lib/i18n/config';
import { NexusClientError, type NexusClient } from '@/lib/nexus';
import { queryKeys } from '@/lib/nexus/query-keys';

/** One immutable apply row, as the wire returns it. */
export type AppliedStrategy = NonNullable<StrategyAppliedStatus['current_apply']>;

/** Translation identity for a named refusal; the rendering component resolves it. */
export interface RefusalCopy {
  key: string;
  params?: Record<string, unknown>;
}

export type ApplyRenderState =
  | { kind: 'pending' }
  | { kind: 'applied'; applied: AppliedStrategy }
  | { kind: 'refused'; message: string; copy: RefusalCopy | null };

/** Translation identity for a named apply refusal; null when only the human message exists. */
export function applyRefusalCopy(error: NexusClientError): RefusalCopy | null {
  const details = (error.details ?? {}) as Record<string, unknown>;
  const str = (value: unknown) => (typeof value === 'string' ? value : '');
  switch (details.reason) {
    case 'already_applied':
      return { key: 'strategy.apply.refusal.alreadyApplied' };
    case 'approval_hash_changed':
      return { key: 'strategy.apply.refusal.hashChanged' };
    case 'approval_not_found':
      return { key: 'strategy.apply.refusal.approvalNotFound' };
    case 'approval_strategy_mismatch':
      return { key: 'strategy.apply.refusal.approvalStrategyMismatch' };
    case 'strategy_not_user_preset':
      return { key: 'strategy.apply.refusal.notUserPreset' };
    case 'strategy_has_no_schedule':
      return { key: 'strategy.apply.refusal.noSchedule' };
    case 'document_unbuildable':
      return { key: 'strategy.apply.refusal.documentUnbuildable' };
    case 'pin_changed':
      return {
        key: 'strategy.apply.refusal.pinChanged',
        params: {
          id: str(details.package_id),
          version: str(details.package_version),
          recorded: str(details.recorded_content_hash),
          current: str(details.scanned_content_hash),
        },
      };
    case 'pin_unavailable':
      return {
        key: 'strategy.apply.refusal.pinUnavailable',
        params: {
          id: str(details.package_id),
          version: str(details.package_version),
        },
      };
    case 'approval_pins_unverifiable': {
      // The core prefixes a registry read failure with `pattern registry `;
      // package ids in an invalid-record detail may also contain "registry",
      // so a broad keyword match would misroute that case.
      const detail = str(details.pin_detail);
      if (detail.startsWith('pattern registry ')) {
        // The detail carries an absolute patterns path and a raw OS error; the
        // locale label already names the registry, so neither belongs in the UI.
        return { key: 'strategy.apply.refusal.pinsRegistryUnreadable' };
      }
      return {
        key: 'strategy.apply.refusal.pinsRecordInvalid',
        // Keep the diagnosis, but never leak a filesystem path into the UI.
        params: {
          detail: detail.replace(/(?:[A-Za-z]:\\|\/)[^\s,;:)\]}]+/g, '[path]'),
        },
      };
    }
    default:
      return null;
  }
}

/** Recovery copy for a named apply refusal; an unnamed one keeps the human message. */
export function applyRefusalMessage(error: NexusClientError): string {
  const copy = applyRefusalCopy(error);
  if (copy) return i18n.t(copy.key, { ns: 'canvas', ...copy.params });
  const details = (error.details ?? {}) as Record<string, unknown>;
  const message = details.message;
  return typeof message === 'string' && message !== '' ? message : error.message;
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
type InFlightRequest = {
  client: NexusClient;
  requestId: number;
  promise?: Promise<AppliedStrategy>;
};
type VisitState = { presetId: string; visits: Map<string, number> };

export interface UseApplyStrategyResult {
  application: ApplyRenderState | null;
  apply: (approval: { content_hash: string }) => Promise<AppliedStrategy>;
  dismissApplication: () => void;
}

/** Layout effects keep the async mirror current at commit; SSR falls back to an effect. */
const useCommitEffect = typeof window === 'undefined' ? useEffect : useLayoutEffect;

export function useApplyStrategy(presetId: string): UseApplyStrategyResult {
  const client = useNexusClient();
  const queryClient = useQueryClient();
  const [rows, setRows] = useState<Map<string, TargetRow>>(() => new Map());
  const [visitState, setVisitState] = useState<VisitState>(() => ({
    presetId: '',
    visits: new Map(),
  }));
  const visitsRef = useRef(visitState.visits);
  const activeClient = useRef(client);
  const latestRequest = useRef(new Map<string, number>());
  const inFlight = useRef(new Map<string, Map<string, InFlightRequest>>());
  const requestCounter = useRef(0);

  // Rendering the first time for a preset advances its visit synchronously, before
  // commit; React discards that render, so an aborted render changes nothing.
  if (visitState.presetId !== presetId) {
    setVisitState((prev) => {
      const visits = new Map(prev.visits);
      visits.set(presetId, (visits.get(presetId) ?? 0) + 1);
      return { presetId, visits };
    });
  }

  // The async read mirror is written at commit, never during render: a request
  // settling right after the return commit already sees the new visit.
  useCommitEffect(() => {
    visitsRef.current = visitState.visits;
  }, [visitState]);

  // A new client identity (auth epoch or config) owns a different daemon session:
  // discard every old request's ownership, coalescing slot and confirmation before
  // any new apply can run on the new client.
  useCommitEffect(() => {
    if (activeClient.current === client) return;
    activeClient.current = client;
    latestRequest.current = new Map();
    inFlight.current = new Map();
    setRows(new Map());
  }, [client]);

  const row = rows.get(presetId);
  const application =
    row === undefined
      ? null
      : row.state.kind === 'pending' ||
          row.visit === (visitState.visits.get(presetId) ?? 0)
        ? row.state
        : null;

  const writeIfLatest = useCallback(
    (target: string, owner: NexusClient, requestId: number, state: ApplyRenderState) => {
      // A request from a superseded client may resolve its caller, never this row.
      if (activeClient.current !== owner) return;
      // Only the target's newest request may settle its row, present or dismissed.
      if (latestRequest.current.get(target) !== requestId) return;
      // Captured before enqueueing the write; the updater stays free of ref reads.
      const visit = visitsRef.current.get(target) ?? 0;
      setRows((prev) => new Map(prev).set(target, { visit, state }));
    },
    [],
  );

  const apply = useCallback(
    (approval: { content_hash: string }): Promise<AppliedStrategy> => {
      const target = presetId;
      const { content_hash: contentHash } = approval;
      const byHash = inFlight.current.get(target);
      const pending = byHash?.get(contentHash);
      if (pending?.client === client && pending.promise !== undefined) {
        // A re-apply after dismissal must look like the request it is: pending
        // again, and the owner again, without sending a duplicate to the daemon.
        latestRequest.current.set(target, pending.requestId);
        const visit = visitsRef.current.get(target) ?? 0;
        setRows((prev) =>
          new Map(prev).set(target, { visit, state: { kind: 'pending' } }),
        );
        return pending.promise;
      }

      const requestId = ++requestCounter.current;
      latestRequest.current.set(target, requestId);
      const visit = visitsRef.current.get(target) ?? 0;
      setRows((prev) => new Map(prev).set(target, { visit, state: { kind: 'pending' } }));

      const store = byHash ?? new Map<string, InFlightRequest>();
      const entry: InFlightRequest = { client, requestId };
      store.set(contentHash, entry);
      inFlight.current.set(target, store);

      const request = (async () => {
        try {
          const applied = await client.applyStrategy(target, {
            approval_content_hash: contentHash,
          });
          // The applied query belongs to the target, so it refreshes even after a switch.
          void queryClient.invalidateQueries({ queryKey: queryKeys.strategies.applied(target) });
          writeIfLatest(target, client, requestId, { kind: 'applied', applied });
          return applied;
        } catch (error) {
          if (error instanceof NexusClientError) {
            const details = (error.details ?? {}) as Record<string, unknown>;
            // The refusal names an approval this client's list could not have
            // known about; the stale reads must recover on their own.
            if (
              details.reason === 'approval_not_found' ||
              details.reason === 'approval_strategy_mismatch' ||
              details.reason === 'already_applied'
            ) {
              void queryClient.invalidateQueries({
                queryKey: queryKeys.strategies.approvals(target),
              });
              void queryClient.invalidateQueries({
                queryKey: queryKeys.strategies.applied(target),
              });
            }
            writeIfLatest(target, client, requestId, {
              kind: 'refused',
              message: applyRefusalMessage(error),
              copy: applyRefusalCopy(error),
            });
          } else {
            writeIfLatest(target, client, requestId, {
              kind: 'refused',
              message: error instanceof Error ? error.message : String(error),
              copy: null,
            });
          }
          throw error;
        } finally {
          // Cleanup belongs to the operation itself, so the returned promise can
          // never settle while a settled entry is still discoverable.
          if (store.get(contentHash) === entry) store.delete(contentHash);
          if (store.size === 0 && inFlight.current.get(target) === store) {
            inFlight.current.delete(target);
          }
        }
      })();
      entry.promise = request;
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
