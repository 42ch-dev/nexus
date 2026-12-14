#!/usr/bin/env node
/**
 *
 * The standalone service replaces the obsolete native-host-only origins with exactly
 * the frozen desktop app origin `nexus://app`, keeps loopback/Vite/browser
 * origins and the explicit env escape hatch, and relaxes nothing: a foreign
 * origin, a near-miss loopback origin and a literal `null` origin are denied
 * before any handler runs.
 */
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import http from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test, { after } from 'node:test';
import { fileURLToPath } from 'node:url';

const serviceRoot = join(dirname(fileURLToPath(import.meta.url)), '..');
const tempDirs = [];

after(() => {
  for (const dir of tempDirs) rmSync(dir, { recursive: true, force: true });
});

function tempHome() {
  const home = mkdtempSync(join(tmpdir(), 'nexus-origin-'));
  tempDirs.push(home);
  return home;
}

function request(url, { method = 'GET', headers = {}, body } = {}) {
  return new Promise((resolveRequest, rejectRequest) => {
    const req = http.request(url, { method, headers }, (res) => {
      const chunks = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => {
        const text = Buffer.concat(chunks).toString('utf8');
        let payload = null;
        if (text.length > 0) {
          try {
            payload = JSON.parse(text);
          } catch {
            payload = null;
          }
        }
        resolveRequest({ status: res.statusCode, headers: res.headers, text, payload });
      });
    });
    req.on('error', rejectRequest);
    if (body !== undefined) req.write(body);
    req.end();
  });
}

async function startServer(overrides = {}, configOverrides = {}) {
  const { resolveServiceConfig } = await import(join(serviceRoot, 'dist/config.js'));
  const { AuthSessionStore } = await import(join(serviceRoot, 'dist/auth-session.js'));
  const { createServiceServer, listenServer } = await import(join(serviceRoot, 'dist/server.js'));
  const config = {
    ...resolveServiceConfig({
      home: tempHome(),
      host: '127.0.0.1',
      port: 0,
      allowRemote: false,
    }),
    ...configOverrides,
  };
  const service = {
    startedAt: new Date().toISOString(),
    tlsFingerprint: null,
    workspaceInitialized: false,
    ...overrides,
  };
  const sessions = new AuthSessionStore();
  const created = createServiceServer(config, service, async () => ({
    state: 'closed',
    cleanup_confirmed: true,
    pending_operations: [],
  }), sessions);
  const endpoint = await listenServer(created.server, config);
  return {
    config,
    sessions,
    url: endpoint.url,
    close: () => new Promise((resolve) => {
      created.server.closeAllConnections();
      created.server.close(() => resolve());
    }),
  };
}

test('the allowlist is exactly the desktop origin plus loopback/Vite origins', async () => {
  const { resolveAllowedOrigins, DESKTOP_APP_ORIGIN } = await import(join(serviceRoot, 'dist/config.js'));
  assert.equal(DESKTOP_APP_ORIGIN, 'nexus://app');
  const origins = resolveAllowedOrigins(8420, '127.0.0.1');
  assert.deepEqual(
    [...origins].sort((a, b) => (a > b ? 1 : a < b ? -1 : 0)),
    [
      'http://127.0.0.1:5173',
      'http://127.0.0.1:8420',
      'http://localhost:5173',
      'http://localhost:8420',
      'nexus://app',
    ],
  );
  assert.equal(origins.includes('*'), false);
  assert.equal(origins.includes('null'), false);

  const previous = process.env.NEXUS_DAEMON_ALLOWED_ORIGINS;
  process.env.NEXUS_DAEMON_ALLOWED_ORIGINS = 'https://studio.example, not-a-url';
  try {
    const extended = resolveAllowedOrigins(8420, '127.0.0.1');
    assert.deepEqual(
      [...extended].sort((a, b) => (a > b ? 1 : a < b ? -1 : 0)),
      [...origins, 'https://studio.example'].sort((a, b) => (a > b ? 1 : a < b ? -1 : 0)),
    );
  } finally {
    if (previous === undefined) delete process.env.NEXUS_DAEMON_ALLOWED_ORIGINS;
    else process.env.NEXUS_DAEMON_ALLOWED_ORIGINS = previous;
  }
});

test('exactly the desktop app origin is admitted, and the response is CORS-scoped to it', async (t) => {
  const server = await startServer();
  t.after(() => server.close());
  const allowed = await request(`${server.url}/v1/daemon/runtime/health`, {
    headers: { Origin: 'nexus://app' },
  });
  assert.equal(allowed.status, 200, allowed.text);
  assert.equal(allowed.headers['access-control-allow-origin'], 'nexus://app');
  assert.equal(allowed.headers.vary, 'Origin');
});

test('foreign, near-miss and null origins are denied before the handler', async (t) => {
  const server = await startServer();
  t.after(() => server.close());
  const denied = [
    'https://evil.example',
    'http://localhost:9999',
    'nexus://app:8080',
    'null',
  ];
  for (const origin of denied) {
    const response = await request(`${server.url}/v1/daemon/runtime/health`, { headers: { Origin: origin } });
    assert.equal(response.status, 403, `${origin}: ${response.text}`);
    assert.equal(response.payload.error.code, 'forbidden');
    assert.deepEqual(response.payload.error.details, { resource: 'origin' });
    assert.equal(response.headers['access-control-allow-origin'], undefined);
  }
});

test('a non-browser client without an Origin header keeps its retained access', async (t) => {
  const server = await startServer();
  t.after(() => server.close());
  const response = await request(`${server.url}/v1/daemon/runtime/health`);
  assert.equal(response.status, 200, response.text);
  assert.equal(response.headers['access-control-allow-origin'], undefined);
});

test('a Host-only Origin is denied without bootstrap proof', async (t) => {
  const server = await startServer();
  t.after(() => server.close());
  const lanHost = '192.168.50.7:8421';
  const response = await request(`${server.url}/v1/daemon/workspace/active`, {
    method: 'POST',
    headers: { Host: lanHost, Origin: `http://${lanHost}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({ creator_id: 'ctr_a', workspace_slug: 'default' }),
  });
  assert.equal(response.status, 403, response.text);
  assert.equal(response.payload.error.code, 'forbidden');
  assert.deepEqual(response.payload.error.details, { resource: 'origin' });
});

test('a recovered API key writes same-origin after the session expired', async (t) => {
  const apiKey = 'recovery-key';
  const server = await startServer({
    workspaceInitialized: true,
    core: {
      selectWorkspace: async (request) => ({
        creator_id: request.creator_id ?? 'ctr_a',
        workspace_slug: request.workspace_slug,
      }),
    },
  }, { apiKey });
  t.after(() => server.close());
  const lanHost = '192.168.50.7:8421';
  const accepted = await request(`${server.url}/v1/daemon/workspace/active`, {
    method: 'POST',
    headers: { Host: lanHost, Origin: `http://${lanHost}`, 'X-API-Key': apiKey, 'Content-Type': 'application/json' },
    body: JSON.stringify({ creator_id: 'ctr_a', workspace_slug: 'default' }),
  });
  assert.equal(accepted.status, 200, accepted.text);
  assert.deepEqual(accepted.payload, { creator_id: 'ctr_a', workspace_slug: 'default' });
});

test('an API key does not admit a cross-authority Origin', async (t) => {
  const apiKey = 'recovery-key';
  const server = await startServer({}, { apiKey });
  t.after(() => server.close());
  const rejected = await request(`${server.url}/v1/daemon/workspace/active`, {
    method: 'POST',
    headers: { Host: '192.168.50.7:8421', Origin: 'http://192.168.50.8:8421', 'X-API-Key': apiKey, 'Content-Type': 'application/json' },
    body: JSON.stringify({ creator_id: 'ctr_a', workspace_slug: 'default' }),
  });
  assert.equal(rejected.status, 403, rejected.text);
  assert.equal(rejected.payload.error.code, 'forbidden');
  assert.deepEqual(rejected.payload.error.details, { resource: 'origin' });
});

test('the service-served SPA is admitted same-origin on a LAN-style Host after bootstrap', async (t) => {
  const server = await startServer({
    workspaceInitialized: true,
    core: {
      selectWorkspace: async (request) => ({
        creator_id: request.creator_id ?? 'ctr_a',
        workspace_slug: request.workspace_slug,
      }),
    },
  });
  t.after(() => server.close());
  const lanHost = '192.168.50.7:8421';
  const bootstrap = await request(
    `${server.url}/__bootstrap?token=${server.sessions.mintToken()}`,
    { headers: { Host: lanHost } },
  );
  assert.equal(bootstrap.status, 302, bootstrap.text);
  const cookie = bootstrap.headers['set-cookie'][0].split(';')[0];

  const body = JSON.stringify({ creator_id: 'ctr_a', workspace_slug: 'default' });
  const accepted = await request(`${server.url}/v1/daemon/workspace/active`, {
    method: 'POST',
    headers: { Host: lanHost, Origin: `http://${lanHost}`, Cookie: cookie, 'Content-Type': 'application/json' },
    body,
  });
  assert.equal(accepted.status, 200, accepted.text);
  assert.deepEqual(accepted.payload, { creator_id: 'ctr_a', workspace_slug: 'default' });

  const authorityMismatch = await request(`${server.url}/v1/daemon/workspace/active`, {
    method: 'POST',
    headers: { Host: lanHost, Origin: 'http://192.168.50.8:8421', Cookie: cookie, 'Content-Type': 'application/json' },
    body,
  });
  assert.equal(authorityMismatch.status, 403, authorityMismatch.text);
  assert.equal(authorityMismatch.payload.error.code, 'forbidden');
  assert.deepEqual(authorityMismatch.payload.error.details, { resource: 'origin' });

  const schemeMismatch = await request(`${server.url}/v1/daemon/workspace/active`, {
    method: 'POST',
    headers: { Host: lanHost, Origin: `https://${lanHost}`, Cookie: cookie, 'Content-Type': 'application/json' },
    body,
  });
  assert.equal(schemeMismatch.status, 403, schemeMismatch.text);
  assert.deepEqual(schemeMismatch.payload.error.details, { resource: 'origin' });
});
