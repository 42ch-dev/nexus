import { describe, expect, it, vi } from 'vitest';
import { act, renderHook } from '@testing-library/react';
import type { ReactNode } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';

import { useApplyStrategy, type AppliedStrategy } from './use-apply-strategy';

const { applyStrategy } = vi.hoisted(() => ({ applyStrategy: vi.fn() }));

vi.mock('@/lib/client-context', () => ({
  useNexusClient: () => ({ applyStrategy }),
}));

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
    const oldTarget = Promise.withResolvers<AppliedStrategy>();
    const newTarget = Promise.withResolvers<AppliedStrategy>();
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
    const target = Promise.withResolvers<AppliedStrategy>();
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
    const target = Promise.withResolvers<AppliedStrategy>();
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
});
