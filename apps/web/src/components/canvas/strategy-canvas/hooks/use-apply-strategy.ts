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

/** Render state tagged with the preset that produced it; a target switch must not show it. */
type ScopedApplyState = { presetId: string; state: ApplyRenderState };

export function useApplyStrategy(presetId: string) {
  const client = useNexusClient();
  const queryClient = useQueryClient();
  const [stored, setStored] = useState<ScopedApplyState | null>(null);
  const activePreset = useRef(presetId);
  activePreset.current = presetId;

  // Derived, not cleared in an effect: the mismatch is hidden from the first render after a switch.
  const application = stored?.presetId === presetId ? stored.state : null;

  const apply = useCallback(
    async (approval: { content_hash: string }) => {
      const target = presetId;
      setStored({ presetId: target, state: { kind: 'pending' } });
      try {
        const applied = await client.applyStrategy(target, {
          approval_content_hash: approval.content_hash,
        });
        // The old target's applied query still needs the refresh even after a switch.
        void queryClient.invalidateQueries({ queryKey: queryKeys.strategies.applied(target) });
        if (activePreset.current === target) {
          setStored({ presetId: target, state: { kind: 'applied', applied } });
        }
        return applied;
      } catch (error) {
        if (activePreset.current === target) {
          setStored({
            presetId: target,
            state: {
              kind: 'refused',
              message:
                error instanceof NexusClientError
                  ? applyRefusalMessage(error)
                  : error instanceof Error
                    ? error.message
                    : String(error),
            },
          });
        }
        throw error;
      }
    },
    [client, presetId, queryClient],
  );

  return {
    application,
    apply,
    dismissApplication: useCallback(() => setStored(null), []),
  };
}
