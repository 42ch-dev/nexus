/**
 *
 * Tests inject a registry whose `load` factories are spies and assert:
 *  - a locked app's factory is NEVER invoked and its chunk stays unrequested —
 *    the route redirects to the first unlocked app with the § Copy reason as toast;
 *  - an unlocked app's factory resolves and its element renders.
 */
import { http, HttpResponse } from 'msw';
import { beforeEach, describe, expect, it, vi, type Mock } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import { Route, Routes } from 'react-router';
import { Globe } from 'lucide-react';

import { AppModuleRoute } from '@/components/shell/app-shell';
import { i18n } from '@/lib/i18n/config';
import {
  isAppLocked,
  RAIL_LOCK_REASON,
  type AppDef,
  type AppId,
} from '@/lib/app-registry';
import type * as AppRegistryModule from '@/lib/app-registry';
import { renderInApp } from '@/test/test-providers';
import { useHandlers } from '@/test/msw-server';
import { BrowserClient } from '@/lib/nexus';

const loadSpy: Mock<AppDef['load']> = vi.fn(() =>
  Promise.resolve({ default: () => <div data-testid="work-module">work module</div> }),
);

const memoryLoadSpy: Mock<AppDef['load']> = vi.fn(() =>
  Promise.resolve({ default: () => <div data-testid="memory-module">memory module</div> }),
);
const sessionLoadSpy: Mock<AppDef['load']> = vi.fn(() =>
  Promise.resolve({ default: () => <div data-testid="session-module">session module</div> }),
);
const harnessLoadSpy: Mock<AppDef['load']> = vi.fn(
  () => new Promise<{ default: () => React.JSX.Element }>(() => {}),
);

const registryApps: readonly AppDef[] = [
  { id: 'world', label: 'rail.world', icon: Globe, route: '/worlds', load: loadSpy },
  {
    id: 'work',
    label: 'rail.work',
    icon: Globe,
    route: '/works',
    load: loadSpy,
    lockedUntil: 'brief-saved',
    lockReason: RAIL_LOCK_REASON.work,
  },
  {
    id: 'memory',
    label: 'rail.memory',
    icon: Globe,
    route: '/memory',
    load: memoryLoadSpy,
    lockedUntil: 'world-exists',
    lockReason: RAIL_LOCK_REASON.memory,
  },
  {
    id: 'session',
    label: 'rail.session',
    icon: Globe,
    route: '/sessions',
    load: sessionLoadSpy,
    lockReason: RAIL_LOCK_REASON.session,
  },
  {
    id: 'harness',
    label: 'rail.harness',
    icon: Globe,
    route: '/strategies',
    load: harnessLoadSpy,
  },
];

vi.mock('@/lib/app-registry', async (importOriginal) => {
  const actual = await importOriginal<typeof AppRegistryModule>();
  return {
    ...actual,
    appsForEntrance: (_entrance: unknown) => registryApps,
  };
});

function renderRoute(appId: AppId) {
  return renderInApp(
    <Routes>
      <Route path="/works" element={<AppModuleRoute appId={appId} />} />
      <Route path="/worlds" element={<div data-testid="world-page">world</div>} />
    </Routes>,
    { activeCreatorId: 'creator-a', initialRouterEntries: ['/works'], client: new BrowserClient() },
  );
}

describe('AppModuleRoute — progressive activation lazy boundary', () => {
  beforeEach(async () => {
    window.localStorage.clear();
    window.localStorage.setItem('nexus-web-locale', 'zh-CN');
    loadSpy.mockClear();
    memoryLoadSpy.mockClear();
    sessionLoadSpy.mockClear();
    harnessLoadSpy.mockClear();
    await i18n.changeLanguage('zh-CN');
    useHandlers(
      http.get('/v1/daemon/creators', () =>
        HttpResponse.json({ items: [], pagination: { limit: 20, has_more: false } }),
      ),
      http.get('/v1/daemon/narrative/worlds', () => HttpResponse.json({ worlds: [] })),
    );
  });

  it('never invokes the factory for a locked app; redirects with the reason toast', async () => {
    renderRoute('work');
    expect(await screen.findByTestId('world-page')).toBeInTheDocument();
    expect(loadSpy).not.toHaveBeenCalled();
    expect(await screen.findByText('完成 Brief 后解锁「作品」')).toBeInTheDocument();
  });

  it('resolves the factory and renders the element once unlocked', async () => {
    window.localStorage.setItem(
      'nexus-activation:creator-a',
      JSON.stringify({ work: true }),
    );
    renderRoute('work');
    expect(await screen.findByTestId('work-module')).toBeInTheDocument();
    expect(loadSpy).toHaveBeenCalledTimes(1);
  });

  it('registry contract sanity: brief-saved and world-exists apps consult the store', () => {
    const work = registryApps.find((a) => a.id === 'work')!;
    const memory = registryApps.find((a) => a.id === 'memory')!;
    expect(isAppLocked(work, () => false)).toBe(true);
    expect(isAppLocked(work, () => true)).toBe(false);
    expect(isAppLocked(memory, () => false)).toBe(true);
    expect(isAppLocked(memory, () => true)).toBe(false);
  });

  function renderMemoryOrSession(appId: AppId, path: string) {
    return renderInApp(
      <Routes>
        <Route path={path} element={<AppModuleRoute appId={appId} />} />
        <Route path="/worlds" element={<div data-testid="world-page">world</div>} />
      </Routes>,
      { activeCreatorId: 'creator-a', initialRouterEntries: [path], client: new BrowserClient() },
    );
  }

  it('creator with a world: /memory resolves unlocked and renders the memory element', async () => {
    useHandlers(
      http.get('/v1/daemon/narrative/worlds', () =>
        HttpResponse.json({ worlds: [{ world_id: 'world-1', title: 'World One' }] }),
      ),
    );
    renderMemoryOrSession('memory', '/memory');
    expect(await screen.findByTestId('memory-module')).toBeInTheDocument();
    expect(memoryLoadSpy).toHaveBeenCalledTimes(1);
    expect(window.localStorage.getItem('nexus-activation:creator-a')).toContain('memory');
    expect(screen.queryByText('世界开始运转后解锁「记忆」')).not.toBeInTheDocument();
  });

  it('creator without a world: /memory redirects with the lock toast and never loads the chunk', async () => {
    renderMemoryOrSession('memory', '/memory');
    expect(await screen.findByTestId('world-page')).toBeInTheDocument();
    expect(await screen.findByText('世界开始运转后解锁「记忆」')).toBeInTheDocument();
    expect(memoryLoadSpy).not.toHaveBeenCalled();
  });

  it('locks /memory on fresh empty or failing worlds despite a persisted unlock', async () => {
    window.localStorage.setItem(
      'nexus-activation:creator-a',
      JSON.stringify({ memory: true }),
    );
    const empty = renderMemoryOrSession('memory', '/memory');
    expect(await screen.findByTestId('world-page')).toBeInTheDocument();
    expect(memoryLoadSpy).not.toHaveBeenCalled();
    empty.unmount();

    useHandlers(
      http.get('/v1/daemon/narrative/worlds', () =>
        HttpResponse.json({ error: 'boom' }, { status: 500 }),
      ),
    );
    renderMemoryOrSession('memory', '/memory');
    expect(await screen.findByTestId('world-page')).toBeInTheDocument();
    expect(memoryLoadSpy).not.toHaveBeenCalled();
  });

  it('reuses one lazy boundary per app id across mounts while its chunk is pending', async () => {
    const mount = () =>
      renderInApp(<AppModuleRoute appId="harness" />, {
        activeCreatorId: 'creator-a',
        client: new BrowserClient(),
      });
    const first = mount();
    await waitFor(() => expect(harnessLoadSpy).toHaveBeenCalledTimes(1));
    first.unmount();
    const second = mount();
    await waitFor(() => expect(harnessLoadSpy).toHaveBeenCalledTimes(1));
    second.unmount();
  });

  it('session stays literal locked even for a creator with a world', async () => {
    useHandlers(
      http.get('/v1/daemon/narrative/worlds', () =>
        HttpResponse.json({ worlds: [{ world_id: 'world-1', title: 'World One' }] }),
      ),
    );
    renderMemoryOrSession('session', '/sessions');
    expect(await screen.findByTestId('world-page')).toBeInTheDocument();
    expect(await screen.findByText('创建作品后解锁「会话」')).toBeInTheDocument();
    expect(sessionLoadSpy).not.toHaveBeenCalled();
  });
});
