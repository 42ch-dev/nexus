/**
 *
 * One rail item = one app = one route-level lazy chunk. `load` factories are
 * dynamic imports resolved through `React.lazy` at the route boundary
 * (precedent: the React.lazy route splits in `App.tsx`); a locked app's
 * factory must never be invoked, so its chunk is never requested. `label`
 * carries the `shell` i18n key rendered by the rail.
 *
 * `lockedUntil` maps 作品 (`brief-saved`) and 记忆 (`world-exists`) to the
 * activation store; 会话 carries a `rail.lockReason.*` `shell`-namespace i18n
 * key with NO `lockedUntil` member and NO unlock path (compass D17).
 */
import type { ComponentType } from 'react';
import {
  Boxes,
  BrainCircuit,
  Cpu,
  Globe,
  Layers,
  LayoutDashboard,
  Play,
  Users,
  Workflow,
} from 'lucide-react';

import type { EntranceId } from '@/components/layout/entrance-registry';

export type AppId =
  | 'world'
  | 'work'
  | 'session'
  | 'memory'
  | 'hub'
  | 'harness'
  | 'modules'
  | 'caps'
  | 'characters';

export interface AppDef {
  id: AppId;
  /** `shell` namespace i18n key for the rail label. */
  label: string;
  icon: ComponentType<{ className?: string }>;
  route: string;
  /** Route-level chunk; invoked only when the app is unlocked and rendered. */
  load: () => Promise<{ default: ComponentType }>;
  /** Unlock event persisted in the activation store; absent = literal lock. */
  lockedUntil?: 'brief-saved' | 'world-exists';
  /** `shell` namespace i18n key for the locked reason. Absent = never locked. */
  lockReason?: string;
}

/** Rail lock reasons — `shell` namespace i18n keys under `rail.lockReason`. */
export const RAIL_LOCK_REASON = {
  work: 'rail.lockReason.work',
  session: 'rail.lockReason.session',
  memory: 'rail.lockReason.memory',
} as const;

const CREATOR_APPS: readonly AppDef[] = [
  {
    id: 'world',
    label: 'rail.world',
    icon: Globe,
    route: '/worlds',
    load: () =>
      import('@/pages/creator-hub-page').then((m) => ({ default: m.CreatorHubPage })),
  },
  {
    id: 'work',
    label: 'rail.work',
    icon: Layers,
    route: '/works',
    load: () =>
      import('@/pages/creator-hub-page').then((m) => ({ default: m.CreatorHubPage })),
    lockedUntil: 'brief-saved',
    lockReason: RAIL_LOCK_REASON.work,
  },
  {
    id: 'session',
    label: 'rail.session',
    icon: Play,
    route: '/sessions',
    load: () =>
      import('@/components/developer/sessions-page').then((m) => ({
        default: m.SessionsPage,
      })),
    lockReason: RAIL_LOCK_REASON.session,
  },
  {
    id: 'memory',
    label: 'rail.memory',
    icon: BrainCircuit,
    route: '/memory',
    load: () => import('@/pages/memory-page').then((m) => ({ default: m.MemoryPage })),
    lockedUntil: 'world-exists',
    lockReason: RAIL_LOCK_REASON.memory,
  },
];

const DEVELOPER_APPS: readonly AppDef[] = [
  {
    id: 'hub',
    label: 'rail.hub',
    icon: LayoutDashboard,
    route: '/developer',
    load: () =>
      import('@/components/developer/hub-page').then((m) => ({ default: m.HubPage })),
  },
  {
    id: 'harness',
    label: 'rail.harness',
    icon: Workflow,
    route: '/strategies',
    load: () =>
      import('@/components/harness/harness-page').then((m) => ({ default: m.HarnessPage })),
  },
  {
    id: 'modules',
    label: 'rail.modules',
    icon: Boxes,
    route: '/modules',
    load: () =>
      import('@/components/developer/modules-page').then((m) => ({ default: m.ModulesPage })),
  },
  {
    id: 'caps',
    label: 'rail.caps',
    icon: Cpu,
    route: '/capabilities',
    load: () =>
      import('@/components/developer/capabilities-page').then((m) => ({
        default: m.CapabilitiesPage,
      })),
  },
  {
    id: 'characters',
    label: 'rail.characters',
    icon: Users,
    route: '/characters',
    load: () =>
      import('@/components/developer/characters-page').then((m) => ({
        default: m.CharactersPage,
      })),
  },
  {
    id: 'session',
    label: 'rail.session',
    icon: Play,
    route: '/sessions',
    load: () =>
      import('@/components/developer/sessions-page').then((m) => ({
        default: m.SessionsPage,
      })),
  },
];

export function appsForEntrance(entrance: EntranceId): readonly AppDef[] {
  return entrance === 'developer' ? DEVELOPER_APPS : CREATOR_APPS;
}

/**
 * Locked-state resolution. Apps with `lockedUntil` (`brief-saved`,
 * `world-exists`) consult the activation store; apps carrying a
 * `RAIL_LOCK_REASON` i18n key without `lockedUntil` stay locked (D17).
 */
export function isAppLocked(app: AppDef, unlocked: (appId: AppId) => boolean): boolean {
  if (!app.lockReason) return false;
  if (app.lockedUntil) return !unlocked(app.id);
  return true;
}
