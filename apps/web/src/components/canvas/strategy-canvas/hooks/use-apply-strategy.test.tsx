import { describe, expect, it, vi } from 'vitest';
import { act, render, renderHook } from '@testing-library/react';
import { useLayoutEffect, type ReactNode } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';

import { NexusClientError } from '@/lib/nexus';
import {
  useApplyStrategy,
  type AppliedStrategy,
  type UseApplyStrategyResult,
} from './use-apply-strategy';

const { applyStrategy } = vi.hoisted(() => ({ applyStrategy: vi.fn() }));

vi.mock('@/lib/client-context', () => ({
  useNexusClient: () => ({ applyStrategy }),
}));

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

    let armed = false;
    const sink: { current: UseApplyStrategyResult | null } = { current: null };
    const onCommit = () => {
      if (!armed) return;
      armed = false;
      target.resolve(appliedRow('apl_preset_a'));
    };
    const view = render(<CommitProbe presetId="preset-a" onCommit={onCommit} sink={sink} />, {
      wrapper,
    });

    let call!: Promise<AppliedStrategy>;
    act(() => {
      call = sink.current!.apply({ content_hash: 'a'.repeat(64) });
    });
    view.rerender(<CommitProbe presetId="preset-b" onCommit={onCommit} sink={sink} />);
    expect(sink.current!.application).toBeNull();

    await act(async () => {
      armed = true;
      view.rerender(<CommitProbe presetId="preset-a" onCommit={onCommit} sink={sink} />);
    });
    await act(async () => {
      await call;
    });

    expect(sink.current!.application).toEqual({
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

    let armed = false;
    const sink: { current: UseApplyStrategyResult | null } = { current: null };
    const onCommit = () => {
      if (!armed) return;
      armed = false;
      target.reject(refusal);
    };
    const view = render(<CommitProbe presetId="preset-a" onCommit={onCommit} sink={sink} />, {
      wrapper,
    });

    let call!: Promise<unknown>;
    act(() => {
      call = sink.current!.apply({ content_hash: 'a'.repeat(64) }).catch((error) => error);
    });
    view.rerender(<CommitProbe presetId="preset-b" onCommit={onCommit} sink={sink} />);
    expect(sink.current!.application).toBeNull();

    await act(async () => {
      armed = true;
      view.rerender(<CommitProbe presetId="preset-a" onCommit={onCommit} sink={sink} />);
    });
    await act(async () => {
      await call;
    });

    expect(sink.current!.application).toEqual({
      kind: 'refused',
      message: 'already_applied',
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
      message: 'already_applied',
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
});
