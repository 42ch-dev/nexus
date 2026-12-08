import { act, cleanup, fireEvent, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { NexusClientError } from '@/lib/nexus';
import { i18n } from '@/lib/i18n/config';
import type { ApprovedStrategySnapshot, StrategyApprovals } from '@42ch/nexus-contracts';

import { renderInApp } from '@/test/test-providers';
import { ApproveDisclosure } from './approve-disclosure';
import { approveRefusalMessage } from './hooks/use-approve-strategy';
import { applyRefusalCopy, applyRefusalMessage } from './hooks/use-apply-strategy';
import { candidateDocument, simulationTrajectory } from '@/test/simulation-fixture';

function snapshot(): ApprovedStrategySnapshot {
  return {
    approval_id: 'apr_123',
    strategy_id: 'user/demo',
    candidate_revision: 3,
    document: candidateDocument({ revision: 3 }),
    content_hash: 'hash-3',
    trajectory: simulationTrajectory({ ir_content_hash: 'hash-3' }),
    pins: [{ id: 'prompt-step', version: '1.0.0', content_hash: 'abc123' }],
    approver: 'creator-1',
    approved_at: '2026-11-13T00:00:00Z',
  };
}

function approvalRow(): StrategyApprovals['items'][number] {
  return {
    approval_id: 'apr_123',
    content_hash: 'hash-3',
    candidate_revision: 3,
    approved_at: '2026-11-13T00:00:00Z',
  };
}

function renderDisclosure(props: Partial<Parameters<typeof ApproveDisclosure>[0]> = {}) {
  return renderInApp(
    <ApproveDisclosure
      open
      onOpenChange={() => {}}
      status="ready"
      trajectory={simulationTrajectory()}
      error={null}
      onApprove={() => {}}
      {...props}
    />,
  );
}

describe('approveRefusalMessage', () => {
  it('names the slot and pattern for slot_unbound', () => {
    const error = new NexusClientError(422, 'invalid_input', 'refused', {
      code: 'approval_refused',
      reason: 'slot_unbound',
      slot: 'topic',
      package_id: 'prompt-step',
      package_version: '1.0.0',
    });
    expect(approveRefusalMessage(error)).toBe(
      'Bind slot topic on prompt-step before approval.',
    );
  });

  it('names both hashes for pin_changed', () => {
    const error = new NexusClientError(422, 'invalid_input', 'refused', {
      code: 'approval_refused',
      reason: 'pin_changed',
      package_id: 'prompt-step',
      package_version: '1.0.0',
      recorded_content_hash: 'aaa',
      scanned_content_hash: 'bbb',
    });
    expect(approveRefusalMessage(error)).toBe(
      'Pattern prompt-step@1.0.0 changed: recorded aaa, current bbb. Recompose and simulate again before approval.',
    );
  });

  it('falls back to the wire message for other refusals', () => {
    const error = new NexusClientError(422, 'invalid_input', 'Simulation is stale.', {
      reason: 'simulation_stale',
    });
    expect(approveRefusalMessage(error)).toBe('Simulation is stale.');
  });

  it('turns a repeat-approve 409 into recovery guidance naming the snapshot', () => {
    const error = new NexusClientError(
      409,
      'strategy_already_approved',
      'This exact content is already approved as snapshot apr_123. Edit the candidate before approving again.',
      {
        strategy_id: 'user/demo',
        content_hash: 'hash-3',
        approval_id: 'apr_123',
        candidate_revision: 3,
      },
    );
    expect(approveRefusalMessage(error)).toBe(
      'This exact content is already approved as apr_123. Edit the candidate and re-simulate it, then approve the new snapshot. If you were recovering a pinned bundle or registry access failure, restore access and retry applying this existing snapshot instead.',
    );
  });
});

describe('ApproveDisclosure — wired approve (compose path)', () => {
  it('renders the frozen snapshot: approval id, exact pins, simulation identity, no-publish', () => {
    renderDisclosure({ approval: { kind: 'approved', snapshot: snapshot() } });
    expect(screen.getByTestId('approve-approved')).toBeInTheDocument();
    expect(screen.getByTestId('approve-approved')).toHaveTextContent('apr_123');
    expect(screen.getByTestId('approve-pin')).toHaveTextContent('prompt-step@1.0.0');
    expect(screen.getByTestId('approve-pin')).toHaveTextContent('abc123');
    expect(screen.getByTestId('approve-simulation-identity')).toHaveTextContent('hash-3');
    expect(screen.getByTestId('approve-approved')).toHaveTextContent('does not publish, apply');
  });

  it('renders a named refusal with its recovery copy', () => {
    renderDisclosure({
      approval: {
        kind: 'refused',
        message: 'Bind slot topic on prompt-step before approval.',
        copy: null,
      },
    });
    expect(screen.getByTestId('approve-refused')).toHaveTextContent(
      'Bind slot topic on prompt-step before approval.',
    );
  });

  it('disables Approve with the gate reason while a required slot is unbound', () => {
    renderDisclosure({ gateReason: 'Bind slot topic on prompt-step before approval.' });
    expect(screen.getByTestId('approve-gate')).toHaveTextContent(
      'Bind slot topic on prompt-step before approval.',
    );
    expect(screen.getByRole('button', { name: 'Approve' })).toBeDisabled();
  });

  it('keeps the reason-bearing disabled disclosure when no handler exists (flag off)', () => {
    renderDisclosure({ onApprove: undefined, approval: null });
    expect(screen.getByTestId('approve-unavailable')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Approve' })).toBeDisabled();
    expect(screen.queryByTestId('approve-approved')).not.toBeInTheDocument();
  });
});

describe('applyRefusalMessage', () => {
  it('renders localized recovery copy, never the wire code or prose', () => {
    const error = new NexusClientError(409, 'invalid_input', 'approval apr_123 is already current', {
      code: 'apply_refused',
      reason: 'already_applied',
      apply_id: 'ap_1',
      approval_id: 'apr_123',
    });
    expect(applyRefusalMessage(error)).toBe(
      'This approval is already the applied identity. Refresh or recheck the applied document, or open the compose/approval view to choose another valid snapshot.',
    );
  });

  it('keeps the envelope human message for a refusal it does not name', () => {
    const error = new NexusClientError(422, 'invalid_input', 'refused', {
      code: 'apply_refused',
      reason: 'some_future_reason',
      message: 'The approval cannot be installed.',
    });
    expect(applyRefusalMessage(error)).toBe('The approval cannot be installed.');
  });

  it('sends a pin_unavailable refusal to restored bundle access, not a new approval', () => {
    const error = new NexusClientError(422, 'invalid_input', 'refused', {
      code: 'apply_refused',
      reason: 'pin_unavailable',
      package_id: 'prompt-step',
      package_version: '1.0.0',
      recorded_content_hash: 'aaa',
    });
    const message = applyRefusalMessage(error);
    expect(message).toBe(
      'Pattern prompt-step@1.0.0 is unavailable. Restore the original pinned bundle or registry access, then retry applying this snapshot.',
    );
    expect(message).not.toMatch(/re-?approve/i);
  });

  it('treats pin_changed as content drift, not an access problem', () => {
    const error = new NexusClientError(422, 'invalid_input', 'refused', {
      code: 'apply_refused',
      reason: 'pin_changed',
      package_id: 'prompt-step',
      package_version: '1.0.0',
      recorded_content_hash: 'aaa',
      scanned_content_hash: 'bbb',
    });
    expect(applyRefusalMessage(error)).toBe(
      'Pattern prompt-step@1.0.0 changed: recorded aaa, current bbb. Restore the original pinned content at the recorded hash, then retry applying this snapshot; or select another valid snapshot or a new candidate.',
    );
  });

  it('names the frozen snapshot as damaged and asks for a new candidate, never a blind re-approve', () => {
    const error = new NexusClientError(409, 'invalid_input', 'refused', {
      code: 'apply_refused',
      reason: 'approval_hash_changed',
      approval_id: 'apr_123',
      stored_content_hash: 'aaa',
      recomputed_content_hash: 'bbb',
    });
    expect(applyRefusalMessage(error)).toBe(
      'This frozen snapshot is damaged: its document no longer hashes to the identity the approval recorded, so it cannot be applied. Edit the candidate, re-simulate and approve a new snapshot, then apply it.',
    );
  });

  it('chooses the registry recovery without forwarding the path or OS error', () => {
    const error = new NexusClientError(422, 'invalid_input', 'refused', {
      code: 'apply_refused',
      reason: 'approval_pins_unverifiable',
      approval_id: 'apr_123',
      pin_detail: 'pattern registry /home/creator/patterns: permission denied',
    });
    const message = applyRefusalMessage(error);
    expect(message).toBe(
      'The pattern registry is unreadable. Restore registry access, then retry applying this snapshot.',
    );
    expect(message).not.toContain('/home/creator/patterns');
    expect(message).not.toContain('permission denied');
  });

  it('sends an invalid frozen pin record to another snapshot instead of access repair', () => {
    const error = new NexusClientError(422, 'invalid_input', 'refused', {
      code: 'apply_refused',
      reason: 'approval_pins_unverifiable',
      approval_id: 'apr_123',
      pin_detail: 'the recorded pins do not decode: expected value',
    });
    expect(applyRefusalMessage(error)).toBe(
      "The frozen snapshot's pins are invalid: the recorded pins do not decode: expected value. Select another valid snapshot, or edit the candidate, re-simulate and approve a new one.",
    );
  });

  it('keeps a damaged record with a registry-named package on the invalid-record path', () => {
    const detail =
      'the approval recorded pins [registry-cleanup@1.0.0=aaa] but the document pins [registry-cleanup@1.0.0=bbb]';
    const error = new NexusClientError(422, 'invalid_input', 'refused', {
      code: 'apply_refused',
      reason: 'approval_pins_unverifiable',
      approval_id: 'apr_123',
      pin_detail: detail,
    });
    expect(applyRefusalMessage(error)).toBe(
      `The frozen snapshot's pins are invalid: ${detail}. Select another valid snapshot, or edit the candidate, re-simulate and approve a new one.`,
    );
  });

  it('redacts absolute paths from an invalid-record detail', () => {
    const error = new NexusClientError(422, 'invalid_input', 'refused', {
      code: 'apply_refused',
      reason: 'approval_pins_unverifiable',
      approval_id: 'apr_123',
      pin_detail: 'the recorded pins do not decode: /home/creator/secret/pins.json is malformed',
    });
    const message = applyRefusalMessage(error);
    expect(message).toContain('[path] is malformed');
    expect(message).not.toContain('/home/creator/secret');
  });

  it('keeps the message of an untyped (transport) failure', () => {
    const error = new NexusClientError(0, 'transport_unreachable', 'Daemon is not reachable.');
    expect(applyRefusalMessage(error)).toBe('Daemon is not reachable.');
  });
});

describe('ApproveDisclosure — apply on an approved snapshot (compose path)', () => {
  it('shows the applied identity the apply response returned, without a reload', () => {
    renderDisclosure({
      approval: { kind: 'approved', snapshot: snapshot() },
      onApply: vi.fn(),
      approvals: [approvalRow()],
      application: {
        kind: 'applied',
        applied: {
          apply_id: 'ap_9',
          approval_id: 'apr_123',
          content_hash: 'hash-3',
          applied_at: '2026-11-14T02:00:00Z',
          supersedes_apply_id: null,
        },
      },
    });
    expect(screen.getByTestId('apply-applied')).toHaveTextContent('ap_9');
    expect(screen.getByTestId('apply-applied')).toHaveTextContent('2026-11-14T02:00:00Z');
    expect(screen.getByTestId('apply-approval')).toHaveTextContent('apr_123');
    expect(screen.getByTestId('apply-content-hash')).toHaveTextContent('hash-3');
  });

  it('renders the localized recovery copy for a typed refusal, not the wire code', () => {
    const error = new NexusClientError(409, 'invalid_input', 'approval apr_123 is already current', {
      code: 'apply_refused',
      reason: 'already_applied',
      apply_id: 'ap_1',
      approval_id: 'apr_123',
    });
    renderDisclosure({
      approval: { kind: 'approved', snapshot: snapshot() },
      onApply: vi.fn(),
      approvals: [approvalRow()],
      application: {
        kind: 'refused',
        message: applyRefusalMessage(error),
        copy: applyRefusalCopy(error),
      },
    });
    expect(screen.getByTestId('apply-refused')).toHaveTextContent(
      'This approval is already the applied identity. Refresh or recheck the applied document, or open the compose/approval view to choose another valid snapshot.',
    );
    expect(screen.getByTestId('apply-refused')).not.toHaveTextContent('already_applied');
    expect(screen.getByTestId('apply-refused')).not.toHaveTextContent('already current');
  });

  it('keeps the apply refusal visible when the approvals refetch returns empty', () => {
    const error = new NexusClientError(409, 'already_applied', 'approval apr_live is already current', {
      code: 'apply_refused',
      reason: 'already_applied',
      apply_id: 'apl_1',
      approval_id: 'apr_live',
    });
    const base = {
      open: true,
      onOpenChange: () => {},
      status: 'ready' as const,
      trajectory: simulationTrajectory(),
      error: null,
      onApprove: () => {},
      onApply: vi.fn(),
      application: {
        kind: 'refused' as const,
        message: applyRefusalMessage(error),
        copy: applyRefusalCopy(error),
      },
    };

    const { rerender } = renderInApp(
      <ApproveDisclosure {...base} approvals={[approvalRow()]} />,
    );
    expect(screen.getByTestId('apply-refused')).toHaveTextContent(
      'already the applied identity',
    );

    rerender(<ApproveDisclosure {...base} approvals={[]} />);
    expect(screen.getByTestId('apply-refused')).toHaveTextContent(
      'already the applied identity',
    );
    expect(screen.getByTestId('apply-targets-empty')).toHaveTextContent(
      'No approval exists yet',
    );
  });

  it('names the pending approval list as the reason Apply is unavailable', () => {
    renderDisclosure({ onApply: vi.fn(), approvals: null, approvalsError: null });
    expect(screen.getByTestId('apply-targets-pending')).toHaveTextContent(
      'Approvals are still loading',
    );
    expect(screen.queryByRole('button', { name: 'Apply snapshot' })).toBeNull();
  });

  it('names the empty approval list as the reason Apply is unavailable', () => {
    renderDisclosure({ onApply: vi.fn(), approvals: [] });
    expect(screen.getByTestId('apply-targets-empty')).toHaveTextContent(
      'No approval exists yet',
    );
    expect(screen.queryByRole('button', { name: 'Apply snapshot' })).toBeNull();
  });

  it('does not claim no approvals while a cached empty list is refetching after approve', () => {
    renderDisclosure({
      approval: { kind: 'approved', snapshot: snapshot() },
      onApply: vi.fn(),
      approvals: [],
      approvalsFetching: true,
    });
    expect(screen.getByTestId('approve-approved')).toHaveTextContent('apr_123');
    expect(screen.getByTestId('apply-targets-refreshing')).toHaveTextContent(
      'Refreshing approvals',
    );
    expect(screen.queryByTestId('apply-targets-empty')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Apply snapshot' })).toBeNull();
  });

  it('re-translates named refusal copy when the locale changes', async () => {
    const error = new NexusClientError(422, 'invalid_input', 'refused', {
      code: 'apply_refused',
      reason: 'pin_unavailable',
      package_id: 'prompt-step',
      package_version: '1.0.0',
      recorded_content_hash: 'aaa',
    });
    renderDisclosure({
      approval: {
        kind: 'refused',
        message: 'Bind slot topic on prompt-step before approval.',
        copy: {
          key: 'strategy.approve.slotUnbound',
          params: { slot: 'topic', pattern: 'prompt-step' },
        },
      },
      onApply: vi.fn(),
      approvals: [approvalRow()],
      application: {
        kind: 'refused',
        message: applyRefusalMessage(error),
        copy: applyRefusalCopy(error),
      },
    });
    expect(screen.getByTestId('approve-refused')).toHaveTextContent(
      'Bind slot topic on prompt-step before approval.',
    );
    expect(screen.getByTestId('apply-refused')).toHaveTextContent(
      'Pattern prompt-step@1.0.0 is unavailable.',
    );

    try {
      await act(async () => {
        await i18n.changeLanguage('zh-CN');
      });
      expect(screen.getByTestId('approve-refused')).toHaveTextContent(
        '请先绑定 prompt-step 上的槽位 topic，然后再批准。',
      );
      expect(screen.getByTestId('apply-refused')).toHaveTextContent(
        '模式 prompt-step@1.0.0 不可用。',
      );
    } finally {
      await act(async () => {
        await i18n.changeLanguage('en');
      });
    }
  });

  it('offers Apply only with a listed approval and passes that target through', () => {
    const onApply = vi.fn();
    renderDisclosure({ approval: { kind: 'approved', snapshot: snapshot() }, onApply });
    expect(screen.queryByRole('button', { name: 'Apply snapshot' })).toBeNull();

    cleanup();
    renderDisclosure({
      approval: { kind: 'approved', snapshot: snapshot() },
      onApply,
      approvals: [approvalRow()],
    });
    fireEvent.click(screen.getByRole('button', { name: 'Apply snapshot' }));
    expect(onApply).toHaveBeenCalledWith(approvalRow());
  });
});
