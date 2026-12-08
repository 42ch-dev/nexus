import { describe, expect, it, vi } from 'vitest';
import { act, renderHook, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { ReactNode } from 'react';

import type { StrategyAppliedStatus, StrategyApprovals } from '@42ch/nexus-contracts';

import { NexusClientError } from '@/lib/nexus';

import { useApproveStrategy } from './use-approve-strategy';
import { useStrategyApplied } from './use-strategy-applied';
import { useStrategyApprovals } from './use-strategy-approvals';

const clientBox = vi.hoisted(() => {
  const approveStrategy = vi.fn();
  const listStrategyApprovals = vi.fn();
  const getStrategyApplied = vi.fn();
  return {
    approveStrategy,
    listStrategyApprovals,
    getStrategyApplied,
    client: { approveStrategy, listStrategyApprovals, getStrategyApplied },
  };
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

function approvalRow(approvalId = 'apr_123'): StrategyApprovals['items'][number] {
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
        'This exact content is already approved as apr_123. Edit the candidate and re-simulate it, then approve the new snapshot. If you were recovering a pinned bundle or registry access failure, restore access and retry applying this existing snapshot instead.',
      copy: {
        key: 'strategy.approve.alreadyApproved',
        params: { approvalId: 'apr_123' },
      },
    });
  });

  it('surfaces the frozen snapshot by refetching mounted reads after a repeat-approve 409', async () => {
    let listed: StrategyApprovals['items'] = [];
    let applied = appliedStatus();
    clientBox.listStrategyApprovals.mockImplementation(async () => ({ items: listed }));
    clientBox.getStrategyApplied.mockImplementation(async () => applied);
    clientBox.approveStrategy.mockImplementation(async () => {
      // The daemon already holds this snapshot even though both mounted reads
      // were fetched while the list was empty.
      listed = [approvalRow()];
      applied = appliedStatus({ newest_approval: approvalRow() });
      throw new NexusClientError(
        409,
        'strategy_already_approved',
        'This exact content is already approved as snapshot apr_123.',
        {
          strategy_id: 'user/demo',
          content_hash: 'hash-3',
          approval_id: 'apr_123',
          candidate_revision: 3,
        },
      );
    });

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    const { result } = renderHook(
      () => ({
        approve: useApproveStrategy('user/demo'),
        approvals: useStrategyApprovals('user/demo', true),
        applied: useStrategyApplied('user/demo', true),
      }),
      {
        wrapper: ({ children }: { children: ReactNode }) => (
          <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
        ),
      },
    );

    await waitFor(() => expect(result.current.approvals.data?.items).toEqual([]));
    expect(result.current.applied.data?.newest_approval).toBeNull();

    await act(async () => {
      await result.current.approve.approve({ baseRevision: 3, trajectory: null }).catch(() => {});
    });

    await waitFor(() => {
      expect(result.current.approvals.data?.items).toEqual([approvalRow()]);
      expect(result.current.applied.data?.newest_approval?.approval_id).toBe('apr_123');
    });
    expect(result.current.approve.approval?.kind).toBe('refused');

    // Secondary: the visible refresh came from real refetches, not a bare spy.
    expect(clientBox.listStrategyApprovals.mock.calls.length).toBeGreaterThanOrEqual(2);
    expect(clientBox.getStrategyApplied.mock.calls.length).toBeGreaterThanOrEqual(2);
  });
});
