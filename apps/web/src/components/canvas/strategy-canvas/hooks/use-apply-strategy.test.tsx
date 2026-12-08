import { afterEach, describe, expect, it, vi } from 'vitest';
import { act, renderHook, waitFor } from '@testing-library/react';
import { useLayoutEffect, type ReactNode } from 'react';
import { flushSync } from 'react-dom';
import { createRoot } from 'react-dom/client';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';

import type { StrategyAppliedStatus, StrategyApprovals } from '@42ch/nexus-contracts';

import { NexusClientError } from '@/lib/nexus';
import {
  useApplyStrategy,
  type AppliedStrategy,
  type UseApplyStrategyResult,
} from './use-apply-strategy';
import { useStrategyApplied } from './use-strategy-applied';
import { useStrategyApprovals } from './use-strategy-approvals';

const clientBox = vi.hoisted(() => {
  const applyStrategy = vi.fn();
  const listStrategyApprovals = vi.fn();
  const getStrategyApplied = vi.fn();
  const client = { applyStrategy, listStrategyApprovals, getStrategyApplied };
  return {
    applyStrategy,
    listStrategyApprovals,
    getStrategyApplied,
    client,
    current: client,
  };
});

vi.mock('@/lib/client-context', () => ({
  useNexusClient: () => clientBox.current,
}));

const { applyStrategy } = clientBox;

const ALREADY_APPLIED_COPY =
  'This approval is already the applied identity. Refresh or recheck the applied document, or open the compose/approval view to choose another valid snapshot.';

afterEach(() => {
  clientBox.current = clientBox.client;
});

function withResolvers<T>(): {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason: unknown) => void;
} {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function appliedRow(applyId: string): AppliedStrategy {
  return {
    apply_id: applyId,
    approval_id: 'apr_00000000-0000-4000-8000-000000000001',
    content_hash: 'f'.repeat(64),
    applied_at: '2026-11-14T00:00:00Z',
    supersedes_apply_id: null,
  };
}

function approvalRow(approvalId: string): StrategyApprovals['items'][number] {
  return {
    approval_id: approvalId,
    content_hash: 'hash-3',
    candidate_revision: 3,
    approved_at: '2026-11-13T00:00:00Z',
  };
}

function appliedStatus(overrides: Partial<StrategyAppliedStatus> = {}): StrategyAppliedStatus {
  return {
    current_apply: null,
    newest_approval: null,
    applied_document: null,
    applied_document_refusal: null,
    ...overrides,
  };
}

function wrapper({ children }: { children: ReactNode }) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>;
}

/**
 * Measures the instant right after the return commit: the hook's own layout
 * effect (declared first) has synced its visit, then this one resolves the
 * pending request — before paint and before any passive effect.
 */
function CommitProbe({
  presetId,
  onCommit,
  sink,
}: {
  presetId: string;
  onCommit: () => void;
  sink: { current: UseApplyStrategyResult | null };
}) {
  sink.current = useApplyStrategy(presetId);
  useLayoutEffect(() => {
    onCommit();
  });
  return null;
}

/**
 * Drives apply → switch away → return with manual commits, so the settlement
 * microtask is drained *before* passive effects flush. That is the one ordering
 * where an effect-based visit advance would stamp the row with the previous
 * visit; RTL's `act` normally hides it by flushing passive effects first.
 */
async function driveReturnCommit(settle: () => void): Promise<UseApplyStrategyResult> {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);

  const sink: { current: UseApplyStrategyResult | null } = { current: null };
  let armed = false;
  let signalCommit: (() => void) | null = null;
  const onCommit = () => {
    if (!armed) return;
    armed = false;
    signalCommit?.();
    settle();
  };
  const renderAt = (presetId: string) => {
    root.render(
      <QueryClientProvider
        client={
          new QueryClient({
            defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
          })
        }
      >
        <CommitProbe presetId={presetId} onCommit={onCommit} sink={sink} />
      </QueryClientProvider>,
    );
  };
  const flushPassive = async () => {
    await act(async () => {});
  };

  try {
    flushSync(() => renderAt('preset-a'));
    await flushPassive();

    flushSync(() => {
      void sink.current!.apply({ content_hash: 'a'.repeat(64) }).catch(() => undefined);
    });

    flushSync(() => renderAt('preset-b'));
    await flushPassive();
    expect(sink.current!.application).toBeNull();

    // The return is a normal concurrent update, not `flushSync` (which flushes
    // passive effects synchronously): the settlement microtask therefore runs
    // after the commit and *before* passive effects, which is the race under test.
    armed = true;
    const committed = withResolvers<void>();
    signalCommit = committed.resolve;
    renderAt('preset-a');
    await committed.promise;
    signalCommit = null;
    await Promise.resolve();
    await flushPassive();
    return sink.current!;
  } finally {
    root.unmount();
    container.remove();
  }
}

describe('useApplyStrategy', () => {
  it('clears the render state when the target preset switches', async () => {
    const applied = appliedRow('apl_preset_a');
    applyStrategy.mockResolvedValue(applied);

    const { result, rerender } = renderHook(({ presetId }) => useApplyStrategy(presetId), {
      initialProps: { presetId: 'preset-a' },
      wrapper,
    });

    await act(async () => {
      await result.current.apply({ content_hash: applied.content_hash });
    });
    expect(result.current.application).toEqual({ kind: 'applied', applied });

    rerender({ presetId: 'preset-b' });
    expect(result.current.application).toBeNull();
  });

  it('never lets a late response from the old target populate the new one', async () => {
    const oldTarget = withResolvers<AppliedStrategy>();
    const newTarget = withResolvers<AppliedStrategy>();
    applyStrategy.mockImplementation((strategyId: string) =>
      strategyId === 'preset-a' ? oldTarget.promise : newTarget.promise,
    );

    const { result, rerender } = renderHook(({ presetId }) => useApplyStrategy(presetId), {
      initialProps: { presetId: 'preset-a' },
      wrapper,
    });

    let oldCall!: Promise<AppliedStrategy>;
    act(() => {
      oldCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });

    rerender({ presetId: 'preset-b' });
    expect(result.current.application).toBeNull();

    let newCall!: Promise<AppliedStrategy>;
    act(() => {
      newCall = result.current.apply({ content_hash: 'b'.repeat(64) });
    });
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      oldTarget.resolve(appliedRow('apl_old_target'));
      await oldCall;
    });
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      newTarget.resolve(appliedRow('apl_new_target'));
      await newCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_new_target'),
    });
    expect(applyStrategy).toHaveBeenCalledWith('preset-a', { approval_content_hash: 'a'.repeat(64) });
    expect(applyStrategy).toHaveBeenCalledWith('preset-b', { approval_content_hash: 'b'.repeat(64) });
  });

  it('does not re-present a settled result after leaving the target, where status may have changed out of band', async () => {
    const target = withResolvers<AppliedStrategy>();
    applyStrategy.mockReturnValue(target.promise);

    const { result, rerender } = renderHook(({ presetId }) => useApplyStrategy(presetId), {
      initialProps: { presetId: 'preset-a' },
      wrapper,
    });

    let call!: Promise<AppliedStrategy>;
    act(() => {
      call = result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    expect(result.current.application).toEqual({ kind: 'pending' });

    rerender({ presetId: 'preset-b' });
    expect(result.current.application).toBeNull();

    await act(async () => {
      target.resolve(appliedRow('apl_preset_a'));
      await call;
    });

    // The confirmation belonged to the earlier visit: the applied status may have
    // changed out of band, so returning shows nothing rather than a stale result.
    rerender({ presetId: 'preset-a' });
    expect(result.current.application).toBeNull();
  });

  it('still shows pending when returning to a target whose request is in flight', async () => {
    const target = withResolvers<AppliedStrategy>();
    applyStrategy.mockReturnValue(target.promise);

    const { result, rerender } = renderHook(({ presetId }) => useApplyStrategy(presetId), {
      initialProps: { presetId: 'preset-a' },
      wrapper,
    });

    let call!: Promise<AppliedStrategy>;
    act(() => {
      call = result.current.apply({ content_hash: 'a'.repeat(64) });
    });

    rerender({ presetId: 'preset-b' });
    expect(result.current.application).toBeNull();

    rerender({ presetId: 'preset-a' });
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      target.resolve(appliedRow('apl_preset_a'));
      await call;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_preset_a'),
    });
  });

  it('shows a success that settles at the return commit', async () => {
    const target = withResolvers<AppliedStrategy>();
    applyStrategy.mockReturnValue(target.promise);

    const result = await driveReturnCommit(() => target.resolve(appliedRow('apl_preset_a')));

    expect(result.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_preset_a'),
    });
  });

  it('shows a refusal that settles at the return commit', async () => {
    const target = withResolvers<AppliedStrategy>();
    applyStrategy.mockReturnValue(target.promise);
    const refusal = new NexusClientError(422, 'invalid_input', 'input validation failed', {
      code: 'apply_refused',
      reason: 'already_applied',
    });

    const result = await driveReturnCommit(() => target.reject(refusal));

    expect(result.application).toEqual({
      kind: 'refused',
      message: ALREADY_APPLIED_COPY,
      copy: { key: 'strategy.apply.refusal.alreadyApplied' },
    });
  });

  it('shows the settled refusal after a dismissal that happened mid-flight', async () => {
    const target = withResolvers<AppliedStrategy>();
    applyStrategy.mockReturnValue(target.promise);

    const { result } = renderHook(() => useApplyStrategy('preset-a'), { wrapper });

    let call!: Promise<unknown>;
    act(() => {
      call = result.current.apply({ content_hash: 'a'.repeat(64) }).catch((error) => error);
    });
    act(() => {
      result.current.dismissApplication();
    });
    expect(result.current.application).toBeNull();

    const refusal = new NexusClientError(422, 'invalid_input', 'input validation failed', {
      code: 'apply_refused',
      reason: 'already_applied',
    });
    await act(async () => {
      target.reject(refusal);
      await call;
    });

    expect(result.current.application).toEqual({
      kind: 'refused',
      message: ALREADY_APPLIED_COPY,
      copy: { key: 'strategy.apply.refusal.alreadyApplied' },
    });
  });

  it('coalesces concurrent applies for one preset into a single request and resolves both', async () => {
    const target = withResolvers<AppliedStrategy>();
    applyStrategy.mockReturnValue(target.promise);

    const { result } = renderHook(() => useApplyStrategy('preset-a'), { wrapper });

    let firstCall!: Promise<AppliedStrategy>;
    act(() => {
      firstCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    let secondCall!: Promise<AppliedStrategy>;
    act(() => {
      secondCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });

    // The duplicate never reaches the daemon: it reuses the in-flight operation.
    expect(applyStrategy).toHaveBeenCalledTimes(1);
    expect(applyStrategy).toHaveBeenCalledWith('preset-a', {
      approval_content_hash: 'a'.repeat(64),
    });
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      target.resolve(appliedRow('apl_shared'));
      await Promise.all([firstCall, secondCall]);
    });

    expect(await firstCall).toEqual(appliedRow('apl_shared'));
    expect(await secondCall).toEqual(appliedRow('apl_shared'));
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_shared'),
    });
  });

  it('lets a later apply after the first settles issue its own request and show its result', async () => {
    applyStrategy
      .mockResolvedValueOnce(appliedRow('apl_first'))
      .mockResolvedValueOnce(appliedRow('apl_second'));

    const { result } = renderHook(() => useApplyStrategy('preset-a'), { wrapper });

    await act(async () => {
      await result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_first'),
    });

    await act(async () => {
      await result.current.apply({ content_hash: 'b'.repeat(64) });
    });
    expect(applyStrategy).toHaveBeenCalledTimes(2);
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_second'),
    });
  });

  it('restores pending when the same approval is re-applied after a dismissal', async () => {
    const target = withResolvers<AppliedStrategy>();
    applyStrategy.mockReturnValue(target.promise);

    const { result } = renderHook(() => useApplyStrategy('preset-a'), { wrapper });

    let firstCall!: Promise<AppliedStrategy>;
    act(() => {
      firstCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    act(() => {
      result.current.dismissApplication();
    });
    expect(result.current.application).toBeNull();

    let secondCall!: Promise<AppliedStrategy>;
    act(() => {
      secondCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    // The re-apply is the same request: pending again, no duplicate on the wire.
    expect(result.current.application).toEqual({ kind: 'pending' });
    expect(applyStrategy).toHaveBeenCalledTimes(1);

    await act(async () => {
      target.resolve(appliedRow('apl_shared'));
      await Promise.all([firstCall, secondCall]);
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_shared'),
    });
  });

  it('sends different approvals as separate requests and keeps the newer result', async () => {
    const older = withResolvers<AppliedStrategy>();
    const newer = withResolvers<AppliedStrategy>();
    applyStrategy
      .mockImplementationOnce(() => older.promise)
      .mockImplementationOnce(() => newer.promise);

    const { result } = renderHook(() => useApplyStrategy('preset-a'), { wrapper });

    let olderCall!: Promise<AppliedStrategy>;
    act(() => {
      olderCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    let newerCall!: Promise<AppliedStrategy>;
    act(() => {
      newerCall = result.current.apply({ content_hash: 'b'.repeat(64) });
    });

    // A different approval is not a duplicate: both reach the daemon.
    expect(applyStrategy).toHaveBeenCalledTimes(2);
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      newer.resolve(appliedRow('apl_newer'));
      await newerCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_newer'),
    });

    // The older approval settles late; the newest request keeps the row.
    await act(async () => {
      older.resolve(appliedRow('apl_older'));
      await olderCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_newer'),
    });
  });

  it('never hands out a settled shared promise to a re-apply', async () => {
    const first = withResolvers<AppliedStrategy>();
    const second = withResolvers<AppliedStrategy>();
    applyStrategy
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);

    const { result } = renderHook(() => useApplyStrategy('preset-a'), { wrapper });

    let firstCall!: Promise<AppliedStrategy>;
    act(() => {
      firstCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });

    let reapply!: Promise<AppliedStrategy>;
    // Runs in the microtask where the daemon call settles: after the settlement
    // write is enqueued, before the hook's caller has consumed the result.
    first.promise.then(() => {
      reapply = result.current.apply({ content_hash: 'a'.repeat(64) });
    });

    await act(async () => {
      first.resolve(appliedRow('apl_first'));
      await firstCall;
    });

    // The settled entry is already gone, so this is a real new request.
    expect(applyStrategy).toHaveBeenCalledTimes(2);
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      second.resolve(appliedRow('apl_second'));
      await reapply;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_second'),
    });
  });

  it('re-owns the latest request when an earlier approval is re-applied while a newer one is in flight', async () => {
    const first = withResolvers<AppliedStrategy>();
    const second = withResolvers<AppliedStrategy>();
    applyStrategy
      .mockImplementationOnce(() => first.promise)
      .mockImplementationOnce(() => second.promise);

    const { result } = renderHook(() => useApplyStrategy('preset-a'), { wrapper });

    let firstCall!: Promise<AppliedStrategy>;
    act(() => {
      firstCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    let secondCall!: Promise<AppliedStrategy>;
    act(() => {
      secondCall = result.current.apply({ content_hash: 'b'.repeat(64) });
    });
    let replayCall!: Promise<AppliedStrategy>;
    act(() => {
      replayCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    expect(applyStrategy).toHaveBeenCalledTimes(2);

    // Re-applying A makes it the newest intention again: B's late result is ignored.
    await act(async () => {
      second.resolve(appliedRow('apl_b'));
      await secondCall;
    });
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      first.resolve(appliedRow('apl_a'));
      await Promise.all([firstCall, replayCall]);
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_a'),
    });
  });

  it('does not coalesce a superseded client request into the new client', async () => {
    const oldTarget = withResolvers<AppliedStrategy>();
    applyStrategy.mockReturnValue(oldTarget.promise);

    const { result, rerender } = renderHook(() => useApplyStrategy('preset-a'), { wrapper });

    let oldCall!: Promise<AppliedStrategy>;
    act(() => {
      oldCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    expect(result.current.application).toEqual({ kind: 'pending' });

    // A new client identity (auth epoch or config) must start clean.
    const nextApply = vi.fn();
    const newTarget = withResolvers<AppliedStrategy>();
    nextApply.mockReturnValue(newTarget.promise);
    clientBox.current = { ...clientBox.client, applyStrategy: nextApply };

    rerender();
    expect(result.current.application).toBeNull();

    let newCall!: Promise<AppliedStrategy>;
    act(() => {
      newCall = result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    // Same approval, but the old in-flight request is not reused.
    expect(nextApply).toHaveBeenCalledTimes(1);
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      oldTarget.resolve(appliedRow('apl_old_client'));
      await oldCall;
    });
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      newTarget.resolve(appliedRow('apl_new_client'));
      await newCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_new_client'),
    });
  });

  it('ignores a late refusal from a superseded client', async () => {
    const oldTarget = withResolvers<AppliedStrategy>();
    applyStrategy.mockReturnValue(oldTarget.promise);

    const { result, rerender } = renderHook(() => useApplyStrategy('preset-a'), { wrapper });

    let oldCall!: Promise<unknown>;
    act(() => {
      oldCall = result.current.apply({ content_hash: 'a'.repeat(64) }).catch((error) => error);
    });

    const nextApply = vi.fn();
    clientBox.current = { ...clientBox.client, applyStrategy: nextApply };
    rerender();

    await act(async () => {
      nextApply.mockResolvedValueOnce(appliedRow('apl_new_client'));
      await result.current.apply({ content_hash: 'a'.repeat(64) });
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_new_client'),
    });

    await act(async () => {
      oldTarget.reject(
        new NexusClientError(422, 'invalid_input', 'input validation failed', {
          code: 'apply_refused',
          reason: 'already_applied',
        }),
      );
      await oldCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_new_client'),
    });
  });

  it('supports a preset whose id collides with Object.prototype', async () => {
    applyStrategy.mockResolvedValue(appliedRow('apl_constructor'));

    const { result } = renderHook(() => useApplyStrategy('constructor'), { wrapper });
    expect(result.current.application).toBeNull();

    await act(async () => {
      await result.current.apply({ content_hash: 'c'.repeat(64) });
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_constructor'),
    });

    act(() => {
      result.current.dismissApplication();
    });
    expect(result.current.application).toBeNull();
  });

  it('refetches a stale approvals list when the applied approval no longer exists', async () => {
    let listed = [approvalRow('apr_old')];
    let applied = appliedStatus({ newest_approval: approvalRow('apr_old') });
    clientBox.listStrategyApprovals.mockImplementation(async () => ({ items: listed }));
    clientBox.getStrategyApplied.mockImplementation(async () => applied);
    clientBox.applyStrategy.mockImplementation(async () => {
      // The named approval vanished and the daemon's list moved on while this
      // client still held the old rows.
      listed = [approvalRow('apr_new')];
      applied = appliedStatus({ newest_approval: approvalRow('apr_new') });
      throw new NexusClientError(422, 'invalid_input', 'refused', {
        code: 'apply_refused',
        reason: 'approval_not_found',
        content_hash: 'a'.repeat(64),
      });
    });

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    const { result } = renderHook(
      () => ({
        apply: useApplyStrategy('preset-a'),
        approvals: useStrategyApprovals('preset-a', true),
        applied: useStrategyApplied('preset-a', true),
      }),
      {
        wrapper: ({ children }: { children: ReactNode }) => (
          <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
        ),
      },
    );

    await waitFor(() =>
      expect(result.current.approvals.data?.items.map((row) => row.approval_id)).toEqual([
        'apr_old',
      ]),
    );
    expect(result.current.applied.data?.newest_approval?.approval_id).toBe('apr_old');

    await act(async () => {
      await result.current.apply.apply({ content_hash: 'a'.repeat(64) }).catch(() => {});
    });

    await waitFor(() => {
      expect(result.current.approvals.data?.items.map((row) => row.approval_id)).toEqual([
        'apr_new',
      ]);
      expect(result.current.applied.data?.newest_approval?.approval_id).toBe('apr_new');
    });
    expect(result.current.apply.application?.kind).toBe('refused');
  });

  it('refreshes the applied read when the applied approval is already current', async () => {
    let listed = [approvalRow('apr_live')];
    let applied = appliedStatus({ newest_approval: approvalRow('apr_live') });
    clientBox.listStrategyApprovals.mockImplementation(async () => ({ items: listed }));
    clientBox.getStrategyApplied.mockImplementation(async () => applied);
    clientBox.applyStrategy.mockImplementation(async () => {
      // Another approval landed since the mounted read: the recovery copy says
      // to refresh/recheck, so both reads must actually refetch.
      listed = [approvalRow('apr_new'), approvalRow('apr_live')];
      applied = appliedStatus({ newest_approval: approvalRow('apr_new') });
      throw new NexusClientError(409, 'already_applied', 'approval apr_live is already current', {
        code: 'apply_refused',
        reason: 'already_applied',
        apply_id: 'apl_1',
        approval_id: 'apr_live',
      });
    });

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    const { result } = renderHook(
      () => ({
        apply: useApplyStrategy('preset-a'),
        approvals: useStrategyApprovals('preset-a', true),
        applied: useStrategyApplied('preset-a', true),
      }),
      {
        wrapper: ({ children }: { children: ReactNode }) => (
          <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
        ),
      },
    );

    await waitFor(() =>
      expect(result.current.applied.data?.newest_approval?.approval_id).toBe('apr_live'),
    );

    await act(async () => {
      await result.current.apply.apply({ content_hash: 'a'.repeat(64) }).catch(() => {});
    });

    await waitFor(() => {
      expect(result.current.applied.data?.newest_approval?.approval_id).toBe('apr_new');
      expect(result.current.approvals.data?.items.map((row) => row.approval_id)).toEqual([
        'apr_new',
        'apr_live',
      ]);
    });
    expect(result.current.apply.application?.kind).toBe('refused');
  });
});
