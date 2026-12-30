import { renderHook } from '@testing-library/react';
import { act } from 'react';
import { beforeEach, describe, expect, it } from 'vitest';

import { isUnlocked, revoke, unlock, useActivation } from '@/lib/activation-store';

const KEY = 'nexus-activation:creator-a';

beforeEach(() => {
  window.localStorage.clear();
});

describe('activation store', () => {
  it('locks every app for a creator with no persisted state', () => {
    expect(isUnlocked('creator-a', 'work')).toBe(false);
    expect(isUnlocked('creator-a', 'session')).toBe(false);
    expect(isUnlocked(null, 'work')).toBe(false);
  });

  it('persists the brief-saved unlock under the per-creator key', () => {
    unlock('creator-a', 'work');
    expect(window.localStorage.getItem(KEY)).toBe(JSON.stringify({ work: true }));
    expect(isUnlocked('creator-a', 'work')).toBe(true);
    expect(isUnlocked('creator-b', 'work')).toBe(false);
  });

  it('accepts a persisted map written before mount', () => {
    window.localStorage.setItem(KEY, JSON.stringify({ work: true }));
    expect(isUnlocked('creator-a', 'work')).toBe(true);
  });

  it('persists the world-exists unlock for memory under the per-creator key', () => {
    unlock('creator-a', 'memory');
    expect(window.localStorage.getItem(KEY)).toBe(JSON.stringify({ memory: true }));
    expect(isUnlocked('creator-a', 'memory')).toBe(true);
    expect(isUnlocked('creator-b', 'memory')).toBe(false);
  });

  it('refuses to write unlocks with no unlock path (session/world literal lock, D17/R4)', () => {
    unlock('creator-a', 'session');
    unlock('creator-a', 'world');
    expect(window.localStorage.getItem(KEY)).toBeNull();
    expect(isUnlocked('creator-a', 'session')).toBe(false);
  });

  it('useActivation re-renders when the same tab unlocks', () => {
    const { result } = renderHook(() => useActivation('creator-a'));
    expect(result.current.isUnlocked('work')).toBe(false);
    act(() => unlock('creator-a', 'work'));
    expect(result.current.isUnlocked('work')).toBe(true);
  });

  it('useActivation re-renders on a cross-tab storage event (QC S: version bump)', () => {
    const { result } = renderHook(() => useActivation('creator-a'));
    expect(result.current.isUnlocked('work')).toBe(false);
    act(() => {
      window.localStorage.setItem(KEY, JSON.stringify({ work: true }));
      window.dispatchEvent(new StorageEvent('storage', { key: KEY }));
    });
    expect(result.current.isUnlocked('work')).toBe(true);
  });

  it('revoke removes only the target app and notifies subscribers', () => {
    unlock('creator-a', 'work');
    unlock('creator-a', 'memory');
    const { result } = renderHook(() => useActivation('creator-a'));
    expect(result.current.isUnlocked('memory')).toBe(true);

    act(() => revoke('creator-a', 'memory'));
    expect(result.current.isUnlocked('memory')).toBe(false);
    expect(result.current.isUnlocked('work')).toBe(true);
    expect(isUnlocked('creator-b', 'memory')).toBe(false);
    expect(window.localStorage.getItem(KEY)).toBe(JSON.stringify({ work: true }));

    act(() => revoke('creator-a', 'work'));
    expect(window.localStorage.getItem(KEY)).toBeNull();
  });

  it('revoke ignores non-writable app ids and locked apps without writing', () => {
    unlock('creator-a', 'work');
    const before = window.localStorage.getItem(KEY);
    revoke('creator-a', 'session');
    revoke('creator-a', 'world');
    revoke('creator-a', 'memory');
    expect(window.localStorage.getItem(KEY)).toBe(before);
    expect(isUnlocked('creator-a', 'work')).toBe(true);
  });
});
