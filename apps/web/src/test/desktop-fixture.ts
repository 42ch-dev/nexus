import { vi } from 'vitest';

import type { DesktopCapabilities } from '@/lib/nexus/desktop-capabilities';

export function makeDesktop(overrides: Partial<DesktopCapabilities> = {}): DesktopCapabilities {
  return {
    openWith: vi.fn().mockResolvedValue(undefined),
    openExternalUrl: vi.fn().mockResolvedValue(undefined),
    revealInFinder: vi.fn().mockResolvedValue(undefined),
    getDaemonStatus: vi.fn().mockResolvedValue({ state: 'running', port: 8420 }),
    onDaemonStatusChanged: vi.fn().mockResolvedValue(() => {}),
    startDaemon: vi.fn().mockResolvedValue(undefined),
    stopDaemon: vi.fn().mockResolvedValue(undefined),
    restartDaemon: vi.fn().mockResolvedValue(undefined),
    resetLocalDatabase: vi.fn().mockResolvedValue({ status: 'confirmed' }),
    pickDirectory: vi.fn().mockResolvedValue(null),
    setWorkspacePath: vi.fn().mockResolvedValue(undefined),
    getSetupCompleted: vi.fn().mockResolvedValue(true),
    setSetupCompleted: vi.fn().mockResolvedValue(undefined),
    getEntrance: vi.fn().mockResolvedValue('content-creator'),
    setEntrance: vi.fn().mockResolvedValue(undefined),
    setAgentProfile: vi.fn().mockResolvedValue(undefined),
    getAgentProfile: vi.fn().mockResolvedValue(null),
    switchActiveCreator: vi.fn().mockResolvedValue('/tmp/nexus'),
    getWorkspaceRoot: vi.fn().mockResolvedValue('/tmp/nexus'),
    toggleMaximizeWindow: vi.fn().mockResolvedValue(undefined),
    ...overrides,
  };
}
