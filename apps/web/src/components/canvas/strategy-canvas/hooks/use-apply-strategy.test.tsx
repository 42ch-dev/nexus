import { describe, expect, it, vi } from 'vitest';
import { act, renderHook } from '@testing-library/react';
import type { ReactNode } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';

import { NexusClientError } from '@/lib/nexus';
import { useApplyStrategy, type AppliedStrategy } from './use-apply-strategy';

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

  it('restores the completed result when returning to a target whose request finished elsewhere', async () => {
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

    rerender({ presetId: 'preset-a' });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_preset_a'),
    });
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

  it('does not let a superseded request overwrite the newer row', async () => {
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

    await act(async () => {
      first.resolve(appliedRow('apl_superseded'));
      await firstCall;
    });
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      second.resolve(appliedRow('apl_newest'));
      await secondCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_newest'),
    });
  });

  it('keeps the newer result when the older same-preset request succeeds after it', async () => {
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

    // The newer request finishes first; the older one lands afterwards.
    await act(async () => {
      second.resolve(appliedRow('apl_newest'));
      await secondCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_newest'),
    });

    await act(async () => {
      first.resolve(appliedRow('apl_older'));
      await firstCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_newest'),
    });
  });

  it('keeps the newer result when the older same-preset request is refused after it', async () => {
    const first = withResolvers<AppliedStrategy>();
    const second = withResolvers<AppliedStrategy>();
    applyStrategy
      .mockImplementationOnce(() => first.promise)
      .mockImplementationOnce(() => second.promise);

    const { result } = renderHook(() => useApplyStrategy('preset-a'), { wrapper });

    let firstCall!: Promise<unknown>;
    act(() => {
      firstCall = result.current.apply({ content_hash: 'a'.repeat(64) }).catch((error) => error);
    });
    let secondCall!: Promise<AppliedStrategy>;
    act(() => {
      secondCall = result.current.apply({ content_hash: 'b'.repeat(64) });
    });

    await act(async () => {
      second.resolve(appliedRow('apl_newest'));
      await secondCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_newest'),
    });

    await act(async () => {
      first.reject(
        new NexusClientError(422, 'invalid_input', 'input validation failed', {
          code: 'apply_refused',
          reason: 'already_applied',
        }),
      );
      await firstCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_newest'),
    });
  });

  it('keeps request ownership across dismissals: old success while the newer request is pending', async () => {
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
    act(() => {
      result.current.dismissApplication();
    });

    let secondCall!: Promise<AppliedStrategy>;
    act(() => {
      secondCall = result.current.apply({ content_hash: 'b'.repeat(64) });
    });
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      first.resolve(appliedRow('apl_first'));
      await firstCall;
    });
    expect(result.current.application).toEqual({ kind: 'pending' });

    await act(async () => {
      second.resolve(appliedRow('apl_second'));
      await secondCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_second'),
    });
  });

  it('ignores an older success after both feedbacks were dismissed and shows the newer result', async () => {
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
    act(() => {
      result.current.dismissApplication();
    });

    let secondCall!: Promise<AppliedStrategy>;
    act(() => {
      secondCall = result.current.apply({ content_hash: 'b'.repeat(64) });
    });
    act(() => {
      result.current.dismissApplication();
    });
    expect(result.current.application).toBeNull();

    // The first request's success is stale: it must neither display nor claim identity.
    await act(async () => {
      first.resolve(appliedRow('apl_first'));
      await firstCall;
    });
    expect(result.current.application).toBeNull();

    await act(async () => {
      second.resolve(appliedRow('apl_second'));
      await secondCall;
    });
    expect(result.current.application).toEqual({
      kind: 'applied',
      applied: appliedRow('apl_second'),
    });
  });
});
