import { describe, expect, it, vi } from 'vitest';
import { act, renderHook } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { ReactNode } from 'react';

import { NexusClientError } from '@/lib/nexus';
import { queryKeys } from '@/lib/nexus/query-keys';

import { useApproveStrategy } from './use-approve-strategy';

const clientBox = vi.hoisted(() => {
  const approveStrategy = vi.fn();
  return { approveStrategy, client: { approveStrategy } };
});

vi.mock('@/lib/client-context', () => ({
  useNexusClient: () => clientBox.client,
}));

function wrapper({ children }: { children: ReactNode }) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>;
}

describe('useApproveStrategy', () => {
  it('renders recovery guidance for a repeat-approve 409, naming the frozen snapshot', async () => {
    clientBox.approveStrategy.mockRejectedValueOnce(
      new NexusClientError(
        409,
        'strategy_already_approved',
        'This exact content is already approved as snapshot apr_123. Edit the candidate before approving again.',
        {
          strategy_id: 'user/demo',
          content_hash: 'hash-3',
          approval_id: 'apr_123',
          candidate_revision: 3,
        },
      ),
    );

    const { result } = renderHook(() => useApproveStrategy('user/demo'), { wrapper });
    await act(async () => {
      await result.current.approve({ baseRevision: 3, trajectory: null }).catch(() => {});
    });

    expect(result.current.approval).toEqual({
      kind: 'refused',
      message:
        'This exact content is already approved as apr_123. If you restored the original pinned bundle or registry access, retry applying that snapshot instead of approving again.',
    });
  });

  it('refetches the approvals and live state after a repeat-approve 409', async () => {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
    clientBox.approveStrategy.mockRejectedValueOnce(
      new NexusClientError(
        409,
        'strategy_already_approved',
        'This exact content is already approved as snapshot apr_123.',
        {
          strategy_id: 'user/demo',
          content_hash: 'hash-3',
          approval_id: 'apr_123',
          candidate_revision: 3,
        },
      ),
    );

    const { result } = renderHook(() => useApproveStrategy('user/demo'), {
      wrapper: ({ children }: { children: ReactNode }) => (
        <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
      ),
    });
    await act(async () => {
      await result.current.approve({ baseRevision: 3, trajectory: null }).catch(() => {});
    });

    expect(invalidate).toHaveBeenCalledWith({
      queryKey: queryKeys.strategies.approvals('user/demo'),
    });
    expect(invalidate).toHaveBeenCalledWith({
      queryKey: queryKeys.strategies.applied('user/demo'),
    });
  });
});
