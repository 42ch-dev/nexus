/**
 *
 * `POST /v1/daemon/strategies/{strategy_id}/simulate` is non-mutating but it is
 * a POST, so the result is held as a per-surface snapshot instead of a query:
 * the snapshot records the identity of the exact document it was walked from,
 * and a later content change makes it stale (Approve is then disabled until
 * the creator re-runs). `ir_content_hash` in the trajectory is the server's
 * recomputation, recorded for display only.
 *
 * `revision` and `content_hash` are display fields, not identity, so the client
 * compares the document itself: canonically serialised with sorted object keys
 * (the server's canonical-JSON spirit). Without a candidate there is nothing to
 * compare a snapshot against, so no staleness is claimed.
 *
 * One walk runs at a time (a click while one is pending is a no-op), the
 * identity is taken before the request is issued, and a failed walk keeps the
 * snapshot in hand: only the error is new.
 */
import { useCallback, useMemo, useRef, useState } from 'react';

import type { SimulationTrajectory, WorkflowDocument } from '@42ch/nexus-contracts';

import { useNexusClient } from '@/lib/client-context';

export interface SimulationSnapshot {
  trajectory: SimulationTrajectory;
  /** Canonical identity of the document the trajectory was walked from. */
  identity: string;
}

export type SimulationStatus = 'idle' | 'running' | 'ready' | 'failed' | 'stale';

/** Canonical JSON: object keys sorted, so equal documents serialise identically. */
function canonicalJson(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(',')}]`;
  if (value !== null && typeof value === 'object') {
    const entries = Object.entries(value as Record<string, unknown>)
      .filter(([, entry]) => entry !== undefined)
      .sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0));
    return `{${entries
      .map(([key, entry]) => `${JSON.stringify(key)}:${canonicalJson(entry)}`)
      .join(',')}}`;
  }
  return JSON.stringify(value);
}

function identityOf(doc: WorkflowDocument): string {
  const { revision: _revision, content_hash: _contentHash, ...content } = doc;
  return canonicalJson(content);
}

/** Does the snapshot still describe this document? */
function sameDocument(snapshot: SimulationSnapshot, doc: WorkflowDocument): boolean {
  return identityOf(doc) === snapshot.identity;
}

export interface SimulationState {
  status: SimulationStatus;
  isStale: boolean;
  trajectory: SimulationTrajectory | null;
  /** The refused simulate call, kept apart from "never simulated". */
  error: unknown;
  /**
   * Does the retained snapshot describe this document? The canonical identity comparison the
   * staleness flag uses, exposed for a caller that guards its own display against a moved document.
   */
  describesDocument: (doc: WorkflowDocument) => boolean;
  run: (candidate: WorkflowDocument) => Promise<void>;
  reset: () => void;
}

export function useSimulationTrajectory(
  candidate: WorkflowDocument | undefined,
): SimulationState {
  const client = useNexusClient();
  const [snapshot, setSnapshot] = useState<SimulationSnapshot | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [isRunning, setIsRunning] = useState(false);

  const describesDocument = useCallback(
    (doc: WorkflowDocument) =>
      snapshot !== null && identityOf(doc) === snapshot.identity,
    [snapshot],
  );

  const isStale = useMemo(
    () => (snapshot && candidate ? !sameDocument(snapshot, candidate) : false),
    [candidate, snapshot],
  );

  const inFlight = useRef(false);

  const run = useCallback(
    async (doc: WorkflowDocument) => {
      if (inFlight.current) return;
      inFlight.current = true;
      setIsRunning(true);
      setError(null);
      try {
        const identity = identityOf(doc);
        const trajectory = await client.simulateStrategy(doc.id, { document: doc });
        setSnapshot({ trajectory, identity });
      } catch (caught) {
        setError(caught);
      } finally {
        inFlight.current = false;
        setIsRunning(false);
      }
    },
    [client],
  );

  const reset = useCallback(() => {
    setSnapshot(null);
    setError(null);
  }, []);

  const status: SimulationStatus = isRunning
    ? 'running'
    : error !== null
      ? 'failed'
      : isStale
        ? 'stale'
        : snapshot
          ? 'ready'
          : 'idle';

  return {
    status,
    isStale,
    trajectory: snapshot?.trajectory ?? null,
    error,
    describesDocument,
    run,
    reset,
  };
}
