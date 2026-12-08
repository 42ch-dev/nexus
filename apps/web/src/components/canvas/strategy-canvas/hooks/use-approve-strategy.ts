/**
 *
 * `POST /v1/daemon/strategies/{id}/approve` freezes the simulated candidate
 * into an immutable snapshot — it does not publish, apply, schedule or
 * execute. The real route replaces the disabled fallback ONLY on the compose
 * path; the flag-off surface keeps the shipped reason-bearing disabled
 * disclosure (T7).
 *
 * Every refusal keeps its named recovery copy instead of a generic error:
 * `slot_unbound` names the slot and pattern, `pin_changed` names both hashes,
 * `strategy_already_approved` (409) names the snapshot that already froze the
 * content. Nothing auto-retries.
 */
import { useCallback, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';

import type { ApprovedStrategySnapshot, SimulationTrajectory } from '@42ch/nexus-contracts';

import { useNexusClient } from '@/lib/client-context';
import { i18n } from '@/lib/i18n/config';
import { NexusClientError } from '@/lib/nexus';
import { queryKeys } from '@/lib/nexus/query-keys';

/** Translation identity for a named refusal; the rendering component resolves it. */
export interface RefusalCopy {
  key: string;
  params?: Record<string, unknown>;
}

export type ApproveRenderState =
  | { kind: 'pending' }
  | { kind: 'approved'; snapshot: ApprovedStrategySnapshot }
  | { kind: 'refused'; message: string; copy: RefusalCopy | null };

/** Translation identity for a named approval refusal; null keeps the wire message. */
export function approveRefusalCopy(error: NexusClientError): RefusalCopy | null {
  const details = (error.details ?? {}) as Record<string, unknown>;
  const str = (value: unknown) => (typeof value === 'string' ? value : '');
  // Repeat approve of the same content: 409 names the snapshot that already
  // froze it. The primary recovery is a new candidate revision; retrying the
  // existing snapshot is the conditional path for a restored pin failure.
  if (error.status === 409 && error.code === 'strategy_already_approved') {
    const approvalId = str(details.approval_id);
    return approvalId === ''
      ? null
      : { key: 'strategy.approve.alreadyApproved', params: { approvalId } };
  }
  switch (details.reason) {
    case 'slot_unbound':
      return {
        key: 'strategy.approve.slotUnbound',
        params: { slot: str(details.slot), pattern: str(details.package_id) },
      };
    case 'pin_changed':
      return {
        key: 'strategy.approve.pinChanged',
        params: {
          id: str(details.package_id),
          version: str(details.package_version),
          recorded: str(details.recorded_content_hash),
          current: str(details.scanned_content_hash),
        },
      };
    default:
      return null;
  }
}

/** UI copy for a named refusal; unknown shapes fall back to the wire message. */
export function approveRefusalMessage(error: NexusClientError): string {
  const copy = approveRefusalCopy(error);
  return copy ? i18n.t(copy.key, { ns: 'canvas', ...copy.params }) : error.message;
}

export function useApproveStrategy(presetId: string) {
  const client = useNexusClient();
  const queryClient = useQueryClient();
  const [state, setState] = useState<ApproveRenderState | null>(null);

  const approve = useCallback(
    async (args: { baseRevision: number; trajectory: SimulationTrajectory | null }) => {
      setState({ kind: 'pending' });
      try {
        const snapshot = await client.approveStrategy(presetId, {
          base_revision: args.baseRevision,
          trajectory: args.trajectory,
        });
        setState({ kind: 'approved', snapshot });
        void queryClient.invalidateQueries({ queryKey: queryKeys.strategies.applied(presetId) });
        void queryClient.invalidateQueries({ queryKey: queryKeys.strategies.approvals(presetId) });
        return snapshot;
      } catch (error) {
        if (error instanceof NexusClientError) {
          if (error.status === 409 && error.code === 'strategy_already_approved') {
            // The 409 proves a snapshot exists that these reads may not list yet;
            // the recovery copy sends the user to apply it.
            void queryClient.invalidateQueries({
              queryKey: queryKeys.strategies.approvals(presetId),
            });
            void queryClient.invalidateQueries({
              queryKey: queryKeys.strategies.applied(presetId),
            });
          }
          const named =
            error.status === 422 ||
            (error.status === 409 && error.code === 'strategy_already_approved');
          setState({
            kind: 'refused',
            message: named ? approveRefusalMessage(error) : error.message,
            copy: named ? approveRefusalCopy(error) : null,
          });
        } else {
          setState({
            kind: 'refused',
            message: error instanceof Error ? error.message : String(error),
            copy: null,
          });
        }
        throw error;
      }
    },
    [client, presetId, queryClient],
  );

  return { approval: state, approve, dismissApproval: useCallback(() => setState(null), []) };
}
