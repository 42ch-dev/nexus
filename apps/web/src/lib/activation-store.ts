/**
 * Per-creator progressive activation store (plan v1219 § Shared interfaces 1).
 *
 * Local-only unlock state persisted in `localStorage` under
 * `nexus-activation:<creator_id>` as a JSON map `AppId → true`. Only the
 * `brief-saved` (→ `work`) and `world-exists` (→ `memory`) events are written
 * (compass D8/D17/D26, R4); 会话 has no unlock path and its rail row carries
 * literal copy. shortcut: local-only, not synced across browsers. upgrade: a
 * service-side store (a new wire contract, PM decision) when a module rebuild
 * requires cross-browser activation.
 */
import { useCallback, useSyncExternalStore } from 'react';

import type { AppId } from '@/lib/app-registry';

const STORAGE_PREFIX = 'nexus-activation:';

/** App ids writable by an unlock event (`work` brief-saved, `memory` world-exists). */
const WRITABLE_APP_IDS: Partial<Record<AppId, true>> = { work: true, memory: true };

const CHANGE_EVENT = 'nexus-activation-change';

let version = 0;

function storageKey(creatorId: string): string {
  return `${STORAGE_PREFIX}${creatorId}`;
}

function readMap(creatorId: string | null): Record<string, true> {
  if (!creatorId || typeof window === 'undefined') return {};
  try {
    const raw = window.localStorage.getItem(storageKey(creatorId));
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    return parsed as Record<string, true>;
  } catch {
    return {};
  }
}

function bumpVersion(): void {
  version += 1;
  if (typeof window !== 'undefined') {
    window.dispatchEvent(new Event(CHANGE_EVENT));
  }
}

/** True when the creator has unlocked the app locally. Unknown creators/apps → locked. */
export function isUnlocked(creatorId: string | null, appId: AppId): boolean {
  return readMap(creatorId)[appId] === true;
}

/**
 * Persist an unlock for the creator. Only `work` (`brief-saved`) and `memory`
 * (`world-exists`) are writable; any other app id (e.g. `session`, `world`) is
 * a deliberate no-op (D17, R4).
 */
export function unlock(creatorId: string, appId: AppId): void {
  if (!WRITABLE_APP_IDS[appId]) return;
  const map = readMap(creatorId);
  if (map[appId] === true) return;
  map[appId] = true;
  try {
    window.localStorage.setItem(storageKey(creatorId), JSON.stringify(map));
  } catch {
  }
  bumpVersion();
}

/**
 * Revoke a writable unlock (`memory` when the creator's worlds list settles
 * empty/errored). Keeps any other unlocked app and is a no-op for non-writable
 * app ids or apps that are not currently unlocked.
 */
export function revoke(creatorId: string, appId: AppId): void {
  if (!WRITABLE_APP_IDS[appId]) return;
  const map = readMap(creatorId);
  if (map[appId] !== true) return;
  delete map[appId];
  try {
    if (Object.keys(map).length === 0) {
      window.localStorage.removeItem(storageKey(creatorId));
    } else {
      window.localStorage.setItem(storageKey(creatorId), JSON.stringify(map));
    }
  } catch {
  }
  bumpVersion();
}

function subscribe(onStoreChange: () => void): () => void {
  const onStorage = (event: StorageEvent) => {
    if (event.key?.startsWith(STORAGE_PREFIX)) bumpVersion();
  };
  window.addEventListener(CHANGE_EVENT, onStoreChange);
  window.addEventListener('storage', onStorage);
  return () => {
    window.removeEventListener(CHANGE_EVENT, onStoreChange);
    window.removeEventListener('storage', onStorage);
  };
}

/**
 * React binding for the activation store. Re-renders subscribers when any
 * creator's activation state changes (same-tab unlock or cross-tab storage).
 */
export function useActivation(creatorId: string | null): {
  isUnlocked: (appId: AppId) => boolean;
} {
  useSyncExternalStore(subscribe, () => version, () => version);
  return {
    isUnlocked: useCallback((appId: AppId) => isUnlocked(creatorId, appId), [creatorId, version]),
  };
}
