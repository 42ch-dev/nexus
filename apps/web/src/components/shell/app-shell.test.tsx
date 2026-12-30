/**
 *
 *  - Both entrances render the same shell with different rail contents.
 *  - Locked rail items render disabled with the § Copy reason as tooltip AND
 *    toast (same sentence) and never navigate — the chunk stays unrequested.
 *  - Theme toggle switches light/dark through the existing token mechanism.
 */
import { type ComponentType, act } from 'react';
import { http, HttpResponse } from 'msw';
import { beforeEach, describe, expect, it, vi, type Mock } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Route, Routes } from 'react-router';
import { Globe } from 'lucide-react';

import { AppRail } from '@/components/shell/app-rail';
import { AppModuleRoute, AppShell } from '@/components/shell/app-shell';
import { useNarrativeWorlds } from '@/api/queries';
import { SettingsModalProvider } from '@/components/layout/settings-modal-context';
import { ThemeProvider } from '@/components/theme-provider';
import { i18n } from '@/lib/i18n/config';
import { appsForEntrance, RAIL_LOCK_REASON, type AppDef } from '@/lib/app-registry';
import { isUnlocked } from '@/lib/activation-store';
import { makeQueryClient, renderInApp } from '@/test/test-providers';
import { queryKeys } from '@/lib/nexus/query-keys';
import { useHandlers } from '@/test/msw-server';
import { BrowserClient } from '@/lib/nexus';
import { useSetActiveCreatorId } from '@/lib/active-creator-context';

vi.mock('@/components/canvas/canvas-nav-commands', () => ({
  CanvasNavCommands: () => null,
}));
vi.mock('@/components/command-palette', () => ({
  CommandPalette: () => null,
  openPalette: vi.fn(),
}));
vi.mock('@/components/brand/nexus-logo', () => ({
  NexusLogo: () => <div data-testid="nexus-logo">Nexus</div>,
}));

function useShellHandlers(worlds: Array<{ world_id: string; title: string }> = []) {
  useHandlers(
    http.get('/v1/daemon/creators', () =>
      HttpResponse.json({
        items: [{ creator_id: 'creator-a', display_name: 'Alice' }],
        pagination: { limit: 20, has_more: false },
      }),
    ),
    http.post('/v1/daemon/agent-host/scan', () => HttpResponse.json({ agents: [] })),
    http.get('/v1/daemon/narrative/worlds', () => HttpResponse.json({ worlds })),
  );
}

function renderShell(entrance: 'content-creator' | 'developer' = 'content-creator') {
  window.localStorage.setItem('nexus-entrance', entrance);
  return renderInApp(
    <ThemeProvider>
      <SettingsModalProvider>
        <Routes>
          <Route element={<AppShell />}>
            <Route path="*" element={<div data-testid="outlet">content</div>} />
          </Route>
        </Routes>
      </SettingsModalProvider>
    </ThemeProvider>,
    { activeCreatorId: 'creator-a', client: new BrowserClient() },
  );
}

type MockLoad = Mock<AppDef['load']>;

interface LoadSpies {
  world: MockLoad;
  work: MockLoad;
  session: MockLoad;
}

function injectApps(loads: LoadSpies): readonly AppDef[] {
  const world: AppDef = { id: 'world', label: 'rail.world', icon: Globe, route: '/worlds', load: loads.world };
  return [
    world,
    {
      ...world,
      id: 'work',
      label: 'rail.work',
      route: '/works',
      load: loads.work,
      lockedUntil: 'brief-saved',
      lockReason: RAIL_LOCK_REASON.work,
    },
    {
      ...world,
      id: 'session',
      label: 'rail.session',
      route: '/sessions',
      load: loads.session,
      lockReason: RAIL_LOCK_REASON.session,
    },
  ];
}

function makeLoadSpies(): LoadSpies {
  const make = () => vi.fn<AppDef['load']>(() => Promise.resolve({ default: () => null }));
  return { world: make(), work: make(), session: make() };
}
describe('AppShell', () => {
  beforeEach(async () => {
    window.localStorage.clear();
    window.localStorage.setItem('nexus-web-locale', 'zh-CN');
    document.documentElement.classList.remove('dark');
    await i18n.changeLanguage('zh-CN');
  });

  it('renders the same shell for both entrances with different rail contents', () => {
    useShellHandlers();
    renderShell('content-creator');
    expect(screen.getByTestId('app-shell')).toBeInTheDocument();
    expect(screen.getByTestId('topnav')).toBeInTheDocument();
    for (const id of ['world', 'work', 'session', 'memory']) {
      expect(screen.getByTestId(`rail-item-${id}`)).toBeInTheDocument();
    }
  });

  it('renders the developer rail with hub-first apps and no locks', () => {
    useShellHandlers();
    renderShell('developer');
    for (const id of ['hub', 'harness', 'modules', 'caps', 'characters', 'session']) {
      expect(screen.getByTestId(`rail-item-${id}`)).not.toHaveAttribute('aria-disabled');
    }
  });

  it('shows search disabled in the topnav', () => {
    useShellHandlers();
    renderShell('content-creator');
    expect(screen.getByRole('button', { name: i18n.t('topnav.searchDisabled', { ns: 'shell' }) })).toBeDisabled();
  });

  it('exposes Settings in the mobile nav linking to /settings', () => {
    useShellHandlers();
    renderShell('developer');
    const links = screen.getAllByRole('link').filter(
      (element) => element.getAttribute('href') === '/settings',
    );
    expect(links.length).toBeGreaterThanOrEqual(1);
  });

  it('toggles light/dark theme via the existing token class', async () => {
    useShellHandlers();
    const user = userEvent.setup();
    renderShell('content-creator');
    const themeButton = () => screen.getByRole('button', { name: i18n.t('topnav.theme', { ns: 'shell' }) });
    expect(document.documentElement.classList.contains('dark')).toBe(false);
    await user.click(themeButton());
    await waitFor(() => expect(document.documentElement.classList.contains('dark')).toBe(true));
    await user.click(themeButton());
    await waitFor(() => expect(document.documentElement.classList.contains('dark')).toBe(false));
  });

  it('creator with a world: memory rail item unlocks, session stays locked', async () => {
    useShellHandlers([{ world_id: 'world-1', title: 'World One' }]);
    renderShell('content-creator');
    await waitFor(() =>
      expect(screen.getByTestId('rail-item-memory')).not.toHaveAttribute('aria-disabled'),
    );
    expect(screen.getByTestId('rail-item-memory').tagName).toBe('A');
    expect(screen.getByTestId('rail-item-session')).toHaveAttribute('aria-disabled', 'true');
  });

  it('creator without a world: memory rail item stays locked with the reason copy', async () => {
    useShellHandlers();
    renderShell('content-creator');
    await waitFor(() =>
      expect(screen.getByTestId('rail-item-memory')).toHaveAttribute('aria-disabled', 'true'),
    );
    const memory = screen.getByTestId('rail-item-memory');
    expect(memory).toHaveAttribute('title', '世界开始运转后解锁「记忆」');
    expect(screen.getByTestId('rail-item-session')).toHaveAttribute('aria-disabled', 'true');
  });

  it('navigates from /worlds to /memory via the Memory rail link without hanging on Suspense', async () => {
    useShellHandlers([{ world_id: 'world-1', title: 'World One' }]);
    window.localStorage.setItem('nexus-entrance', 'content-creator');
    const memoryDef = appsForEntrance('content-creator').find((a) => a.id === 'memory')!;
    const originalLoad = memoryDef.load;
    // Delayed chunk load exposes the lazy-identity loop: recreating lazy() on each
    // suspended retry restarts the timer and never commits.
    memoryDef.load = () =>
      new Promise<{ default: ComponentType }>((resolve) =>
        setTimeout(() => resolve({ default: () => <div data-testid="memory-lazy-page">memory</div> }), 30),
      );
    try {
      renderInApp(
        <ThemeProvider>
          <SettingsModalProvider>
            <Routes>
              <Route element={<AppShell />}>
                <Route path="/worlds" element={<AppModuleRoute appId="world" />} />
                <Route path="/memory" element={<AppModuleRoute appId="memory" />} />
              </Route>
            </Routes>
          </SettingsModalProvider>
        </ThemeProvider>,
        { activeCreatorId: 'creator-a', client: new BrowserClient(), initialRouterEntries: ['/worlds'] },
      );
      const memoryLink = await waitFor(() => {
        const item = screen.getByTestId('rail-item-memory');
        expect(item.tagName).toBe('A');
        return item;
      });
      await userEvent.setup().click(memoryLink);
      expect(await screen.findByTestId('memory-lazy-page', undefined, { timeout: 3000 })).toBeInTheDocument();
    } finally {
      memoryDef.load = originalLoad;
    }
  });

  it('switching active creator to one without worlds never unlocks memory from the previous creator cache', async () => {
    let switched = false;
    let finishCreatorB!: () => void;
    const creatorBGate = new Promise<void>((resolve) => {
      finishCreatorB = resolve;
    });
    useHandlers(
      http.get('/v1/daemon/narrative/worlds', async () => {
        if (!switched) {
          return HttpResponse.json({ worlds: [{ world_id: 'world-1', title: 'A World' }] });
        }
        await creatorBGate;
        return HttpResponse.json({ worlds: [] });
      }),
    );
    function SwitchCreator() {
      const setActiveCreatorId = useSetActiveCreatorId();
      return (
        <button type="button" onClick={() => setActiveCreatorId('creator-b')}>
          switch
        </button>
      );
    }
    window.localStorage.setItem('nexus-entrance', 'content-creator');
    renderInApp(
      <ThemeProvider>
        <SettingsModalProvider>
          <Routes>
            <Route element={<AppShell />}>
              <Route path="*" element={<SwitchCreator />} />
            </Route>
          </Routes>
        </SettingsModalProvider>
      </ThemeProvider>,
      { activeCreatorId: 'creator-a', client: new BrowserClient() },
    );
    await waitFor(() => {
      expect(screen.getByTestId('rail-item-memory').tagName).toBe('A');
      expect(window.localStorage.getItem('nexus-activation:creator-a')).toContain('memory');
    });

    switched = true;
    await userEvent.setup().click(screen.getByRole('button', { name: 'switch' }));
    // While B's worlds request is in flight, A's cached list must not unlock B.
    expect(window.localStorage.getItem('nexus-activation:creator-b')).toBeNull();
    expect(screen.getByTestId('rail-item-memory')).toHaveAttribute('aria-disabled', 'true');

    finishCreatorB();
    await waitFor(() =>
      expect(screen.getByTestId('rail-item-memory')).toHaveAttribute('aria-disabled', 'true'),
    );
    expect(window.localStorage.getItem('nexus-activation:creator-b')).toBeNull();
  });

  it('revokes rail and route memory access when worlds empty and restores when worlds return', async () => {
    let currentWorlds = [{ world_id: 'world-1', title: 'World One' }];
    useHandlers(
      http.get('/v1/daemon/narrative/worlds', () => HttpResponse.json({ worlds: currentWorlds })),
    );
    window.localStorage.setItem('nexus-entrance', 'content-creator');
    const memoryDef = appsForEntrance('content-creator').find((a) => a.id === 'memory')!;
    const originalLoad = memoryDef.load;
    memoryDef.load = () =>
      Promise.resolve({ default: () => <div data-testid="memory-lazy-page">memory</div> });
    const qc = makeQueryClient();
    try {
      renderInApp(
        <ThemeProvider>
          <SettingsModalProvider>
            <Routes>
              <Route element={<AppShell />}>
                <Route path="/worlds" element={<div data-testid="world-page">world</div>} />
                <Route path="/memory" element={<AppModuleRoute appId="memory" />} />
              </Route>
            </Routes>
          </SettingsModalProvider>
        </ThemeProvider>,
        {
          activeCreatorId: 'creator-a',
          client: new BrowserClient(),
          initialRouterEntries: ['/memory'],
          queryClient: qc,
        },
      );
      expect(await screen.findByTestId('memory-lazy-page')).toBeInTheDocument();
      await waitFor(() => expect(screen.getByTestId('rail-item-memory').tagName).toBe('A'));
      expect(isUnlocked('creator-a', 'memory')).toBe(true);

      currentWorlds = [];
      await act(async () => {
        await qc.invalidateQueries({ queryKey: queryKeys.memory.worlds() });
      });
      await waitFor(() =>
        expect(screen.getByTestId('rail-item-memory')).toHaveAttribute('aria-disabled', 'true'),
      );
      expect(isUnlocked('creator-a', 'memory')).toBe(false);
      expect(await screen.findByTestId('world-page')).toBeInTheDocument();
      expect(await screen.findByText('世界开始运转后解锁「记忆」')).toBeInTheDocument();
      expect(screen.queryByTestId('memory-lazy-page')).not.toBeInTheDocument();

      currentWorlds = [{ world_id: 'world-1', title: 'World One' }];
      await act(async () => {
        await qc.invalidateQueries({ queryKey: queryKeys.memory.worlds() });
      });
      await waitFor(() => expect(screen.getByTestId('rail-item-memory').tagName).toBe('A'));
      expect(isUnlocked('creator-a', 'memory')).toBe(true);
      await userEvent.setup().click(screen.getByTestId('rail-item-memory'));
      expect(await screen.findByTestId('memory-lazy-page')).toBeInTheDocument();
    } finally {
      memoryDef.load = originalLoad;
    }
  });

  it('keeps a persisted memory unlock while the initial worlds fetch is pending', async () => {
    let releaseWorlds!: () => void;
    const worldsGate = new Promise<void>((resolve) => {
      releaseWorlds = resolve;
    });
    window.localStorage.setItem('nexus-activation:creator-a', JSON.stringify({ memory: true }));
    useHandlers(
      http.get('/v1/daemon/narrative/worlds', async () => {
        await worldsGate;
        return HttpResponse.json({ worlds: [] });
      }),
    );
    renderShell('content-creator');
    await waitFor(() => expect(screen.getByTestId('rail-item-memory').tagName).toBe('A'));
    expect(isUnlocked('creator-a', 'memory')).toBe(true);

    releaseWorlds();
    await waitFor(() =>
      expect(screen.getByTestId('rail-item-memory')).toHaveAttribute('aria-disabled', 'true'),
    );
    expect(isUnlocked('creator-a', 'memory')).toBe(false);
  });

  it('revokes memory after unlock when the worlds fetch fails', async () => {
    let failWorlds = false;
    useHandlers(
      http.get('/v1/daemon/narrative/worlds', () =>
        failWorlds
          ? HttpResponse.json({ error: 'boom' }, { status: 500 })
          : HttpResponse.json({ worlds: [{ world_id: 'world-1', title: 'World One' }] }),
      ),
    );
    const qc = makeQueryClient();
    renderInApp(
      <ThemeProvider>
        <SettingsModalProvider>
          <AppShell />
        </SettingsModalProvider>
      </ThemeProvider>,
      {
        activeCreatorId: 'creator-a',
        client: new BrowserClient(),
        queryClient: qc,
      },
    );
    await waitFor(() => expect(screen.getByTestId('rail-item-memory').tagName).toBe('A'));

    failWorlds = true;
    await act(async () => {
      await qc.invalidateQueries({ queryKey: queryKeys.memory.worlds() });
    });
    await waitFor(() => expect(isUnlocked('creator-a', 'memory')).toBe(false));
    await waitFor(() =>
      expect(screen.getByTestId('rail-item-memory')).toHaveAttribute('aria-disabled', 'true'),
    );
  });

  it('issues a single worlds GET when /memory mounts scoped and unscoped observers', async () => {
    let worldsCalls = 0;
    useHandlers(
      http.get('/v1/daemon/creators', () =>
        HttpResponse.json({
          items: [{ creator_id: 'creator-a', display_name: 'Alice' }],
          pagination: { limit: 20, has_more: false },
        }),
      ),
      http.post('/v1/daemon/agent-host/scan', () => HttpResponse.json({ agents: [] })),
      http.get('/v1/daemon/narrative/worlds', async () => {
        worldsCalls += 1;
        await new Promise((resolve) => setTimeout(resolve, 20));
        return HttpResponse.json({ worlds: [{ world_id: 'world-1', title: 'World One' }] });
      }),
    );
    function UnscopedWorldsObserver() {
      useNarrativeWorlds();
      return <div data-testid="unscoped-memory">memory</div>;
    }
    window.localStorage.setItem('nexus-entrance', 'content-creator');
    renderInApp(
      <ThemeProvider>
        <SettingsModalProvider>
          <Routes>
            <Route element={<AppShell />}>
              <Route path="/memory" element={<UnscopedWorldsObserver />} />
            </Route>
          </Routes>
        </SettingsModalProvider>
      </ThemeProvider>,
      { activeCreatorId: 'creator-a', client: new BrowserClient(), initialRouterEntries: ['/memory'] },
    );
    expect(await screen.findByTestId('unscoped-memory')).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByTestId('rail-item-memory').tagName).toBe('A'),
    );
    expect(worldsCalls).toBe(1);
  });

  it('uses the replacement load function when an app loader is swapped', async () => {
    useShellHandlers([{ world_id: 'world-1', title: 'World One' }]);
    window.localStorage.setItem('nexus-entrance', 'content-creator');
    const memoryDef = appsForEntrance('content-creator').find((a) => a.id === 'memory')!;
    const originalLoad = memoryDef.load;
    const firstLoad = vi.fn<AppDef['load']>(() =>
      Promise.resolve({ default: () => <div data-testid="memory-v1">v1</div> }),
    );
    const secondLoad = vi.fn<AppDef['load']>(() =>
      Promise.resolve({ default: () => <div data-testid="memory-v2">v2</div> }),
    );
    const mount = () =>
      renderInApp(<AppModuleRoute appId="memory" />, {
        activeCreatorId: 'creator-a',
        client: new BrowserClient(),
      });
    try {
      memoryDef.load = firstLoad;
      const first = mount();
      expect(await screen.findByTestId('memory-v1')).toBeInTheDocument();
      first.unmount();

      memoryDef.load = secondLoad;
      const second = mount();
      expect(await screen.findByTestId('memory-v2')).toBeInTheDocument();
      expect(firstLoad).toHaveBeenCalledTimes(1);
      expect(secondLoad).toHaveBeenCalledTimes(1);
      second.unmount();
    } finally {
      memoryDef.load = originalLoad;
    }
  });
});

describe('AppRail — progressive activation', () => {
  beforeEach(async () => {
    window.localStorage.clear();
    window.localStorage.setItem('nexus-web-locale', 'zh-CN');
    await i18n.changeLanguage('zh-CN');
  });

  it('locked items render disabled with the reason and never request the chunk', async () => {
    useShellHandlers();
    const user = userEvent.setup();
    const loads = makeLoadSpies();
    renderInApp(
      <Routes>
        <Route path="/worlds" element={<div data-testid="world-page">world</div>} />
        <Route path="/works" element={<div data-testid="work-page">work</div>} />
        <Route path="/sessions" element={<div data-testid="session-page">session</div>} />
        <Route path="*" element={<AppRail apps={injectApps(loads)} />} />
      </Routes>,
      { activeCreatorId: 'creator-a', initialRouterEntries: ['/'] },
    );

    const work = screen.getByTestId('rail-item-work');
    expect(work).toHaveAttribute('aria-disabled', 'true');
    expect(work).toHaveAttribute('title', '完成 Brief 后解锁「作品」');

    await user.click(work);
    expect(await screen.findByText('完成 Brief 后解锁「作品」')).toBeInTheDocument();
    expect(loads.work).not.toHaveBeenCalled();
    expect(loads.session).not.toHaveBeenCalled();

    const session = screen.getByTestId('rail-item-session');
    expect(session).toHaveAttribute('title', '创建作品后解锁「会话」');
    await user.click(session);
    expect(await screen.findByText('创建作品后解锁「会话」')).toBeInTheDocument();
    expect(loads.session).not.toHaveBeenCalled();
  });

  it('renders locked-item reasons in English when the locale is en', async () => {
    window.localStorage.setItem('nexus-web-locale', 'en');
    await i18n.changeLanguage('en');
    useShellHandlers();
    const user = userEvent.setup();
    const loads = makeLoadSpies();
    renderInApp(
      <Routes>
        <Route path="*" element={<AppRail apps={injectApps(loads)} />} />
      </Routes>,
      { activeCreatorId: 'creator-a', initialRouterEntries: ['/'] },
    );

    const work = screen.getByTestId('rail-item-work');
    expect(work).toHaveAttribute('title', 'Works unlock once you complete the Brief');
    await user.click(work);
    expect(
      await screen.findByText('Works unlock once you complete the Brief'),
    ).toBeInTheDocument();
    const session = screen.getByTestId('rail-item-session');
    expect(session).toHaveAttribute('title', 'Sessions unlock once you create a Work');
  });

  it('unlocked items navigate to their route', async () => {
    useShellHandlers();
    const user = userEvent.setup();
    const loads = makeLoadSpies();
    renderInApp(
      <Routes>
        <Route path="/worlds" element={<div data-testid="world-page">world</div>} />
        <Route path="*" element={<AppRail apps={injectApps(loads)} />} />
      </Routes>,
      { activeCreatorId: 'creator-a', initialRouterEntries: ['/'] },
    );
    await user.click(screen.getByTestId('rail-item-world'));
    expect(await screen.findByTestId('world-page')).toBeInTheDocument();
  });
});
